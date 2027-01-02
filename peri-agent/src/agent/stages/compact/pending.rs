//! The worker never owns a session, turn, history writer or event sender.
//! Closing or rewinding invalidates its ticket. Stop only revokes re-entry.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::CompactReason;
use crate::agent::compact_v2::handoff::HandoffSnapshot;
use crate::agent::compact_v2::{generation, CompactConfig};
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
}

pub(super) struct Job {
    epoch: u64,
    session: Option<ThreadId>,
    config: CompactConfig,
    reason: CompactReason,
    pub(super) snapshot: HandoffSnapshot,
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
    /// 调度来源：受挫请求只在超窗触发时把摘要失败暴露为轮次错误。
    pub(super) fn reason(&self) -> CompactReason {
        self.reason
    }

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
        state.job.take().is_some()
    }

    pub(super) fn validate(&self, job: &Job) -> AgentResult<()> {
        if self.state.lock().epoch != job.epoch {
            return Err(AgentError::LlmError(
                "Compact publication was revoked".into(),
            ));
        }
        Ok(())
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

    pub(super) fn has_job(&self) -> bool {
        self.state.lock().job.is_some()
    }

    pub(in crate::agent::stages) fn completion(&self) -> Option<watch::Receiver<()>> {
        self.state.lock().job.as_ref().map(|job| job.ready.clone())
    }

    pub(super) fn start(
        &self,
        ctx: &StageContext,
        config: &CompactConfig,
        reason: CompactReason,
    ) -> AgentResult<bool> {
        let Some(worker) = ctx.compact.compact_llm.clone() else {
            return Ok(false);
        };
        let epoch = {
            let state = self.state.lock();
            if state.job.is_some() {
                return Ok(true);
            }
            if self.publishing.load(Ordering::Acquire) {
                return Ok(false);
            }
            state.epoch
        };
        let context_budget = ctx
            .compact
            .context_budget
            .as_ref()
            .filter(|budget| budget.context_window > 0);
        let context_window = context_budget.map(|budget| budget.context_window);
        let hard_cap_tokens = context_budget
            .map(|budget| u64::from(budget.context_window.saturating_sub(budget.output_reserve)));
        let fixed_prefix_tokens = super::context_pressure::fixed_prefix_tokens(ctx);
        let (session, snapshot, messages) = {
            let transcript = ctx.session.transcript.read();
            let Some((snapshot, messages)) = HandoffSnapshot::capture(
                &transcript,
                config,
                context_window,
                hard_cap_tokens,
                fixed_prefix_tokens,
            )?
            else {
                return Ok(false);
            };
            (
                transcript.idempotent_reminder_port().map(|port| port.1),
                snapshot,
                messages,
            )
        };
        let mut state = self.state.lock();
        if state.job.is_some() {
            return Ok(true);
        }
        if self.publishing.load(Ordering::Acquire)
            || epoch != state.epoch
            || ctx.session.turn.is_cancelled()
        {
            return Ok(false);
        }

        ctx.model_view.release();
        let operation = ctx.compact.model_operations.fetch_add(1, Ordering::Relaxed);
        let step = ctx.session.turn.current_step();
        let attribution = ctx.model_call_context("compact", format!("compact:{step}:{operation}"));
        let settings = config.clone();
        let window = generation::SummaryWindow {
            context_window,
            hard_cap_tokens,
            fixed_prefix_tokens,
        };
        let (signal, ready) = watch::channel(());
        let task = tokio::spawn(async move {
            let _completion = signal;
            let model = ScopedModel::new(worker.as_ref(), attribution);
            tokio::time::timeout(
                Duration::from_secs(180),
                generation::generate(messages, &model, &settings, window),
            )
            .await
            .map_err(|_| AgentError::LlmError("background compact timed out".into()))?
        });
        let tokens = ctx
            .compact
            .token_tracker
            .read()
            .estimated_context_tokens()
            .unwrap_or(0);
        let threshold = context_window.filter(|window| *window > 0).map(|window| {
            (f64::from(window) * config.effective_async_compact_threshold()).ceil() as u64
        });
        let tail_budget = snapshot.tail_budget();
        tracing::info!(
            step,
            operation,
            trigger = reason.as_str(),
            tokens,
            threshold,
            fixed_prefix_tokens,
            tail_budget,
            context_window,
            agent_id = %ctx.session.agent_id,
            session_id = ?ctx.project_session_id(),
            "scheduled asynchronous compact"
        );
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
            snapshot,
            config: config.clone(),
            reason,
            ready,
            task,
            publishing: None,
        });
        Ok(true)
    }
}
