//! 冷 child 恢复的终态结算：本次 turn 结束后把 child 终态、工作意图与结果通知
//! 一次提交到父 thread 的持久队列（设计 §5.3）。
//!
//! 通知按普通后台结果的 `ensure_processing` 策略入队：它既是结果事实，也允许
//! 把收到结果的父级从 `idle` 推进到 `working`。live 且已激活的父级在入队后收到
//! 唤醒；其余父级下一次进入时消费同一份持久行。收件人取恢复协调器核验过的
//! `completion_target`，显式 resume 时可与历史父级不同。

use peri_acp_types::messages::MessageId;
use peri_acp_types::session::{MessageKind, MessagePolicy, MessageSource, QueuedMessage};
use peri_acp_types::system_reminder::{
    encode_system_reminder, ReminderAudience, ReminderAudiences, ReminderCategory,
    ReminderDelivery, ReminderSeverity, ReminderSource, SystemReminder, TrustedSystemReminder,
    TrustedSystemReminderFactory, MAX_REMINDER_JSON_BYTES, SYSTEM_REMINDER_VERSION,
};
use peri_acp_types::thread::{AgentStatus, ThreadId};
use peri_agent::session::subagent::TerminalMqRoute;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::super::{AcpServerConfig, SharedSessions};
use super::runtime_binding::{self, RecoveryTaskTerminal};
use crate::session::RecoveryDelivery;

/// 本次恢复 turn 的结束事实（来自 continuation dispatch 的结果）。
pub(crate) enum ChildTurnOutcome<'outcome> {
    /// 正常结束，且本次执行有可交付的非空 AI 正文。
    Completed {
        output: &'outcome str,
    },
    /// turn 已结束；`stop_reason` 是 ACP 停止原因的 snake_case 字面量。
    Finished {
        stop_reason: &'outcome str,
    },
    Failed {
        code: i64,
        message: &'outcome str,
    },
}

impl ChildTurnOutcome<'_> {
    /// 通知里的 `state`：正常结束写 `completed`，其余如实写停止原因。
    fn state(&self) -> &str {
        match self {
            Self::Completed { .. }
            | Self::Finished {
                stop_reason: "end_turn",
            } => "completed",
            Self::Finished { stop_reason } => stop_reason,
            Self::Failed { .. } => "failed",
        }
    }

    /// child 的持久终态（设计 §5.3）：取消保留停止意图，失败是 Error，其余收尾为
    /// Done；`work_state` 由 [`peri_acp_types::thread::WorkState::after_agent_terminal`] 统一派生。
    fn agent_status(&self) -> AgentStatus {
        match self {
            Self::Finished { stop_reason } if *stop_reason == "cancelled" => AgentStatus::Cancelled,
            Self::Completed { .. } | Self::Finished { .. } => AgentStatus::Done,
            Self::Failed { .. } => AgentStatus::Error,
        }
    }
}

/// 一次 prompt dispatch 的结果 → 通知的结束事实。
///
/// 停止原因取自 ACP 响应（`stopReason`），失败保留协议错误码与消息。
pub(crate) fn turn_outcome<'outcome>(
    result: &'outcome Result<serde_json::Value, crate::transport::types::AcpError>,
    output: Option<&'outcome str>,
) -> ChildTurnOutcome<'outcome> {
    match result {
        Ok(value) => {
            let stop_reason = value
                .get("stopReason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            match (stop_reason, output.map(str::trim)) {
                ("end_turn", Some(text)) if !text.is_empty() => {
                    ChildTurnOutcome::Completed { output: text }
                }
                _ => ChildTurnOutcome::Finished { stop_reason },
            }
        }
        Err(error) => ChildTurnOutcome::Failed {
            code: error.code,
            message: &error.message,
        },
    }
}

/// 把一次恢复 turn 的结语结算到父 thread 的持久队列。
///
/// 终态、`work_state` 与结果消息共用一次 `finalize_child_terminal`
/// （设计 §5.3）：提交成功前不宣称已投递，重复结算按稳定消息身份幂等。
/// 使用已登记收件人（`delivery.parent`）；结算后父级任务登记也必须收尾。
pub(crate) async fn deliver_child_turn(
    cfg: &AcpServerConfig,
    sessions: &SharedSessions,
    child_session_id: &str,
    delivery: &RecoveryDelivery,
    outcome: ChildTurnOutcome<'_>,
) {
    let parent = &delivery.parent;
    let child_thread_id = {
        let states = sessions.lock().await;
        states
            .get(child_session_id)
            .map(|state| state.thread_id.clone())
    }
    .unwrap_or_else(|| child_session_id.to_owned());
    let agent_name = cfg
        .session_resources
        .load_session_meta(&child_thread_id)
        .await
        .ok()
        .and_then(|meta| meta.title);
    let (reminder, delivered_output) =
        match child_result_reminder(&child_thread_id, parent, agent_name.as_deref(), &outcome) {
            Ok(reminder) => reminder,
            Err(detail) => {
                tracing::error!(
                    child_thread_id = %child_thread_id,
                    parent_thread_id = %parent,
                    %detail,
                    "recovered child result notification was rejected"
                );
                runtime_binding::finish_recovered_child(cfg, delivery, None, None);
                return;
            }
        };
    let status = outcome.agent_status();
    let message = QueuedMessage::system_reminder_with_delivery_id(
        MessageKind::Defer,
        MessageSource::SubAgentComplete,
        reminder,
        settlement_delivery_id(&child_thread_id, parent, delivery.seed),
    )
    .with_policy(MessagePolicy::ensure_processing());
    let route = TerminalMqRoute {
        store: cfg.session_resources.clone(),
        target: parent.clone(),
    };
    let input = message.into_mq_input();
    let mut retry = None;
    match route.settle_message(&child_thread_id, status, &input).await {
        Ok(()) => {
            if let Some(queue) = live_parent_queue(cfg, parent) {
                queue.request_recheck();
            }
        }
        Err(error) => {
            tracing::error!(%child_thread_id, parent_thread_id = %parent, %error,
                "recovered child terminal settlement was not confirmed");
            let notify = live_parent_queue(cfg, parent).map(|queue| {
                std::sync::Arc::new(move |_: &peri_acp_types::event::BackgroundTaskResult, _| {
                    queue.request_recheck();
                    Ok(())
                }) as peri_acp_types::tasks::OnBgCompleteFn
            });
            retry = route.pending_delivery(
                child_thread_id.clone(),
                status,
                input.clone(),
                &error,
                notify,
            );
            if retry.is_none() {
                runtime_binding::finish_recovered_child(
                    cfg,
                    delivery,
                    Some(RecoveryTaskTerminal::Completed {
                        success: false,
                        output: format!("recovered child settlement failed: {error}"),
                    }),
                    None,
                );
                return;
            }
        }
    }
    let terminal = match &outcome {
        ChildTurnOutcome::Completed { .. } => Some(RecoveryTaskTerminal::Completed {
            success: true,
            output: delivered_output.map_or_else(
                || format!("result_omitted: too_large\nchild_thread_id: {child_thread_id}"),
                str::to_owned,
            ),
        }),
        ChildTurnOutcome::Finished { stop_reason } if *stop_reason == "cancelled" => {
            Some(RecoveryTaskTerminal::Cancelled)
        }
        ChildTurnOutcome::Finished { stop_reason } => Some(RecoveryTaskTerminal::Completed {
            success: *stop_reason == "end_turn",
            output: format!("recovered child finished: {stop_reason}"),
        }),
        ChildTurnOutcome::Failed { code, message } => Some(RecoveryTaskTerminal::Completed {
            success: false,
            output: format!("recovered child failed: {code}: {message}"),
        }),
    };
    let unconfirmed = retry.is_some();
    if runtime_binding::finish_recovered_child(cfg, delivery, terminal, retry) || !unconfirmed {
        return;
    }

    // 父级离线或登记在提交期间失效，原宿主仍持有结算责任和 child 的执行锁。
    // 用同一个输入复查未知写入；不要让未确认的 child 获得第二次执行资格。
    let shutdown = cfg.host_task_spawner.shutdown_token();
    let Some(closing) = cfg
        .session_manager
        .get_session(child_session_id)
        .map(|session| session.cancel_token.clone())
    else {
        tracing::error!(%child_thread_id, "recovery owner closed before terminal retry");
        return;
    };
    // 有限退避重试：父级离线时仍在 prompt/dispatch 锁内，不能无限期拖住会话。
    const RETRY_LIMIT: usize = 3;
    let mut delay = std::time::Duration::from_millis(100);
    for attempt in 1..=RETRY_LIMIT {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = closing.cancelled() => break,
            _ = tokio::time::sleep(delay) => {}
        }
        match route.settle_message(&child_thread_id, status, &input).await {
            Ok(()) => {
                if let Some(queue) = live_parent_queue(cfg, parent) {
                    queue.request_recheck();
                }
                return;
            }
            Err(error) if TerminalMqRoute::can_retry(&error) => {
                tracing::warn!(%child_thread_id, %error, attempt, "recovery terminal retry pending");
                delay = (delay * 2).min(std::time::Duration::from_secs(5));
            }
            Err(error) => {
                tracing::error!(%child_thread_id, %error, attempt, "recovery terminal retry rejected");
                return;
            }
        }
    }
    tracing::error!(
        %child_thread_id,
        retry_limit = RETRY_LIMIT,
        "recovery terminal settlement remains unconfirmed; retry with session/resume"
    );
}

/// 原子提交已经写入消息。唤醒只通知监听器复查，不能再走一次独立的写入。
fn live_parent_queue(
    cfg: &AcpServerConfig,
    parent: &ThreadId,
) -> Option<peri_acp_types::session::MessageQueue> {
    let session_id = cfg.session_manager.session_id_for_thread(parent)?;
    cfg.session_manager.v2_queue_for(&session_id)
}

/// 同一次恢复 turn 的稳定投递身份：重复结算不产生第二条结果。
///
/// 身份取 child、收件 thread 与本次恢复提醒的稳定 ID，不取正文/停止原因。
/// 同一 child 再次被恢复时会拿到新提醒，结果身份随之改变；同一恢复的重复结算
/// 才复用同一 ID（设计 §5.3）。
fn settlement_delivery_id(
    child_thread_id: &str,
    parent: &ThreadId,
    seed: Option<MessageId>,
) -> MessageId {
    let mut hasher = Sha256::new();
    for part in ["peri-recovered-child-terminal", child_thread_id, parent] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    if let Some(seed) = seed {
        hasher.update(seed.as_uuid().as_bytes());
    }
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    MessageId::from(uuid::Uuid::from_bytes(bytes))
}

fn child_result_reminder<'outcome>(
    child_thread_id: &str,
    parent: &ThreadId,
    agent_name: Option<&str>,
    outcome: &ChildTurnOutcome<'outcome>,
) -> anyhow::Result<(TrustedSystemReminder, Option<&'outcome str>)> {
    match outcome {
        ChildTurnOutcome::Completed { output } => {
            // 按完整结果 → 省略结果 → 省略标题逐级降级，直到通知落在边界内。
            let mut first_error = None;
            for (title, text) in [
                (agent_name, Some(*output)),
                (agent_name, None),
                (None, None),
            ] {
                match build_child_notice(child_thread_id, parent, title, outcome, text) {
                    Ok(notice) => return Ok((notice, text)),
                    Err(error) => {
                        if first_error.is_none() {
                            tracing::warn!(
                                %child_thread_id, parent_thread_id = %parent, %error,
                                "recovered child result omitted; retaining the child thread reference"
                            );
                            first_error = Some(error);
                        }
                    }
                }
            }
            Err(first_error.expect("at least one candidate is attempted"))
        }
        ChildTurnOutcome::Failed { code, .. } => {
            let fallback = ChildTurnOutcome::Failed {
                code: *code,
                message: "diagnostic omitted: too_large",
            };
            build_child_notice(child_thread_id, parent, agent_name, outcome, None)
                .or_else(|_| build_child_notice(child_thread_id, parent, None, &fallback, None))
                .map(|notice| (notice, None))
        }
        _ => build_child_notice(child_thread_id, parent, agent_name, outcome, None)
            .or_else(|_| build_child_notice(child_thread_id, parent, None, outcome, None))
            .map(|notice| (notice, None)),
    }
}

fn build_child_notice(
    child_thread_id: &str,
    parent: &ThreadId,
    agent_name: Option<&str>,
    outcome: &ChildTurnOutcome<'_>,
    output: Option<&str>,
) -> anyhow::Result<TrustedSystemReminder> {
    let state = outcome.state();
    let mut body = String::from("后台任务结果\n");
    body.push_str(&format!("task_id: {child_thread_id}\n"));
    body.push_str(&format!("agent: {}\n", agent_name.unwrap_or("subagent")));
    body.push_str(&format!("state: {state}\n"));
    match outcome {
        ChildTurnOutcome::Completed { .. } => {
            body.push_str("stop_reason: end_turn\n");
            if let Some(output) = output {
                body.push_str("result:\n");
                body.push_str(output);
                body.push('\n');
            } else {
                body.push_str("result_omitted: too_large\n");
            }
        }
        ChildTurnOutcome::Finished { stop_reason } => {
            body.push_str(&format!("stop_reason: {stop_reason}\n"));
        }
        ChildTurnOutcome::Failed { code, message } => {
            body.push_str(&format!("diagnostic: {code}: {message}\n"));
        }
    }
    body.push_str(&format!(
        "child_thread_id: {child_thread_id} (resume with Agent(resume_thread_id: {child_thread_id}))\n"
    ));
    body.push_str(
        "notice: 该子会话在进入会话的恢复中继续执行，本轮已结束；完整正文在其自身 thread 的历史中。",
    );
    let severity = match outcome {
        ChildTurnOutcome::Completed { .. }
        | ChildTurnOutcome::Finished {
            stop_reason: "end_turn",
        } => ReminderSeverity::Info,
        ChildTurnOutcome::Finished { .. } => ReminderSeverity::Warning,
        ChildTurnOutcome::Failed { .. } => ReminderSeverity::Error,
    };
    let reminder = SystemReminder {
        version: SYSTEM_REMINDER_VERSION,
        category: ReminderCategory::Task,
        source: ReminderSource("subagent".to_owned()),
        kind: state.to_owned(),
        severity,
        delivery: ReminderDelivery::Configurable,
        audiences: ReminderAudiences(vec![
            ReminderAudience::Model,
            ReminderAudience::Tui,
            ReminderAudience::Automation,
        ]),
        body,
        summary: Some(format!(
            "Recovered child thread {child_thread_id} finished a turn"
        )),
        metadata: json!({
            "task_id": child_thread_id,
            "child_thread_id": child_thread_id,
            "parent_thread_id": parent,
            "state": state,
            "recovered": true,
        }),
    };
    let notice = TrustedSystemReminderFactory::for_producer().construct(reminder)?;
    // 正文/摘要/元数据由构造校验，这里只补持久化 JSON 与模型 wire 两个独立边界。
    anyhow::ensure!(
        serde_json::to_vec(notice.as_reminder())?.len() <= MAX_REMINDER_JSON_BYTES,
        "child result reminder exceeds JSON limit"
    );
    encode_system_reminder(&notice)?;
    Ok(notice)
}
