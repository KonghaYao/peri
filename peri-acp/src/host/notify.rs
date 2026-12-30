//! ACP Notification dispatch — handles incoming notifications and pushes
//! session update notifications. Extracted from original acp_server.rs (2026-05-20 split).

use std::collections::HashMap;
use std::sync::Arc;

use crate::dispatch::commands;
use crate::dispatch::config_update;
use agent_client_protocol_schema::v2::SessionUpdate;
use peri_acp_types::command::command_route::RouteEntry;
use peri_acp_types::command_registry::CommandRegistry;
use peri_acp_types::thread::ThreadId;
use peri_acp_types::PeriCaps;
use serde_json::Value;
use tracing::{debug, info};

use super::{AcpServerConfig, SessionState};
use crate::provider::LlmProvider;

// ── Notification dispatch ────────────────────────────────────────────────────

/// 通知处理后交给调用方的后续动作。
#[derive(Default)]
pub(crate) struct NotificationOutcome {
    /// 本次取消实际影响的 thread 和对应的工作身份。
    pub(crate) stop_targets: Vec<StopTarget>,
    /// 模型配置变化后旧占用快照失效的 thread，需要写 `NULL`（设计 §2.2）。
    pub(crate) context_usage_invalidations: Vec<ThreadId>,
}

/// 持久化前用相同的准入快照核对本轮归属，防止迟到的 Stop 撤销下一轮。
pub(crate) struct StopTarget {
    pub(crate) thread: ThreadId,
    scope: Option<StopScope>,
}

struct StopScope {
    activation: Arc<crate::session::SessionActivation>,
    inputs: Arc<[peri_acp_types::messages::MessageId]>,
}

impl StopScope {
    fn capture(runtime: &crate::session::AcpSession) -> Self {
        runtime.activation.suppress();
        // A queued wake may already have sampled the preceding epoch.
        // Let the listener discover any independently admitted input.
        runtime.v2_message_queue.request_recheck();
        runtime.goal_state.cancel_recovery();
        Self {
            activation: Arc::clone(&runtime.activation),
            inputs: runtime.activation.inputs(),
        }
    }
}

/// ACP cancels a session unless a negotiated client narrows the target
/// to one attempt. An invalid target must never widen to session scope.
pub(crate) enum CancelTarget<'a> {
    Session,
    Attempt {
        request_id: &'a str,
        generation: &'a str,
    },
}

pub(crate) fn cancel_target(params: &Value) -> Option<CancelTarget<'_>> {
    if params.get("requestId").is_some() || params.get("generation").is_some() {
        return None;
    }
    let Some(meta) = params.get("_meta").filter(|value| !value.is_null()) else {
        return Some(CancelTarget::Session);
    };
    let meta = meta.as_object()?;
    match (meta.get("peri.requestId"), meta.get("peri.generation")) {
        (None, None) => Some(CancelTarget::Session),
        (Some(id), Some(generation)) => Some(CancelTarget::Attempt {
            request_id: id.as_str().filter(|id| !id.is_empty())?,
            generation: generation.as_str().filter(|g| !g.is_empty())?,
        }),
        _ => None,
    }
}

/// 通知只更改运行时，持久化由调用方在释放 sessions 锁后完成。
pub(crate) async fn handle_notification(
    method: &str,
    params: &Value,
    sessions: &mut HashMap<String, SessionState>,
    cfg: &AcpServerConfig,
) -> NotificationOutcome {
    match method {
        "session/cancel" => {
            let mut outcome = NotificationOutcome::default();
            let session_id = extract_session_id(params, "");
            if let Some(state) = sessions.get_mut(session_id) {
                let environment = state.environment.clone();
                let cfg = environment.as_ref().map(|env| &env.cfg).unwrap_or(cfg);
                let Some(target) = cancel_target(params) else {
                    return outcome;
                };
                if let CancelTarget::Attempt {
                    request_id,
                    generation,
                } = target
                {
                    let Some(mailbox) = cfg.session_manager.user_input_mailbox_for(session_id)
                    else {
                        return outcome;
                    };
                    if !mailbox.stop_attempt(request_id, generation).await {
                        debug!(session_id, "Cancel ignored: superseded user input attempt");
                        return outcome;
                    }
                } else if let Some(mailbox) = cfg.session_manager.user_input_mailbox_for(session_id)
                {
                    // Session-wide cancellation also revokes a ticket still waiting for its prompt lock.
                    mailbox.stop().await;
                }
                state.continuation_epoch += 1;
                let runtime = cfg.session_manager.get_session(session_id);
                outcome.stop_targets.push(StopTarget {
                    thread: state.thread_id.clone(),
                    scope: runtime.as_deref().map(StopScope::capture),
                });
                let children = runtime
                    .filter(|_| state.cancel_token.is_some())
                    .map(|parent| parent.cancel_cascade_children())
                    .unwrap_or_default();
                for thread in children {
                    let scope = cfg
                        .session_manager
                        .session_id_for_thread(&thread)
                        .and_then(|id| {
                            cfg.session_manager
                                .get_session(&id)
                                .as_deref()
                                .map(StopScope::capture)
                        });
                    outcome.stop_targets.push(StopTarget { thread, scope });
                }
                let Some(token) = state.cancel_token.as_ref() else {
                    return outcome;
                };
                token.cancel();
                info!(session_id = %session_id, "Cancel requested");
            }
            outcome
        }
        "session/config_update" => {
            // Two formats:
            // 1. {"config": PeriConfig} — full config replace (from update_config)
            // 2. {"configId": "model"/"provider", "value": "..."} — partial (from set_config_option)
            let mut outcome = NotificationOutcome::default();
            let mut model_config_changed = false;
            if let Some(config_val) = params.get("config") {
                let new_cfg: crate::provider::PeriConfig = match serde_json::from_value(
                    config_val.clone(),
                ) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(error = %e, "config_update notification: invalid config");
                        return NotificationOutcome::default();
                    }
                };
                let active_profile_provider = new_cfg
                    .config
                    .profiles
                    .get(&new_cfg.config.active_alias)
                    .map(|p| p.provider.as_str())
                    .unwrap_or("");
                tracing::info!(
                    active_provider = %active_profile_provider,
                    provider_count = new_cfg.config.providers.len(),
                    "config_update notification: full config replace"
                );
                *cfg.peri_config.write() = new_cfg.clone();
                if let Some(p) = LlmProvider::from_config(&new_cfg) {
                    *cfg.provider.write() = p;
                }
                model_config_changed = true;
            } else if let (Some(config_id), Some(value)) = (
                params.get("configId").and_then(|v| v.as_str()),
                params.get("value").and_then(|v| v.as_str()),
            ) {
                match config_id {
                    "model" => {
                        let mut c = cfg.peri_config.write();
                        c.config.active_alias = value.to_string();
                        drop(c);
                        let new_provider = {
                            let c = cfg.peri_config.read();
                            LlmProvider::from_config_for_alias(&c, value)
                        };
                        if let Some(p) = new_provider {
                            tracing::info!(alias = %value, "config_update notification: model changed");
                            *cfg.provider.write() = p;
                        }
                        model_config_changed = true;
                    }
                    other => {
                        tracing::debug!(config_id = %other, "config_update notification: unhandled configId");
                    }
                }
            } else {
                tracing::debug!("config_update notification: missing config/configId");
            }
            // 模型/供应商变化会让旧 token 快照失效：只对本次通知指向的会话写 NULL，
            // 不猜测其他会话的配置（设计 §2.2）。
            if model_config_changed {
                if let Some(thread) = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .and_then(|session_id| sessions.get(session_id))
                    .map(|state| ThreadId::from(state.thread_id.clone()))
                {
                    outcome.context_usage_invalidations.push(thread);
                }
            }
            outcome
        }
        _ => {
            debug!(method = %method, "Unhandled notification");
            NotificationOutcome::default()
        }
    }
}

// ── Notification helpers ───────────────────────────────────────────────────────

/// 通知的锁外持久化副作用：Stop 意图与模型配置变化后的占用失效。
///
/// 调用方必须已释放 sessions 锁；写失败只记 error，不改变取消/配置更新本身。
pub(crate) async fn persist_notification_effects(
    method: &str,
    cfg: &AcpServerConfig,
    stop_targets: Vec<StopTarget>,
    context_usage_invalidations: Vec<ThreadId>,
) {
    for StopTarget {
        thread: thread_id,
        scope,
    } in stop_targets
    {
        let _write = super::work_state::intent_writer(&thread_id).lock().await;
        let resources = cfg.session_manager.session_resources();
        let inputs = match scope {
            Some(StopScope { activation, inputs }) => {
                let superseded = cfg
                    .session_manager
                    .session_id_for_thread(&thread_id)
                    .and_then(|id| cfg.session_manager.get_session(&id))
                    .is_some_and(|current| !Arc::ptr_eq(&current.activation, &activation));
                if superseded || !Arc::ptr_eq(&activation.inputs(), &inputs) {
                    continue;
                }
                inputs
            }
            None => Arc::default(),
        };
        let result = resources.stop_work_for_inputs(&thread_id, &inputs).await;
        if let Err(error) = result {
            tracing::error!(
                method,
                %thread_id,
                %error,
                "stop intent persistence failed; cancel remains effective"
            );
        }
    }
    for thread_id in context_usage_invalidations {
        if let Err(error) = cfg
            .session_manager
            .session_resources()
            .set_context_usage(&thread_id, None)
            .await
        {
            tracing::error!(
                method,
                %thread_id,
                %error,
                "context usage invalidation failed"
            );
        }
    }
}

/// Extract `sessionId` from JSON-RPC params, returning `default_value` if absent.
pub(crate) fn extract_session_id<'a>(params: &'a Value, default_value: &'a str) -> &'a str {
    params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .unwrap_or(default_value)
}

/// Build the current set of config options and push a `ConfigOptionUpdate` notification.
pub(crate) async fn send_config_option_update(
    transport: &dyn crate::transport::AcpTransport,
    session_id: &str,
    cfg: &AcpServerConfig,
) {
    if session_id.is_empty() {
        return;
    }
    let update = {
        let c = cfg.peri_config.read();
        let p = cfg.provider.read();
        SessionUpdate::ConfigOptionUpdate(config_update::make_config_option_update(
            &c,
            &p,
            cfg.permission_mode.load(),
        ))
    };
    let update_value = match serde_json::to_value(&update) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(error = %e, "Failed to serialize ConfigOptionUpdate");
            return;
        }
    };
    let payload = serde_json::json!({
        "sessionId": session_id,
        "update": update_value,
    });
    let _ = super::diagnostics::send_session_update(
        transport,
        session_id,
        "config_option_update",
        payload,
    )
    .await;
}

/// 命令投影的部署过滤：stdio 隐藏 rewind/clear。命令本身仍注册。
fn command_visible(fullname: &str, stdio_command_filter: bool) -> bool {
    !(stdio_command_filter && matches!(fullname, "core:rewind" | "core:clear"))
}

/// Push an `AvailableCommandsUpdate` notification for the given session.
///
/// Phase 6 A4 起投影数据源 = 注册表 `snapshot()`（本地 skills（C1）/ ui
/// 明细 / 插件静态条目（B2）已由各自注册路径写入；MCP 条目由发现管线
/// （A3）异步注入）；**注册表 on_change 为投影重建重发的唯一触发源**。
/// 发送失败仅 error 日志，现有语义。
pub(crate) async fn send_available_commands_update(
    transport: &Arc<dyn crate::transport::AcpTransport>,
    session_id: &str,
    caps: &PeriCaps,
    command_registry: Option<Arc<CommandRegistry>>,
    stdio_command_filter: bool,
) {
    if session_id.is_empty() {
        return;
    }
    let Some(command_registry) = command_registry else {
        tracing::warn!(
            session_id,
            "send_available_commands_update: 无 session 级命令注册表，跳过广播"
        );
        return;
    };
    // stdio 部署过滤 rewind/clear（IDE 客户端自管理）：命令列表/补全不显示。
    // 仅 stdio_command_filter 为 true 时生效，其余命令与 TUI 完全一致。
    let filtered_snapshot = |reg: &CommandRegistry| {
        let entries: Vec<Arc<RouteEntry>> = reg
            .snapshot()
            .into_iter()
            .filter(|e| command_visible(&e.fullname, stdio_command_filter))
            .collect();
        entries
    };
    // 时序契约（P2-6）：广播入口先摘除旧 on_change，再执行 ui 注册（一次性、
    // 幂等），最后挂新回调。首次广播时旧回调不存在（防双发约束不变）；
    // session/resume 对同一 session 重广播时，ui 注册动作不再触发旧回调
    // （发往旧连接捕获的 transport/cx 快照）。
    command_registry.set_on_change(None);
    // 时序（防双发）：ui 注册（一次性、幂等）必须在 set_on_change 挂载之前
    // 完成；on_change 回调内直接重建 snapshot 投影，不重放 ui 注册（P1-1）。
    commands::register_ui_entries(caps, &command_registry);
    let entries = filtered_snapshot(&command_registry);
    let update = commands::build_available_commands_update(&entries, caps);

    // 注册表 on_change → 投影重建重发（唯一触发源）。防引用环：回调只捕获
    // Weak(command_registry) + 不可变快照数据；session 销毁（注册表无强引用）
    // 后 upgrade 失败即静默返回。
    let weak = Arc::downgrade(&command_registry);
    let tx = Arc::clone(transport);
    let caps_owned = caps.clone();
    let sid = session_id.to_string();
    let stdio_filter = stdio_command_filter;
    command_registry.set_on_change(Some(Arc::new(move || {
        let Some(reg) = weak.upgrade() else {
            return;
        };
        let tx = Arc::clone(&tx);
        let caps = caps_owned.clone();
        let sid = sid.clone();
        tokio::spawn(async move {
            let entries: Vec<Arc<RouteEntry>> = reg
                .snapshot()
                .into_iter()
                .filter(|e| command_visible(&e.fullname, stdio_filter))
                .collect();
            let update = commands::build_available_commands_update(&entries, &caps);
            let update_value =
                match serde_json::to_value(SessionUpdate::AvailableCommandsUpdate(update)) {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::error!(
                            error = %e,
                            "Failed to serialize AvailableCommandsUpdate"
                        );
                        return;
                    }
                };
            // Use {"update": ..., "sessionId": ...} format — same as TransportEventSink —
            // so that handle_session_update_peri on the TUI side can parse via params.get("update").
            let payload = serde_json::json!({
                "sessionId": sid,
                "update": update_value,
            });
            let _ = super::diagnostics::send_session_update(
                tx.as_ref(),
                &sid,
                "available_commands_update",
                payload,
            )
            .await;
        });
    })));

    let update_value = match serde_json::to_value(SessionUpdate::AvailableCommandsUpdate(update)) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(error = %e, "Failed to serialize AvailableCommandsUpdate");
            return;
        }
    };
    // Use {"update": ..., "sessionId": ...} format — same as TransportEventSink —
    // so that handle_session_update_peri on the TUI side can parse via params.get("update").
    let payload = serde_json::json!({
        "sessionId": session_id,
        "update": update_value,
    });
    let _ = super::diagnostics::send_session_update(
        transport.as_ref(),
        session_id,
        "available_commands_update",
        payload,
    )
    .await;
}

/// Push a `SessionInfoUpdate` notification after a prompt completes,
/// or after a session rename.
pub(crate) async fn send_session_info_update(
    transport: &dyn crate::transport::AcpTransport,
    session_id: &str,
) {
    let _ = send_session_info_update_with_title(transport, session_id, None).await;
}

/// Push a `SessionInfoUpdate` notification with an optional title override.
/// Called from the `session/rename` handler and the first automatic title commit.
/// Returns whether delivery succeeded; serialization failure is logged and returns false.
pub(crate) async fn send_session_info_update_with_title(
    transport: &dyn crate::transport::AcpTransport,
    session_id: &str,
    title: Option<&str>,
) -> bool {
    use agent_client_protocol_schema::v2::SessionInfoUpdate;
    let mut info = SessionInfoUpdate::new().updated_at(peri_time::now_utc_rfc3339());
    if let Some(t) = title {
        info = info.title(t.to_string());
    }
    let update = SessionUpdate::SessionInfoUpdate(info);
    let update_value = match serde_json::to_value(&update) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(error = %e, "Failed to serialize SessionInfoUpdate");
            return false;
        }
    };
    let payload = serde_json::json!({
        "sessionId": session_id,
        "update": update_value,
    });
    super::diagnostics::send_session_update(transport, session_id, "session_info_update", payload)
        .await
}
// test

#[cfg(test)]
mod tests {
    use super::command_visible;

    #[test]
    fn stdio_filter_only_hides_rewind_and_clear() {
        for hidden in ["core:rewind", "core:clear"] {
            assert!(!command_visible(hidden, true));
        }
        assert!(command_visible("core:compact", true));
        assert!(command_visible("core:rewind", false));
    }
}
