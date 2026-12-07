//! Prediction task admission, model invocation, and session metadata projection.

use std::sync::Arc;

use peri_acp_types::event_data::PredictionAction;

use super::{prediction_projection, task_scope, AcpServerConfig, SharedSessions};

/// 预测准入：由会话准入时冻结的 MetaHarness 决定；缺 frozen 的异常会话按默认开启。
///
/// 调用方必须在 `spawn_prediction` 之前求值——关闭时既不排 task，也不发起模型请求。
pub(super) fn prediction_admitted(
    frozen: Option<&crate::session::executor::FrozenSessionData>,
) -> bool {
    frozen.is_none_or(|frozen| frozen.meta_harness().prediction_enabled)
}

pub(super) fn spawn_prediction(
    transport: &Arc<dyn crate::transport::AcpTransport>,
    prompt_session_id: &str,
    sessions: &SharedSessions,
    cfg: &AcpServerConfig,
    execution: Option<peri_acp_types::session::ExecutionBinding>,
) {
    let pred_transport = Arc::clone(transport);
    let pred_session_id = prompt_session_id.to_string();
    let pred_provider = cfg.provider.clone();
    let transport_route = cfg.model_transport_route.clone();
    let call_context =
        execution.map(|execution| prediction_call_context(prompt_session_id, execution));
    let pred_sessions = sessions.clone();
    let pred_caps_registry = cfg.session_manager.caps_registry();
    // 宿主 scope 的关停信号：关停方（如 `session/close` 经
    // `SessionEnvironment::shutdown`）会持 sessions 锁等待本会话任务收摊，本任务
    // 若在关停开始后继续排队等同一把锁即互等，只能耗到协作宽限（5s）被强杀。
    // 预测动作与通知只对活跃会话有意义，关停开始即放弃本轮。
    let pred_shutdown = cfg.host_task_spawner.shutdown_token();

    let _ = cfg.host_task_spawner.spawn(
        task_scope::HostTaskOwnerKind::Session,
        task_scope::HostTaskKind::Prediction,
        async move {
            tracing::debug!("Prediction task started");
            // 从有效 payload 直接投影：不克隆 Host 的整段消息投影，也不把
            // HandedOff/ReloadRequired 的空集合误当作空会话。
            let (recent, cwd) = {
                let Some(sessions) = lock_or_shutdown(&pred_sessions, &pred_shutdown).await else {
                    tracing::debug!("Prediction: host scope shutting down, dropping prediction");
                    return;
                };
                let Some(state) = sessions.get(&pred_session_id) else {
                    tracing::debug!("Prediction: session not found");
                    return;
                };
                if !state.owns_effective_context() {
                    tracing::debug!(
                        ownership = ?state.context_ownership,
                        "Prediction: effective context is not resident, dropping prediction"
                    );
                    return;
                }
                (
                    prediction_projection::project_prediction_payloads(&state.history_payloads),
                    state.cwd.clone(),
                )
            };

            if recent.is_empty() {
                tracing::debug!("Prediction: no recent messages");
                return;
            }
            tracing::debug!(count = recent.len(), "Prediction: got messages");

            // 直接复用已构建的 LlmProvider（绕过 from_config）
            let llm_provider = pred_provider.read().clone();
            tracing::debug!("Prediction: LLM provider ready");

            // Facade：agent 构建与执行统一由 peri-acp executor 承担，
            // TUI 层不再直接构建 Agent（ARC-BOUNDARY-001，docs/standards/architecture-contracts.md）。
            // L5：LLM 构造（AgentModelBridge）在协议面完成，执行体只收 ReactLLM。
            let mut bridge = peri_agent::agent::model_bridge::AgentModelBridge::new(Arc::from(
                llm_provider.into_model_with_transport_route(transport_route),
            ));
            if let Some(context) = call_context {
                bridge = bridge.with_call_context(context);
            }
            let llm: Box<dyn peri_agent::agent::react::ReactLLM + Send + Sync> = Box::new(bridge);
            let result = crate::session::executor::execute_prediction(llm, recent, &cwd).await;

            match result {
                Ok(actions) => {
                    if actions.is_empty() {
                        tracing::debug!("Prediction: empty actions");
                        return;
                    }
                    {
                        let Some(mut sessions) =
                            lock_or_shutdown(&pred_sessions, &pred_shutdown).await
                        else {
                            tracing::debug!(
                                "Prediction: host scope shutting down, dropping metadata actions"
                            );
                            return;
                        };
                        if let Some(state) = sessions.get_mut(&pred_session_id) {
                            for action in &actions {
                                if let PredictionAction::AddTag { tag } = action {
                                    if !state.tags.contains(tag) {
                                        state.tags.push(tag.clone());
                                    }
                                }
                            }
                        }
                    }
                    let caps = pred_caps_registry
                        .get(&pred_session_id)
                        .map(|r| r.clone())
                        .unwrap_or_default();
                    if caps.prediction {
                        // text 字段取首个 Placeholder（兼容旧消费方）
                        let text = actions
                            .iter()
                            .find_map(|a| match a {
                                PredictionAction::Placeholder { text } => Some(text.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        let actions_json: Vec<serde_json::Value> = actions
                            .iter()
                            .filter_map(|a| serde_json::to_value(a).ok())
                            .collect();
                        tracing::debug!(
                            count = actions.len(),
                            "Prediction ready, sending notification"
                        );
                        let _ = pred_transport
                            .send_notification(
                                "peri/prediction_ready",
                                serde_json::json!({
                                    "sessionId": pred_session_id,
                                    "text": text,
                                    "actions": actions_json,
                                }),
                            )
                            .await;
                    } else {
                        tracing::debug!(
                            "Prediction ready but cap not declared, suppressing notification"
                        );
                    }
                }
                Err(crate::session::executor::PredictionError::Failed(e)) => {
                    tracing::debug!(error = %e, "Prediction task failed");
                }
                Err(crate::session::executor::PredictionError::Timeout) => {
                    tracing::debug!("Prediction task timed out (30s)");
                }
            }
        },
    );
}

/// 预测属于完成它的主执行；不能使用 mailbox ticket 或 HTTP 到达顺序冒充该身份。
fn prediction_call_context(
    session_id: &str,
    execution: peri_acp_types::session::ExecutionBinding,
) -> peri_acp_types::model::ModelCallContext {
    peri_acp_types::model::ModelCallContext {
        owner: session_id.to_owned(),
        execution: execution.attempt_id.to_string(),
        call: "prediction:0".to_owned(),
        purpose: "prediction".to_owned(),
        parent: None,
    }
}

/// 获取 sessions 锁，同时观察宿主 scope 的关停信号：关停开始即返回 `None`。
///
/// 关停由 `session/close` 等持有 sessions 锁的调用方发起
/// （`SessionEnvironment::shutdown` → `HostTaskOwner::shutdown`），它们在同一段代码里
/// 等待本会话任务收摊。任务若在关停开始后继续排队等同一把锁，双方即互等，只能被
/// 协作宽限后的强杀解开。预测结果只服务于活跃会话，关停后丢弃是正确语义
/// （`biased` 让关停判定优先于恰好空闲的锁，行为不随调度抖动）。
async fn lock_or_shutdown<'a, T>(
    sessions: &'a tokio::sync::Mutex<T>,
    shutdown: &tokio_util::sync::CancellationToken,
) -> Option<tokio::sync::MutexGuard<'a, T>> {
    tokio::select! {
        biased;
        () = shutdown.cancelled() => None,
        guard = sessions.lock() => Some(guard),
    }
}

#[cfg(test)]
#[path = "prediction_test.rs"]
mod tests;
