//! A child runner owns its own settlement deadline and handoff.
//! No timer or task registry keeps a foreground RCRA loop alive.
use crate::agent::stages::SessionHandle;
use crate::session::transcript::MessageTranscript;
use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};
use peri_acp_types::tasks::BgTaskKind;
use std::time::Duration;
use tokio::time::Instant;

/// Deadline for an explicit child handoff.
pub(crate) const HANDOFF_MAX_WAIT: Duration = Duration::from_secs(120);

/// Effective bounded-wait window.
///
/// Production always uses [`HANDOFF_MAX_WAIT`]. The `test-support` feature adds
/// an environment override so an end-to-end test can exercise the bound without
/// waiting two minutes; the feature is never enabled by a production build.
pub(crate) fn handoff_max_wait() -> Duration {
    #[cfg(feature = "test-support")]
    if let Ok(raw) = std::env::var("PERI_TEST_HANDOFF_MAX_WAIT_MS") {
        if let Ok(ms) = raw.parse::<u64>() {
            return Duration::from_millis(ms);
        }
    }
    HANDOFF_MAX_WAIT
}

/// Shared deadline for settling a child execution and handing off its outstanding work.
#[derive(Debug, Default)]
pub struct ChildSettlementWindow {
    deadline: parking_lot::Mutex<Option<Instant>>,
}

impl ChildSettlementWindow {
    pub fn start(&self) -> Instant {
        *self
            .deadline
            .lock()
            .get_or_insert_with(|| Instant::now() + handoff_max_wait())
    }

    pub fn deadline(&self) -> Option<Instant> {
        *self.deadline.lock()
    }

    #[must_use]
    pub fn is_started(&self) -> bool {
        self.deadline.lock().is_some()
    }

    #[must_use]
    pub fn expired(&self) -> bool {
        self.deadline()
            .is_some_and(|deadline| Instant::now() >= deadline)
    }
}

/// One unsettled task as recorded in the handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingHandoffTask {
    pub task_id: String,
    pub kind: BgTaskKind,
    /// Session that owns the task projection, scope and reconciliation.
    pub owner_session_id: Option<String>,
    /// Owner identity (MCP instance identity, …) when known.
    pub owner_identity: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum HandoffCommitError {
    #[error("handoff_capability_unavailable")]
    MissingCapability,
    #[error("handoff_persistence_failed: {0}")]
    Persistence(#[from] anyhow::Error),
}

pub async fn commit_child_handoff(
    session: &SessionHandle,
    owner: &crate::session::subagent::ParkedChildOwner,
    reason: crate::session::subagent::ChildHandoffReason,
    received_messages: Vec<peri_acp_types::messages::MessageId>,
    unprocessed_tool_calls: Vec<String>,
) -> Result<crate::session::subagent::ChildHandoffReceipt, HandoffCommitError> {
    use crate::session::subagent::ChildHandoffReceipt;
    let execution = session.turn.execution_binding();
    let queued = owner
        .queue
        .snapshot()
        .await
        .map_err(|error| HandoffCommitError::Persistence(anyhow::anyhow!(error)))?;
    let mut message_ids = received_messages;
    message_ids.extend(queued.iter().filter_map(|message| {
        message
            .delivery_id
            .or_else(|| message.message().map(crate::messages::BaseMessage::id))
    }));
    let receipt = owner
        .freeze_receipt(ChildHandoffReceipt {
            child_thread_id: owner.child_thread_id.clone(),
            execution,
            owner_session_id: owner.child_thread_id.clone(),
            reason,
            tasks: owner.manager.pending_handoff_tasks(),
            message_ids,
            message_sequences: queued
                .iter()
                .filter_map(|message| message.admission_sequence)
                .collect(),
            unprocessed_tool_calls,
            canonical_message_id: peri_acp_types::messages::MessageId::new(),
        })
        .map_err(|error| HandoffCommitError::Persistence(anyhow::anyhow!(error)))?;
    let reminder = crate::session::producer_reminders::try_trusted_reminder(
        ReminderCategory::Task, "subagent_task_lifecycle", "child_tasks_handed_off",
        ReminderSeverity::Error, ReminderDelivery::Required,
        format!("子 Agent 本次委派未完成，计算已结束。child_thread_id: {}；资源 owner: {}；未结任务: {}；未推理 tool calls: {}。Shell 状态未改变。结果留在原 child 队列，不自动恢复旧 run；需要显式 Agent(resume_thread_id, prompt) 继续分析。",
            receipt.child_thread_id, receipt.owner_session_id,
            receipt.tasks.iter().map(|task| task.task_id.as_str()).collect::<Vec<_>>().join(", "),
            receipt.unprocessed_tool_calls.join(", ")),
        Some("本次委派未完成，资源已保留".into()),
        serde_json::json!({
            "child_thread_id": receipt.child_thread_id,
            "execution": receipt.execution,
            "owner_session_id": receipt.owner_session_id,
            "reason": format!("{:?}", receipt.reason),
            "task_ids": receipt.tasks.iter().map(|task| &task.task_id).collect::<Vec<_>>(),
            "message_ids": receipt.message_ids,
            "message_sequences": receipt.message_sequences,
            "unprocessed_tool_calls": receipt.unprocessed_tool_calls,
        }),
    ).map_err(|error| HandoffCommitError::Persistence(anyhow::anyhow!(error)))?;
    let port = session.transcript.read().idempotent_reminder_port();
    let (resources, thread_id, writer) = port.ok_or(HandoffCommitError::MissingCapability)?;
    let result = async {
        if let Some(writer) = writer {
            MessageTranscript::flush_via_tx(&writer).await?;
        }
        resources
            .append_reminder_if_absent(&thread_id, receipt.canonical_message_id, &reminder)
            .await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = result {
        tracing::error!(child_thread_id = %receipt.child_thread_id, %error, "handoff_persistence_failed");
        return Err(HandoffCommitError::Persistence(error));
    }
    session
        .transcript
        .write()
        .mirror_committed_reminder(receipt.canonical_message_id, reminder);
    owner
        .retain_receipt(receipt.clone())
        .map_err(|error| HandoffCommitError::Persistence(anyhow::anyhow!(error)))?;
    Ok(receipt)
}

#[cfg(test)]
#[path = "handoff_test.rs"]
mod tests;
