//! ACP Notification dispatch — handles incoming notifications and pushes
//! session update notifications. Extracted from original acp_server.rs (2026-05-20 split).

use std::collections::HashMap;
use std::sync::Arc;

use super::continuation;
use crate::dispatch::commands;
use crate::dispatch::config_update;
use crate::session::executor::ContinuationRequest;
use agent_client_protocol_schema::v2::SessionUpdate;
use peri_acp_types::command::command_route::RouteEntry;
use peri_acp_types::command_registry::CommandRegistry;
use peri_acp_types::session::MessageSource;
use peri_acp_types::tasks::BgTaskKind;
use peri_acp_types::thread::ThreadId;
use peri_acp_types::PeriCaps;
use serde_json::Value;
use tracing::{debug, info};

use super::{AcpServerConfig, SessionState};
use crate::provider::LlmProvider;

// ── Notification dispatch ────────────────────────────────────────────────────

/// 通知处理后交给调用方的后续动作。
///
/// `session/cancel` 需要两类**锁外**副作用：race 兜底的 continuation 补发，以及用户
/// Stop 的停止意图落库。通知路径自身不写库——持久化由调用方在释放 sessions 锁后完成。
#[derive(Default)]
pub(crate) struct NotificationOutcome {
    /// 需要在锁外补发一次 continuation（`session/cancel` race 兜底）。
    pub(crate) continuation: Option<ContinuationRequest>,
    /// 本次取消实际影响的 thread（本会话与 cascade children），需要写 `stopped`。
    pub(crate) stop_targets: Vec<ThreadId>,
    /// 模型配置变化后旧占用快照失效的 thread，需要写 `NULL`（设计 §2.2）。
    pub(crate) context_usage_invalidations: Vec<ThreadId>,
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

/// 返回 [`NotificationOutcome`]：调用方需在 **sessions 锁外** 补发 continuation，
/// 并对 `stop_targets` 持久化停止意图。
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
                // 用户 Stop 的实际受影响对象由既有取消策略确定：本会话 thread 与本次
                // 取消的 cascade children。这里只收集身份，不写库（§5.4）。
                outcome
                    .stop_targets
                    .push(ThreadId::from(state.thread_id.clone()));
                if let Some(runtime) = cfg.session_manager.get_session(session_id) {
                    runtime.activation.suppress();
                    // 显式用户取消终止当前 blocked 周期的自动恢复；新 prompt 不取消。
                    runtime.goal_state.cancel_recovery();
                    outcome
                        .stop_targets
                        .extend(runtime.cancel_cascade_children());
                }
                state.continuation_mq_steering_pending = false;
                let Some(token) = state.cancel_token.as_ref() else {
                    state.continuation_armed = false;
                    return outcome;
                };
                token.cancel();
                // Ctrl+C stops only this answer. Board grants belong to the session
                // consumer and task changes require an explicit task_update call.
                // Its deliveries use the durable inbox, never the legacy Agent callback.
                if state
                    .frozen
                    .as_ref()
                    .is_some_and(crate::session::coordinator_beta_enabled)
                {
                    state.continuation_armed = false;
                    return outcome;
                }
                // 置位内部续跑标记（只影响当前被取消的 prompt）：被取消 prompt
                // 的独立 bg agent 结果完成时，continuation scheduler 原子 take
                // 后运行一次 AsyncContinuation，使父 agent 消费 deferred callback。
                // 仅在确有 prompt 在跑时置位（cancel_token 存在），避免无关的
                // bg 完成误触发；用户显式新 prompt 会清除未运行的标记。
                //
                // 取消**正在执行的 continuation** 时不置位（in_flight）：否则
                // 会形成"取消续跑 → 再次续跑"的自动链式续跑。被取消续跑遗留的
                // Defer 保留在队列，由后续用户 prompt 消费。
                let cancel_arms = continuation::cancel_arms_continuation(state);
                if cancel_arms {
                    state.continuation_armed = true;
                }
                info!(session_id = %session_id, "Cancel requested");

                // Race 兜底：bg callback 可能已经 route 为 Defer/SubAgentComplete，
                // 且其 continuation 通知恰在 cancel 置位前被 scheduler 跳过
                // （armed=false）。此时若不补发，Defer 已入队却永远不会被消费。
                // 仅在队列确有 pending SubAgentComplete Defer 时补发，且 kind
                // 恒为 Agent——Shell/Workflow 虽可经 route_bg_result 入队，但使用
                // 各自独立的 MessageSource，不会产生 SubAgentComplete Defer，天然
                // 不会误触发。
                let queue = cfg
                    .session_manager
                    .get_session(session_id)
                    .map(|s| s.v2_message_queue.clone());
                let has_pending = match queue {
                    Some(queue) => match queue
                        .has_pending_defer(&MessageSource::SubAgentComplete)
                        .await
                    {
                        Ok(pending) => pending,
                        Err(error) => {
                            // 查询失败不代表没有待消费的回调：补一次唤醒，让
                            // listener 重查，避免已入队的 Defer 永久滞留。
                            tracing::warn!(
                                session_id = %session_id,
                                %error,
                                "cancel continuation check failed; requesting listener recheck"
                            );
                            queue.request_recheck();
                            false
                        }
                    },
                    None => false,
                };
                if continuation::cancel_should_schedule_continuation(state, has_pending) {
                    outcome.continuation = Some(ContinuationRequest {
                        session_id: session_id.to_string(),
                        kind: BgTaskKind::Agent,
                        mq_steering: false,
                        pending_result: false,
                        recovery: false,
                    });
                }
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
    stop_targets: Vec<ThreadId>,
    context_usage_invalidations: Vec<ThreadId>,
) {
    for thread_id in stop_targets {
        // 同宿主的旧主动请求必须先于这次 Stop 完成工作意图提交，或看见取消。
        let _write = super::work_state::intent_writer(&thread_id).lock().await;
        if let Err(error) = cfg
            .session_manager
            .session_resources()
            .set_work_state(&thread_id, peri_acp_types::thread::WorkState::Stopped)
            .await
        {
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

/// TUI attach/load 时重发当前 Coordinator 模式。
///
/// 会话边界会清空 TUI 的 footer 开关；宿主若仍保留内存中的模式，必须用当前值
/// 重新对齐，不能静默把宿主重置为关闭。只走已协商的 `peri/agent_event` 通道。
pub(crate) async fn send_coordinator_mode_event(
    transport: &Arc<dyn crate::transport::AcpTransport>,
    session_id: &str,
    caps: &PeriCaps,
    active: bool,
) {
    if !caps.agent_event {
        return;
    }
    let event = crate::event::AcpEvent::CoordinatorMode { active };
    let payload = match event.into_notification(session_id) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(session_id, error = %error, "coordinator mode event serialize failed");
            return;
        }
    };
    if let Err(error) = transport
        .send_notification("peri/agent_event", payload)
        .await
    {
        tracing::warn!(session_id, error = %error, "coordinator mode event send failed");
    }
}

/// Push a `SessionInfoUpdate` notification after prompt/compact completes,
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
    use super::send_coordinator_mode_event;

    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use peri_acp_types::PeriCaps;
    use serde_json::{json, Value};

    use crate::transport::types::{AcpError, IncomingMessage, RequestId};
    use crate::transport::AcpTransport;

    #[derive(Default)]
    struct RecordingTransport {
        notifications: Mutex<Vec<(String, Value)>>,
    }

    impl RecordingTransport {
        fn notifications(&self) -> Vec<(String, Value)> {
            self.notifications.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl AcpTransport for RecordingTransport {
        async fn send_request(&self, _method: &str, _params: Value) -> Result<Value, AcpError> {
            Ok(json!({}))
        }
        async fn send_notification(&self, method: &str, params: Value) -> Result<(), AcpError> {
            self.notifications
                .lock()
                .unwrap()
                .push((method.to_string(), params));
            Ok(())
        }
        async fn recv(&self) -> Option<IncomingMessage> {
            None
        }
        async fn send_response(
            &self,
            _id: RequestId,
            _result: Result<Value, AcpError>,
        ) -> Result<(), AcpError> {
            Ok(())
        }
    }

    fn agent_event_caps(enabled: bool) -> PeriCaps {
        PeriCaps {
            agent_event: enabled,
            ..PeriCaps::default()
        }
    }

    #[tokio::test]
    async fn coordinator_mode_event_reemits_current_state() {
        let recorder = Arc::new(RecordingTransport::default());
        let transport: Arc<dyn AcpTransport> = recorder.clone();
        let caps = agent_event_caps(true);

        send_coordinator_mode_event(&transport, "s1", &caps, true).await;
        send_coordinator_mode_event(&transport, "s1", &caps, false).await;

        let notifications = recorder.notifications();
        assert_eq!(notifications.len(), 2, "{notifications:?}");
        for (index, expected) in [true, false].into_iter().enumerate() {
            let (method, params) = &notifications[index];
            assert_eq!(method, "peri/agent_event");
            assert_eq!(params["sessionId"], "s1");
            assert_eq!(
                params["event"],
                json!({
                    "type": "coordinator_mode",
                    "value": { "active": expected }
                }),
                "attach 时必须重发宿主的当前模式，而不是静默重置"
            );
        }
    }

    #[tokio::test]
    async fn coordinator_mode_event_respects_agent_event_cap() {
        let recorder = Arc::new(RecordingTransport::default());
        let transport: Arc<dyn AcpTransport> = recorder.clone();

        send_coordinator_mode_event(&transport, "s1", &agent_event_caps(false), true).await;

        assert!(
            recorder.notifications().is_empty(),
            "未声明 agent_event 的客户端不接收该事件"
        );
    }

    #[test]
    fn stdio_filter_only_hides_rewind_and_clear() {
        for hidden in ["core:rewind", "core:clear"] {
            assert!(!command_visible(hidden, true));
        }
        assert!(command_visible("core:compact", true));
        assert!(command_visible("core:rewind", false));
    }
}
