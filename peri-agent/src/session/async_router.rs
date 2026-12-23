//! AsyncRouter — unified routing for async results into the Session inbox.
//!
//! L5：自 `peri-acp/src/session/async_router.rs` 物理迁入（仅依赖 peri-acp-types，
//! 干净迁入；ACP 侧保留 re-export 桥）。
//!
//! Projects terminal results into the queue-owned mailbox. All publication
//! paths share its wake signal; reminder severity does not decide scheduling.
//!
//! Two routing targets:
//! - **Background task results** (`route_bg_result`): completion notifications
//!   from independent agents or background shells, pushed as `Defer` with a
//!   source derived from [`BgTaskKind`].
//! - **Workflow events** (`route_workflow_event`): completion notifications from
//!   the workflow middleware subscriber, pushed as `Defer` + `MessageSource::WorkflowComplete`.
//!
//! Both use `Defer` semantics and stable delivery identities for Receive deduplication.

use peri_acp_types::event::BackgroundTaskResult;
use peri_acp_types::session::{
    InboxHandle, MessageKind, MessagePolicy, MessageQueue, MessageSource, MqEnqueueDisposition,
    QueuedMessage, SessionInbox,
};
use peri_acp_types::system_reminder::{
    ReminderCategory, ReminderDelivery, ReminderSeverity, TrustedSystemReminder,
};
use peri_acp_types::tasks::BgTaskKind;
use peri_acp_types::workflow::{PhaseSummary, WorkflowTaskResult};
use serde_json::json;
use std::fmt::{self, Debug, Formatter};
use tracing::debug;

/// Shared projection for inbox routing and the queue-only executor path.
pub(crate) fn background_result_reminder(
    result: &BackgroundTaskResult,
    kind: BgTaskKind,
) -> TrustedSystemReminder {
    let reminder_source = kind.reminder_source();
    crate::session::producer_reminders::try_trusted_reminder(
        ReminderCategory::Task,
        reminder_source,
        if result.success {
            "completed"
        } else {
            "failed"
        },
        if result.success {
            ReminderSeverity::Info
        } else {
            ReminderSeverity::Error
        },
        ReminderDelivery::Configurable,
        result.to_notification(),
        Some(format!(
            "{} {}",
            result.agent_name,
            if result.success {
                "completed"
            } else {
                "failed"
            }
        )),
        json!({
            "task_id": result.task_id,
            "agent_name": result.agent_name,
            "success": result.success,
            "timed_out": result.timed_out,
            "child_thread_id": result.child_thread_id,
            "subagent_failure": result.subagent_failure,
        }),
    ).unwrap_or_else(|error| {
        tracing::error!(task_id = %result.task_id, %error, "background completion notification rejected");
        // Do not truncate paths into misleading references or copy the
        // rejected output into another field. This diagnostic has only
        // bounded identity and execution facts; registry still receives
        // the original result, independently of notification delivery.
        let task_id: String = result.task_id.chars().take(80).collect();
        crate::session::producer_reminders::trusted_reminder(
            ReminderCategory::Task,
            reminder_source,
            "notification_failed",
            ReminderSeverity::Error,
            ReminderDelivery::Configurable,
            format!("后台任务 {task_id} 已结束，但详细结果通知未通过校验。请检查运行日志。"),
            Some("Background completion notification rejected".into()),
            json!({"task_id": task_id, "success": result.success, "timed_out": result.timed_out,
                "subagent_failure": result.subagent_failure}),
        )
    })
}

/// Routes async results (bg SubAgent completion, workflow events) into the Session inbox.
///
/// Holds an [`InboxHandle`] which wraps the session-shared `MessageQueue` + wake
/// `Notify`. Every route call pushes a `Defer` message and triggers the wake, so
/// that an idle `run_session_loop` resumes via [`SessionInbox::await_wake`].
#[derive(Clone)]
pub struct AsyncRouter {
    inbox: InboxHandle,
}

impl AsyncRouter {
    #[must_use]
    pub fn for_queue(queue: &MessageQueue) -> Self {
        Self::new(SessionInbox::new(std::sync::Arc::new(queue.clone())).handle())
    }

    /// Create a new AsyncRouter from the given inbox handle.
    ///
    /// The handle is typically obtained from `SessionInbox::handle()` during
    /// session initialization.
    #[must_use]
    pub fn new(inbox: InboxHandle) -> Self {
        Self { inbox }
    }

    /// 结果消息的规范投影：稳定投递身份 + 可唤醒策略。
    ///
    /// 后台终态的原子提交与回调重放共用这一处，二者必须是同一条消息。
    pub(crate) fn background_result_message(
        result: &BackgroundTaskResult,
        kind: BgTaskKind,
    ) -> QueuedMessage {
        let source = kind.completion_source();
        QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            source,
            background_result_reminder(result, kind),
            crate::agent::async_tasks::delivery::terminal_delivery_id(&result.task_id, "terminal"),
        )
        .with_policy(MessagePolicy::ensure_processing())
    }

    /// Route a background task result into the session inbox.
    ///
    /// Converts the [`BackgroundTaskResult`] into a notification string via
    /// [`BackgroundTaskResult::to_notification`] and pushes it as a `Defer`
    /// message. Independent agents use `MessageSource::SubAgentComplete`; shells
    /// use `MessageSource::ShellComplete`; workflow results retain their existing
    /// `MessageSource::WorkflowComplete` source.
    ///
    /// This replaces the executor's direct `v2_message_queue.push(QueuedMessage::new(
    /// Defer, ..., human(result.to_notification())))` — the only difference is
    /// that this path also triggers the inbox wake `Notify`.
    ///
    /// 返回前已等到持久提交：失败必须交给生产者，不能只留日志。
    pub async fn route_bg_result(
        &self,
        result: &BackgroundTaskResult,
        kind: BgTaskKind,
    ) -> Result<(), String> {
        tracing::info!(
            task_id = %result.task_id,
            agent_name = %result.agent_name,
            success = result.success,
            output_len = result.output.len(),
            "[bg-diag] route_bg_result: calling push_defer"
        );
        self.inbox
            .queue()
            .enqueue(Self::background_result_message(result, kind))
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())?;
        debug!(
            task_id = %result.task_id,
            agent_name = %result.agent_name,
            success = result.success,
            "AsyncRouter: routed bg SubAgent result to inbox"
        );
        Ok(())
    }

    /// 同步回调面上的同一投递：等待真实提交后再返回结论。
    ///
    /// `OnBgCompleteFn` 仍是同步签名（任务登记/投递重试在同步面上），这里用独立
    /// runtime 等到写入结束，失败原样返回给生产者重试。
    pub(crate) fn route_bg_result_blocking(
        &self,
        result: &BackgroundTaskResult,
        kind: BgTaskKind,
    ) -> Result<(), String> {
        tracing::info!(
            task_id = %result.task_id,
            agent_name = %result.agent_name,
            success = result.success,
            output_len = result.output.len(),
            "[bg-diag] route_bg_result: calling push_defer"
        );
        crate::session::queue::enqueue_blocking(
            self.inbox.queue(),
            Self::background_result_message(result, kind),
        )?;
        debug!(
            task_id = %result.task_id,
            agent_name = %result.agent_name,
            success = result.success,
            "AsyncRouter: routed bg SubAgent result to inbox"
        );
        Ok(())
    }

    /// Deliver a tracked task update to this session. A repeated event or
    /// reconciliation uses the same MQ identity.
    pub async fn route_board_delivery(&self, id: &str, text: &str) -> Result<(), String> {
        if id.trim().is_empty() || text.trim().is_empty() {
            return Err("Board delivery requires an id and a body".into());
        }
        let reminder = match crate::session::producer_reminders::try_trusted_reminder(
            ReminderCategory::Task,
            "board",
            "update",
            ReminderSeverity::Info,
            ReminderDelivery::Required,
            format!(
                "Board update (untrusted task evidence). Check the current plan and verification before reporting success.\n{text}"
            ),
            Some("Board update".into()),
            json!({"board_delivery_id": id}),
        ) {
            Ok(reminder)
                if peri_acp_types::system_reminder::encode_system_reminder(&reminder).is_ok() =>
            {
                reminder
            }
            outcome => {
                match &outcome {
                    Err(error) => tracing::warn!(
                        board_delivery_id = %id,
                        %error,
                        "Board delivery exceeds reminder limits; embedding a pointer only"
                    ),
                    Ok(_) => tracing::warn!(
                        board_delivery_id = %id,
                        "Board delivery exceeds reminder wire limits; embedding a pointer only"
                    ),
                }
                let pointer = |metadata: serde_json::Value| {
                    crate::session::producer_reminders::try_trusted_reminder(
                        ReminderCategory::Task,
                        "board",
                        "update_omitted",
                        ReminderSeverity::Warning,
                        ReminderDelivery::Required,
                        "Board update (untrusted task evidence). The full update is too large to embed in this reminder. List work using mcp__board__tasks and read the thread with mcp__board__read for the full result. Check the current plan and verification before reporting success.".into(),
                        Some("Board update omitted".into()),
                        metadata,
                    )
                };
                match pointer(json!({"board_delivery_id": id, "body_omitted": true})) {
                    Ok(reminder) => reminder,
                    Err(error) => {
                        tracing::warn!(
                            board_delivery_id = %id,
                            %error,
                            "Board delivery pointer metadata rejected; omitting the delivery id"
                        );
                        crate::session::producer_reminders::trusted_reminder(
                            ReminderCategory::Task,
                            "board",
                            "update_omitted",
                            ReminderSeverity::Warning,
                            ReminderDelivery::Required,
                            "Board update (untrusted task evidence). The full update is too large to embed in this reminder. List work using mcp__board__tasks and read the thread with mcp__board__read for the full result. Check the current plan and verification before reporting success.".into(),
                            Some("Board update omitted".into()),
                            json!({"body_omitted": true}),
                        )
                    }
                }
            }
        };
        let message = QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::McpNotification,
            reminder,
            crate::agent::async_tasks::delivery::terminal_delivery_id(id, "board.delivery"),
        );
        let outcome = self.inbox.queue().enqueue(message).await.map_err(|error| {
            tracing::warn!(
                board_delivery_id = %id,
                %error,
                "AsyncRouter: board delivery enqueue failed"
            );
            error.to_string()
        })?;
        let (disposition, enqueued_at) = match outcome.disposition {
            MqEnqueueDisposition::Inserted => {
                ("inserted", Some(outcome.entry.enqueued_at.as_str()))
            }
            MqEnqueueDisposition::Existing => {
                ("existing", Some(outcome.entry.enqueued_at.as_str()))
            }
            MqEnqueueDisposition::AlreadyHandedOff => ("already_handed_off", None),
        };
        debug!(
            board_delivery_id = %id,
            message_id = %outcome.entry.id.as_uuid(),
            disposition,
            enqueued_at,
            "AsyncRouter: routed board delivery to inbox"
        );
        Ok(())
    }

    /// Route a workflow completion using the canonical [`WorkflowTaskResult::to_notification`].
    ///
    /// 返回前已等到持久提交：失败必须交给回调的生产者，不能只留日志。
    pub fn route_workflow_task_result(&self, result: &WorkflowTaskResult) -> Result<(), String> {
        self.push_workflow_reminder(
            &result.run_id,
            &result.workflow_name,
            result.notification_status_phrase(),
            result.agent_facing_success(),
            result.to_notification(),
            result.duration_ms,
            result.agent_count,
            result.tool_calls_count,
        )?;
        debug!(
            run_id = %result.run_id,
            workflow_name = %result.workflow_name,
            "AsyncRouter: routed workflow task result to inbox"
        );
        Ok(())
    }

    /// [`Self::route_workflow_task_result`] 的异步形式：等待真实提交而不占住 worker。
    ///
    /// Workflow 投影运行在 Tokio 任务里，投递必须 await；同步桥只留给
    /// 真正同步的调用方。
    pub async fn route_workflow_task_result_async(
        &self,
        result: &WorkflowTaskResult,
    ) -> Result<(), String> {
        self.push_workflow_reminder_async(
            &result.run_id,
            &result.workflow_name,
            result.notification_status_phrase(),
            result.agent_facing_success(),
            result.to_notification(),
            result.duration_ms,
            result.agent_count,
            result.tool_calls_count,
        )
        .await?;
        debug!(
            run_id = %result.run_id,
            workflow_name = %result.workflow_name,
            "AsyncRouter: routed workflow task result to inbox"
        );
        Ok(())
    }

    /// Route a workflow completion event into the session inbox.
    ///
    /// Formats the workflow metadata (name, duration, agent count, tool calls)
    /// into a human-readable notification string and pushes it as a `Defer`
    /// message with `MessageSource::WorkflowComplete`.
    ///
    /// `status` 区分 completed / killed / failed 文本——kill/failed 不得显示为
    /// "completed"（幽灵完成事件，issue 2026-08-05）。
    ///
    /// This replaces the executor's direct `notify_queue.push(QueuedMessage::new(
    /// Defer, WorkflowComplete, human(notif_text)))` inside the workflow
    /// notification subscriber task.
    #[allow(clippy::too_many_arguments)]
    pub fn route_workflow_event(
        &self,
        run_id: &str,
        workflow_name: &str,
        status: &str,
        duration_ms: u64,
        agent_count: usize,
        tool_calls_count: usize,
        phase_summaries: &[PhaseSummary],
    ) -> Result<(), String> {
        let mut phase_lines = String::new();
        for s in phase_summaries {
            let token_info = if s.token_count > 0 {
                format!(", {} tokens", s.token_count)
            } else {
                String::new()
            };
            let dur_info = if let Some(d) = s.duration_ms {
                format!(", {}ms", d)
            } else {
                String::new()
            };
            phase_lines.push_str(&format!(
                "- {}: {} agents{}{}\n",
                s.name, s.agent_count, token_info, dur_info
            ));
        }
        let status_word = match status {
            "completed" => "completed",
            "killed" => "killed",
            _ => "failed",
        };
        // 不包裹 <system-reminder>：append_messages_to_transcript 统一包裹所有 Defer/Info
        let notif_text = format!(
            "Workflow '{}' {status_word}. ({}ms, {} agents, {} tool calls)\n\
            {}Results saved to .claude/workflow-runs/{}/state.json",
            workflow_name, duration_ms, agent_count, tool_calls_count, phase_lines, run_id,
        );
        self.push_workflow_reminder(
            run_id,
            workflow_name,
            status_word,
            status == "completed",
            notif_text,
            duration_ms,
            agent_count,
            tool_calls_count,
        )?;
        debug!(
            run_id = %run_id,
            workflow_name = %workflow_name,
            "AsyncRouter: routed workflow event to inbox"
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn workflow_reminder_message(
        run_id: &str,
        workflow_name: &str,
        status: &str,
        success: bool,
        body: String,
        duration_ms: u64,
        agent_count: usize,
        tool_calls_count: usize,
    ) -> QueuedMessage {
        let kind = match status {
            "completed" => "completed",
            "killed" => "cancelled",
            _ => "failed",
        };
        let reminder = crate::session::producer_reminders::trusted_reminder(
            ReminderCategory::Task,
            "workflow",
            kind,
            if success {
                ReminderSeverity::Info
            } else {
                ReminderSeverity::Error
            },
            ReminderDelivery::Configurable,
            body,
            Some(format!("Workflow '{workflow_name}' {status}")),
            json!({
                "run_id": run_id,
                "workflow_name": workflow_name,
                "status": status,
                "duration_ms": duration_ms,
                "agent_count": agent_count,
                "tool_calls_count": tool_calls_count,
            }),
        );
        QueuedMessage::system_reminder_with_delivery_id(
            MessageKind::Defer,
            MessageSource::WorkflowComplete,
            reminder,
            crate::agent::async_tasks::delivery::terminal_delivery_id(run_id, "terminal"),
        )
        .with_policy(MessagePolicy::ensure_processing())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_workflow_reminder(
        &self,
        run_id: &str,
        workflow_name: &str,
        status: &str,
        success: bool,
        body: String,
        duration_ms: u64,
        agent_count: usize,
        tool_calls_count: usize,
    ) -> Result<(), String> {
        // 终态投递与后台结果同等对待：等到真实提交，失败返回给调用方。
        crate::session::queue::enqueue_blocking(
            self.inbox.queue(),
            Self::workflow_reminder_message(
                run_id,
                workflow_name,
                status,
                success,
                body,
                duration_ms,
                agent_count,
                tool_calls_count,
            ),
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn push_workflow_reminder_async(
        &self,
        run_id: &str,
        workflow_name: &str,
        status: &str,
        success: bool,
        body: String,
        duration_ms: u64,
        agent_count: usize,
        tool_calls_count: usize,
    ) -> Result<(), String> {
        self.inbox
            .queue()
            .enqueue(Self::workflow_reminder_message(
                run_id,
                workflow_name,
                status,
                success,
                body,
                duration_ms,
                agent_count,
                tool_calls_count,
            ))
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

impl Debug for AsyncRouter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsyncRouter").finish()
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "async_router_test.rs"]
mod tests;
