//! Runtime-budget reminders for long-running background sub-agents.
//!
//! Agent calls return a background receipt immediately, so the main agent can
//! lose sight of how long a child has been running. Informational reminders at
//! 30 minutes and 1 hour are queued without waking the loop; at 1.5 and 2 hours
//! the reminder is a loop-waking `Defer` warning so the main agent can decide
//! whether to keep waiting, guide, or cancel the child.

use std::time::Duration;

use peri_acp_types::session::{InboxHandle, MessageKind, MessageSource, QueuedMessage};
use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};
use tokio_util::sync::CancellationToken;

use crate::session::producer_reminders::try_trusted_reminder;

const REMINDER_SOURCE: &str = "subagent_runtime";

struct ReminderStep {
    after_minutes: u64,
    label: &'static str,
    kind: MessageKind,
    severity: ReminderSeverity,
}

const REMINDER_STEPS: [ReminderStep; 4] = [
    ReminderStep {
        after_minutes: 30,
        label: "30 分钟",
        kind: MessageKind::Info,
        severity: ReminderSeverity::Info,
    },
    ReminderStep {
        after_minutes: 60,
        label: "1 小时",
        kind: MessageKind::Info,
        severity: ReminderSeverity::Info,
    },
    ReminderStep {
        after_minutes: 90,
        label: "1.5 小时",
        kind: MessageKind::Defer,
        severity: ReminderSeverity::Warning,
    },
    ReminderStep {
        after_minutes: 120,
        label: "2 小时",
        kind: MessageKind::Defer,
        severity: ReminderSeverity::Warning,
    },
];

/// Aborts the reminder task when the child execution ends (normal, cancelled, or panic).
pub(crate) struct RuntimeReminderGuard(Option<tokio::task::JoinHandle<()>>);

impl RuntimeReminderGuard {
    fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }
}

impl Drop for RuntimeReminderGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

pub(crate) fn spawn_runtime_reminders(
    inbox: InboxHandle,
    task_id: String,
    child_thread_id: String,
    agent_name: String,
    cancel: CancellationToken,
) -> RuntimeReminderGuard {
    let handle = tokio::spawn(async move {
        let start = tokio::time::Instant::now();
        for step in REMINDER_STEPS {
            let deadline = start + Duration::from_secs(step.after_minutes * 60);
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {}
                _ = cancel.cancelled() => return,
            }
            let wakes_loop = step.kind.wakes_up();
            let body = if wakes_loop {
                format!(
                    "后台子 agent「{agent_name}」已运行 {label}（task_id: {task_id}，child_thread_id: {child_thread_id}），正在消耗你的时间预算。请决定继续等待、发送指令或取消该任务。",
                    label = step.label,
                )
            } else {
                format!(
                    "后台子 agent「{agent_name}」已运行 {label}（task_id: {task_id}，child_thread_id: {child_thread_id}）。这是时间预算提示；如需干预，可查看进度、发送指令或取消该任务。",
                    label = step.label,
                )
            };
            let reminder = match try_trusted_reminder(
                ReminderCategory::Task,
                REMINDER_SOURCE,
                &format!("runtime_{}m", step.after_minutes),
                step.severity,
                ReminderDelivery::Required,
                body,
                Some(format!("子 agent {agent_name} 已运行 {}", step.label)),
                serde_json::json!({
                    "task_id": task_id.clone(),
                    "child_thread_id": child_thread_id.clone(),
                    "agent_name": agent_name.clone(),
                    "elapsed_minutes": step.after_minutes,
                    "threshold_minutes": step.after_minutes,
                    "wakes_loop": wakes_loop,
                }),
            ) {
                Ok(reminder) => reminder,
                Err(error) => {
                    tracing::warn!(%error, "subagent runtime reminder rejected");
                    return;
                }
            };
            if let Err(error) = inbox
                .enqueue(QueuedMessage::system_reminder(
                    step.kind,
                    MessageSource::SystemInjected,
                    reminder,
                ))
                .await
            {
                tracing::debug!(%error, "subagent runtime reminder enqueue failed");
                return;
            }
        }
    });
    RuntimeReminderGuard::new(handle)
}
