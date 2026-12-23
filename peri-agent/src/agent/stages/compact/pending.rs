//! One speculative Full per live turn at a time. The worker has no history writer.
//! Compact is the only stage that can activate the reserved, invisible message.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::task::JoinHandle;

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

#[derive(Default)]
pub(crate) struct PendingCompact {
    job: Mutex<Option<Job>>,
    // A failing provider must not be retried on every new usage sample.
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
pub(crate) struct TurnGuard(Arc<PendingCompact>);

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.0.cancel();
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

    pub(super) fn cancel(&self) {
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
        let Some(job) = self.job.lock().take() else {
            return Poll::Continue;
        };
        if resident
            || config != &job.config
            || job.capabilities != ctx.runtime.llm.provider_capabilities()
            || !ctx
                .compact
                .compact_llm
                .as_ref()
                .is_some_and(|model| Arc::ptr_eq(model, &job.model))
            || ctx.session.transcript.read().compact_prefix() != job.prefix
        {
            tracing::info!(slot = ?job.slot, "discarded stale compact reservation");
            return Poll::Continue;
        }
        if due || job.task.is_finished() {
            return Poll::Publish(job);
        }
        *self.job.lock() = Some(job);
        Poll::Running
    }
}

impl Job {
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
        transcript: &MessageTranscript,
    ) -> AgentResult<PreparedFull> {
        let ready = (&mut self.task)
            .await
            .map_err(|error| AgentError::LlmError(format!("compact worker: {error}")))??;
        if transcript.compact_prefix() != self.prefix || transcript.has_staged() {
            return Err(AgentError::LlmError("compact prefix changed".into()));
        }
        Ok(ready)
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
    transcript.reserve_compact_slot(slot).await?;
    let cancel = ctx.session.turn.cancel_token.clone();
    let worker = model.clone();
    let settings = config.clone();
    let task = tokio::spawn(async move {
        let scoped = ScopedModel::new(worker.as_ref(), attribution);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AgentError::Interrupted),
            result = tokio::time::timeout(
                Duration::from_secs(180),
                plan.generate(&scoped, &settings),
            ) => result.map_err(|_| AgentError::LlmError("background compact timed out".into()))?,
        }
    });
    *pending.job.lock() = Some(Job {
        slot,
        prefix: transcript.compact_prefix(),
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
