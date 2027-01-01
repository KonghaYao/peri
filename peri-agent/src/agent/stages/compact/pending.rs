//! The worker never owns a session, turn, history writer or event sender.
//! Closing or rewinding invalidates its ticket. Stop only revokes re-entry.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::agent::compact_v2::{
    generation,
    selection::{RejectedRanges, Retention, Segment},
    CompactConfig,
};
use crate::agent::events::CompactStrategy;
use crate::agent::events_v2::ObserveEvent;
use crate::agent::model_call::ScopedModel;
use crate::agent::stages::StageContext;
use crate::error::{AgentError, AgentResult};
use crate::thread::ThreadId;

#[derive(Default)]
pub struct PendingCompact {
    state: Mutex<State>,
    publishing: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    job: Option<Job>,
    epoch: u64,
    rejected: Arc<RejectedRanges>,
}

pub(super) struct Job {
    epoch: u64,
    session: Option<ThreadId>,
    config: CompactConfig,
    pub(super) selection: Segment,
    ready: watch::Receiver<()>,
    task: JoinHandle<AgentResult<String>>,
    publishing: Option<Arc<AtomicBool>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
        if let Some(lease) = &self.publishing {
            lease.store(false, Ordering::Release);
        }
    }
}

impl Job {
    pub(super) async fn result(&mut self, ctx: &StageContext) -> AgentResult<String> {
        let summary = (&mut self.task)
            .await
            .map_err(|e| AgentError::LlmError(format!("compact executor failed: {e}")))??;
        let owner = ctx
            .session
            .transcript
            .read()
            .idempotent_reminder_port()
            .map(|port| port.1);
        if self.epoch != ctx.compact.pending_compact.state.lock().epoch
            || self.session != owner
            || ctx.compact.compact_config.as_ref() != Some(&self.config)
        {
            return Err(AgentError::LlmError(
                "Compact reservation is no longer valid".into(),
            ));
        }
        Ok(summary)
    }
}

pub(super) fn retention(ctx: &StageContext) -> Retention {
    ctx.runtime
        .tools
        .read()
        .values()
        .map(|tool| (tool.name().to_lowercase(), tool.context_retention()))
        .collect()
}

impl PendingCompact {
    /// A completed result only needs its session-scoped delivery handle.
    pub fn is_running(&self) -> bool {
        self.publishing.load(Ordering::Acquire)
            || self
                .state
                .lock()
                .job
                .as_ref()
                .is_some_and(|job| !job.task.is_finished())
    }

    /// Explicit session invalidation. The normal turn Stop does not own this job.
    ///
    /// Returns whether an unpublished job was discarded so callers with a
    /// session event outlet can notify the client to clear its compacting row.
    pub fn cancel(&self) -> bool {
        let mut state = self.state.lock();
        state.epoch = state.epoch.wrapping_add(1);
        let discarded = state.job.take().is_some();
        state.rejected = Arc::default();
        discarded
    }

    pub(super) fn validate(&self, job: &Job) -> AgentResult<()> {
        if self.state.lock().epoch != job.epoch {
            return Err(AgentError::LlmError(
                "Compact publication was revoked".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn reject(&self, job: &Job) {
        let mut state = self.state.lock();
        if state.epoch == job.epoch {
            Arc::make_mut(&mut state.rejected).insert(&job.selection);
        }
    }

    pub(super) fn take_ready(&self) -> Option<Job> {
        let mut state = self.state.lock();
        // Only closing the channel signals completion, including panic/abort.
        if state.job.as_ref()?.ready.has_changed().is_err() {
            let mut job = state.job.take()?;
            // A ready result is still the session's sole work item while the
            // transcript validates and commits. Dropping the future releases it.
            self.publishing.store(true, Ordering::Release);
            job.publishing = Some(Arc::clone(&self.publishing));
            Some(job)
        } else {
            None
        }
    }

    pub(in crate::agent::stages) fn completion(&self) -> Option<watch::Receiver<()>> {
        self.state.lock().job.as_ref().map(|job| job.ready.clone())
    }

    pub(super) fn start(
        &self,
        ctx: &StageContext,
        config: &CompactConfig,
        required_saving: u64,
        min_window_gain: u64,
    ) -> AgentResult<bool> {
        let Some(worker) = ctx.compact.compact_llm.clone() else {
            return Ok(false);
        };
        let (epoch, rejected) = {
            let state = self.state.lock();
            if state.job.is_some() {
                return Ok(true);
            }
            if self.publishing.load(Ordering::Acquire) {
                return Ok(false);
            }
            (state.epoch, Arc::clone(&state.rejected))
        };
        let tools = retention(ctx);
        let limit = generation::input_limit(worker.as_ref(), config);
        let (session, selection, segment) = {
            let transcript = ctx.session.transcript.read();
            let Some((selection, segment)) = Segment::capture_excluding(
                &transcript,
                config,
                &tools,
                limit,
                required_saving,
                &rejected,
                min_window_gain,
            )?
            else {
                return Ok(false);
            };
            (
                transcript.idempotent_reminder_port().map(|port| port.1),
                selection,
                segment,
            )
        };
        let mut state = self.state.lock();
        if state.job.is_some() {
            return Ok(true);
        }
        if self.publishing.load(Ordering::Acquire)
            || epoch != state.epoch
            || ctx.session.turn.is_cancelled()
            || !Arc::ptr_eq(&state.rejected, &rejected)
        {
            return Ok(false);
        }

        ctx.model_view.release();
        let operation = ctx.compact.model_operations.fetch_add(1, Ordering::Relaxed);
        let step = ctx.session.turn.current_step();
        let attribution = ctx.model_call_context("compact", format!("compact:{step}:{operation}"));
        let settings = config.clone();
        let (signal, ready) = watch::channel(());
        let task = tokio::spawn(async move {
            let _completion = signal;
            let model = ScopedModel::new(worker.as_ref(), attribution);
            tokio::time::timeout(
                Duration::from_secs(180),
                generation::generate(segment, &model, &settings),
            )
            .await
            .map_err(|_| AgentError::LlmError("background compact timed out".into()))?
        });
        tracing::debug!(step, operation, "scheduled asynchronous compact");
        // CompactScheduled must be emitted before the job becomes visible so a
        // follow-up publish (CompactStarted) can never be observed first.
        ctx.runtime
            .event_bus
            .emit_observe(ObserveEvent::CompactScheduled {
                attempt_id: ctx.attempt_id().clone(),
                agent_id: ctx.session.agent_id,
                step,
                strategy: CompactStrategy::Async,
            });
        state.job = Some(Job {
            session,
            epoch,
            selection,
            config: config.clone(),
            ready,
            task,
            publishing: None,
        });
        Ok(true)
    }
}
