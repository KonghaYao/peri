//! Session-scoped speculative Full: one background summary at a time. The worker has no
//! history writer; Compact is the only stage that can activate the reserved, invisible
//! message. Normal turn exit keeps the task alive; a later Compact observation restores
//! the slot and publishes, while explicit cancel/close/rewind invalidates it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::agent::compact_v2::full::{capture_full, PreparedFull};
use crate::agent::compact_v2::{
    skipped_result, CompactConfig, CompactOutcome, CompactResult, ProviderCapabilities,
};
use crate::agent::events::CompactStrategy;
use crate::agent::model_call::ScopedModel;
use crate::agent::stages::StageContext;
use crate::error::{AgentError, AgentResult};
use crate::messages::{BaseMessage, MessageId};
use crate::session::async_result_mailbox::ProtectedResults;
use crate::session::MessageTranscript;

/// 会话级后台异步摘要任务状态（最多一个在途任务；跨 turn 存活）。
#[derive(Default)]
pub struct PendingCompact {
    job: Mutex<Option<Job>>,
    // A failing provider must not be retried on every new usage sample in the same turn.
    failed_this_turn: AtomicBool,
}

// Internal short-lived enum: `Publish(Job)` is built only on low-frequency compact publish paths; keeping the payload by value avoids extra heap allocation and indirection.
#[allow(clippy::large_enum_variant)]
pub(super) enum Poll {
    Continue,
    Running,
    Publish(Job),
}

pub(super) struct Job {
    slot: MessageId,
    prefix: (u64, u64),
    prefix_ids: Vec<MessageId>,
    cancel: Arc<CancellationToken>,
    capabilities: ProviderCapabilities,
    model: Arc<dyn peri_model::Model>,
    config: CompactConfig,
    task: JoinHandle<AgentResult<PreparedFull>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Loop exits include errors and early returns, and another StageContext clone may survive.
/// A normal turn exit only resets the per-turn failure latch; the session-scoped task keeps
/// running until a later Compact observes it or an explicit invalidation drops it.
pub(crate) struct TurnGuard(Arc<PendingCompact>);

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.0.failed_this_turn.store(false, Ordering::Relaxed);
    }
}

impl PendingCompact {
    pub(super) fn failed(&self, before: usize, error: AgentError) -> CompactResult {
        self.failed_this_turn.store(true, Ordering::Relaxed);
        tracing::warn!(%error, "background compact failed");
        CompactResult {
            strategy: CompactStrategy::Full,
            outcome: CompactOutcome::FullFailed,
            failure: Some(error),
            ..skipped_result(before)
        }
    }

    /// Drop any uncommitted background summary (explicit cancel, close, or rewind).
    pub fn cancel(&self) {
        self.job.lock().take();
    }

    pub(crate) fn turn_guard(self: &Arc<Self>) -> TurnGuard {
        TurnGuard(self.clone())
    }

    pub(super) fn poll(
        &self,
        ctx: &StageContext,
        config: &CompactConfig,
        resident: bool,
        due: bool,
    ) -> Poll {
        let mut pending = self.job.lock();
        let Some(job) = pending.take() else {
            return Poll::Continue;
        };
        if job.cancel.is_cancelled() {
            tracing::info!(slot = ?job.slot, "discarded cancelled compact reservation");
            return Poll::Continue;
        }
        let recoverable = {
            let transcript = ctx.session.transcript.read();
            transcript.compact_prefix() == job.prefix || job.restore_position(&transcript).is_some()
        };
        if resident
            || config != &job.config
            || job.capabilities != ctx.runtime.llm.provider_capabilities()
            || !ctx
                .compact
                .compact_llm
                .as_ref()
                .is_some_and(|model| Arc::ptr_eq(model, &job.model))
            || !recoverable
        {
            tracing::info!(slot = ?job.slot, "discarded stale compact reservation");
            return Poll::Continue;
        }
        if due || job.task.is_finished() {
            return Poll::Publish(job);
        }
        *pending = Some(job);
        Poll::Running
    }
}

impl Job {
    fn restore_position(&self, transcript: &MessageTranscript) -> Option<usize> {
        // Same-instance edits are governed strictly by `prefix_generation`.
        if transcript.view_revision().instance == self.prefix.0
            || transcript.get(self.slot).is_some()
        {
            return None;
        }
        let mut matched = 0usize;
        let mut inserted_after = None;
        for (index, entry) in transcript.entries().iter().enumerate() {
            if transcript.is_excluded(entry.id()) {
                continue;
            }
            if matched < self.prefix_ids.len() {
                if self.prefix_ids[matched] != entry.id() {
                    return None;
                }
                matched += 1;
                inserted_after = Some(index);
            }
            if matched == self.prefix_ids.len() {
                break;
            }
        }
        if matched != self.prefix_ids.len() {
            return None;
        }
        let position = inserted_after
            .map(|index| index + 1)
            .unwrap_or_else(|| transcript.ancestor_len());
        Some(position.max(transcript.ancestor_len()))
    }

    pub(super) fn retained_work(&self, transcript: &MessageTranscript) -> bool {
        crate::agent::stages::compact_progress::CompactBudgetRecovery::has_new_work_after(
            Some(self.slot),
            transcript,
            true,
        )
    }

    /// Only generation failures are eligible for foreground fallback. A failed
    /// publication may already have reached durable storage.
    pub(super) async fn finish(
        mut self,
        transcript: &mut MessageTranscript,
    ) -> AgentResult<(PreparedFull, bool)> {
        if self.cancel.is_cancelled() {
            return Err(AgentError::Interrupted);
        }
        let _ = self.validate_prefix(transcript)?;
        let ready = (&mut self.task)
            .await
            .map_err(|error| AgentError::LlmError(format!("compact worker: {error}")))??;
        if self.cancel.is_cancelled() {
            return Err(AgentError::Interrupted);
        }
        if let Some(position) = self.validate_prefix(transcript)? {
            transcript
                .restore_compact_slot(self.slot, position)
                .map_err(|error| {
                    AgentError::LlmError(format!("compact slot restore failed: {error}"))
                })?;
            self.prefix = transcript.compact_prefix();
        }
        if transcript.has_staged() || transcript.compact_prefix() != self.prefix {
            return Err(AgentError::LlmError("compact prefix changed".into()));
        }
        let retained_work = self.retained_work(transcript);
        Ok((ready, retained_work))
    }

    fn validate_prefix(&self, transcript: &MessageTranscript) -> AgentResult<Option<usize>> {
        if transcript.has_staged() {
            return Err(AgentError::LlmError("compact prefix changed".into()));
        }
        if transcript.compact_prefix() == self.prefix {
            return Ok(None);
        }
        // Same-instance edits are governed strictly by `prefix_generation`.
        if transcript.view_revision().instance == self.prefix.0 {
            return Err(AgentError::LlmError("compact prefix changed".into()));
        }
        let Some(position) = self.restore_position(transcript) else {
            return Err(AgentError::LlmError("compact prefix changed".into()));
        };
        Ok(Some(position))
    }
}

pub(super) async fn start(
    ctx: &StageContext,
    transcript: &mut MessageTranscript,
    protected: &ProtectedResults,
    config: &CompactConfig,
    attribution: Option<peri_model::ModelCallContext>,
) -> AgentResult<()> {
    let Some(model) = ctx.compact.compact_llm.clone() else {
        return Ok(());
    };
    let pending = &ctx.compact.pending_compact;
    if !transcript.supports_compact_slots()
        || transcript.has_staged()
        || !protected.is_empty()
        || pending.failed_this_turn.load(Ordering::Relaxed)
        || pending.job.lock().is_some()
        || ctx.session.turn.cancel_token.is_cancelled()
        || !closed_prefix(transcript)
    {
        return Ok(());
    }

    ctx.model_view.release();
    let plan = capture_full(transcript, model.as_ref(), protected)?;
    if !plan.has_history {
        return Ok(());
    }
    let slot = plan.summary_id;
    let prefix_ids: Vec<MessageId> = transcript
        .entries()
        .iter()
        .filter(|entry| !transcript.is_excluded(entry.id()))
        .map(|entry| entry.id())
        .collect();
    transcript.reserve_compact_slot(slot).await?;
    let cancel = ctx.session.turn.cancel_token.clone();
    let task_cancel = cancel.clone();
    let worker = model.clone();
    let settings = config.clone();
    let task = tokio::spawn(async move {
        let scoped = ScopedModel::new(worker.as_ref(), attribution);
        tokio::select! {
            biased;
            _ = task_cancel.cancelled() => Err(AgentError::Interrupted),
            result = tokio::time::timeout(
                Duration::from_secs(180),
                plan.generate(&scoped, &settings),
            ) => result.map_err(|_| AgentError::LlmError("background compact timed out".into()))?,
        }
    });
    *pending.job.lock() = Some(Job {
        slot,
        prefix: transcript.compact_prefix(),
        prefix_ids,
        cancel,
        capabilities: ctx.runtime.llm.provider_capabilities(),
        model,
        config: config.clone(),
        task,
    });
    tracing::info!(?slot, "reserved background compact");
    Ok(())
}

// Only speculate on complete canonical exchanges. Unknown native dependencies or
// nonstandard result encodings keep the existing foreground path.
fn closed_prefix(transcript: &MessageTranscript) -> bool {
    let mut open = HashSet::new();
    for entry in transcript.entries() {
        if transcript.is_excluded(entry.id()) {
            continue;
        }
        let Some(message) = entry.as_message() else {
            continue;
        };
        if message.message_content().has_provider_state() {
            return false;
        }
        for call in message.tool_calls() {
            if !open.insert(call.id.as_str()) {
                return false;
            }
        }
        if let BaseMessage::Tool { tool_call_id, .. } = message {
            if !open.remove(tool_call_id.as_str()) {
                return false;
            }
        }
    }
    open.is_empty()
}
