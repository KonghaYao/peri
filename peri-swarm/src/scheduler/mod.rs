//! Automation scheduler: due schedules become invocations, invocations are
//! delivered to their targets.
//!
//! One tick is [`Scheduler::run_once`]: claim due schedules, claim queued
//! invocations, deliver each claimed invocation. Exactly one replica admits an
//! occurrence because [`crate::store::AutomationStore::claim_automation`] is a
//! compare-and-set and `(automation_id, scheduled_at)` is unique; exactly one
//! worker holds an invocation lease. This module only sequences those calls and
//! maps a delivery error to the official states of `plan §5.3`.
//!
//! A missed occurrence (process stopped past `next_run_at`) is delivered once
//! with its stored `scheduled_at`, then the schedule advances to the first
//! occurrence after `now` (`plan §5.1`); a replica that crashes mid-delivery
//! loses its lease and another replica retries, where the deterministic session
//! id / `input_id` makes the second attempt idempotent.

mod cron;
mod delivery;
#[cfg(test)]
#[path = "delivery_test.rs"]
mod tests;
mod wiring;

pub(crate) use cron::{initial_next_run_at, next_occurrence, resumed_next_run_at};
pub use wiring::spawn;

use std::path::PathBuf;
use std::sync::Arc;

use crate::config::AutomationsConfig;
use crate::domain::official::unix_now;
use crate::domain::{
    issue_id, AutomationSchedule, AutomationStatus, ClaimAutomation, InvocationDone,
    InvocationError, InvocationRow, InvocationSource, InvocationStatus, SwarmError,
    AUTOMATION_INVOCATION_ID_PREFIX,
};
use crate::store::{AutomationStore, StoreError, SwarmStore};

use delivery::{deliver_invocation, DeliveryResult, DeliveryTargets};

/// Parsed scheduler knobs and the process facts one tick needs.
pub(crate) struct Scheduler {
    targets: Arc<dyn DeliveryTargets>,
    store: Arc<dyn SwarmStore>,
    workspace_root: PathBuf,
    config: AutomationsConfig,
    /// Stable per-process claim identity; `finish`/`release` compare it.
    worker: String,
}

impl Scheduler {
    pub(crate) fn new(
        targets: Arc<dyn DeliveryTargets>,
        store: Arc<dyn SwarmStore>,
        workspace_root: PathBuf,
        config: AutomationsConfig,
    ) -> Self {
        Self {
            targets,
            store,
            workspace_root,
            config,
            worker: format!("automation-{}", uuid::Uuid::now_v7()),
        }
    }

    /// One scheduler tick at `now` (Unix seconds).
    ///
    /// Claiming happens before delivery so an occurrence that became due in
    /// this tick is delivered without waiting for the next one. A store failure
    /// aborts the tick and is retried; a per-row race is logged and skipped.
    pub(crate) async fn run_once(&self, now: i64) -> Result<(), SwarmError> {
        let automations = self.automations()?;
        self.enqueue_due(automations, now).await?;
        self.deliver_claimed(automations, now).await
    }

    fn automations(&self) -> Result<&dyn AutomationStore, SwarmError> {
        self.store
            .swarm_automations()
            .map_err(|error| unavailable("automations", error))
    }

    /// Step 1+2 of `plan §5.4`: probe due schedules, then let the store's CAS
    /// decide the single winner of each occurrence.
    async fn enqueue_due(&self, store: &dyn AutomationStore, now: i64) -> Result<(), SwarmError> {
        let due = store
            .list_due_automations(now, self.config.batch)
            .await
            .map_err(|error| unavailable("list_due_automations", error))?;
        for row in due {
            let Some(occurrence) = row.next_run_at else {
                continue;
            };
            let (next_status, next_run_at) = match &row.schedule {
                AutomationSchedule::Once { .. } => (AutomationStatus::Completed, None),
                AutomationSchedule::Periodic {
                    expression,
                    timezone,
                } => match next_occurrence(expression, timezone, now) {
                    Ok(next) => (AutomationStatus::Active, Some(next)),
                    Err(error) => {
                        tracing::error!(
                            automation_id = %row.id,
                            error = %error,
                            "cannot compute the next occurrence; the schedule stays due"
                        );
                        continue;
                    }
                },
            };
            let invocation = InvocationRow {
                automation_id: row.id.clone(),
                id: issue_id(AUTOMATION_INVOCATION_ID_PREFIX),
                created_at: now,
                scheduled_at: Some(occurrence),
                status: InvocationStatus::Queued,
                source: InvocationSource::scheduled(&row),
                session_id: None,
                error: None,
                skip_reason: None,
                claimed_by: None,
                lease_expires_at: None,
                attempts: 0,
                finished_at: None,
            };
            let claim = ClaimAutomation {
                id: row.id.clone(),
                expected_next_run_at: occurrence,
                next_status,
                next_run_at,
                invocation,
            };
            match store.claim_automation(claim).await {
                // Won, or another replica advanced it first: both are normal.
                Ok(true | false) => {}
                // The store refuses to enqueue a second invocation for the
                // same occurrence; fail closed and surface the broken invariant.
                Err(StoreError::Conflict(reason)) => {
                    tracing::error!(
                        automation_id = %row.id,
                        occurrence,
                        reason = %reason,
                        "occurrence uniqueness is violated; refusing a duplicate invocation"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        automation_id = %row.id,
                        error = %error,
                        "claim_automation failed; the next tick retries"
                    );
                }
            }
        }
        Ok(())
    }

    /// Step 3+4 of `plan §5.4`: lease queued invocations and deliver each one.
    async fn deliver_claimed(
        &self,
        store: &dyn AutomationStore,
        now: i64,
    ) -> Result<(), SwarmError> {
        let lease_until =
            now.saturating_add(i64::try_from(self.config.lease.as_secs()).unwrap_or(i64::MAX));
        let claimed = store
            .claim_invocations(now, self.config.batch, &self.worker, lease_until)
            .await
            .map_err(|error| unavailable("claim_invocations", error))?;
        if claimed.is_empty() {
            return Ok(());
        }
        let agents = self
            .store
            .swarm_agents()
            .map_err(|error| unavailable("agents", error))?;
        for invocation in claimed {
            let automation = match store.get_automation(&invocation.automation_id).await {
                Ok(Some(row)) => row,
                Ok(None) => {
                    // Deleted after the occurrence was enqueued: the delivery
                    // is abandoned, never replayed.
                    let result = DeliveryResult::Failed {
                        error: InvocationError::new(
                            "automation_not_found",
                            "the automation was deleted before delivery",
                        ),
                        pause: false,
                    };
                    self.finish(store, &invocation, result, now).await;
                    continue;
                }
                Err(error) => {
                    tracing::warn!(
                        automation_id = %invocation.automation_id,
                        error = %error,
                        "cannot read the automation; leaving the invocation to its lease"
                    );
                    continue;
                }
            };
            let result = deliver_invocation(
                self.targets.as_ref(),
                agents,
                &self.workspace_root,
                &automation,
                &invocation,
            )
            .await;
            let pause = matches!(&result, DeliveryResult::Failed { pause: true, .. });
            let finished = self.finish(store, &invocation, result, now).await;
            if pause && finished {
                self.pause_target_failed(store, &automation.id).await;
            }
        }
        Ok(())
    }

    /// Honours the current claim. `false` means the lease was already taken
    /// (another replica owns the delivery); a retryable failure below
    /// `max_attempts` releases the lease instead of writing a terminal state.
    async fn finish(
        &self,
        store: &dyn AutomationStore,
        invocation: &InvocationRow,
        result: DeliveryResult,
        now: i64,
    ) -> bool {
        let (status, session_id, error, skip_reason) = match result {
            DeliveryResult::Completed { session_id } => {
                (InvocationStatus::Completed, Some(session_id), None, None)
            }
            DeliveryResult::Skipped { reason } => {
                (InvocationStatus::Skipped, None, None, Some(reason))
            }
            DeliveryResult::Failed { error, .. } => {
                (InvocationStatus::Failed, None, Some(error), None)
            }
            DeliveryResult::Retry { error } => {
                if invocation.attempts < self.config.max_attempts {
                    tracing::debug!(
                        invocation_id = %invocation.id,
                        code = error.code,
                        "retryable delivery failure; released for the next tick"
                    );
                    if let Err(error) = store
                        .release_invocation(&invocation.automation_id, &invocation.id, &self.worker)
                        .await
                    {
                        tracing::warn!(
                            invocation_id = %invocation.id,
                            error = %error,
                            "release_invocation failed; the lease will expire"
                        );
                    }
                    return false;
                }
                (
                    InvocationStatus::Failed,
                    None,
                    Some(InvocationError::new(
                        "delivery_attempts_exhausted",
                        "delivery kept failing with a retryable error",
                    )),
                    None,
                )
            }
        };
        let done = InvocationDone {
            automation_id: invocation.automation_id.clone(),
            id: invocation.id.clone(),
            worker: self.worker.clone(),
            status,
            session_id,
            error,
            skip_reason,
            finished_at: now,
        };
        match store.finish_invocation(done).await {
            Ok(finished) => finished,
            Err(error) => {
                tracing::warn!(
                    invocation_id = %invocation.id,
                    error = %error,
                    "finish_invocation failed; the lease will expire"
                );
                false
            }
        }
    }

    async fn pause_target_failed(&self, store: &dyn AutomationStore, automation_id: &str) {
        match store
            .pause_automation(automation_id, Some("target_session_failed"))
            .await
        {
            Ok(_) => {}
            // Deleted or already paused concurrently: nothing to change. A
            // completed one-time schedule is reopened by the store when the
            // reason is `target_session_failed`.
            Err(StoreError::NotFound(_) | StoreError::Conflict(_)) => {}
            Err(error) => {
                tracing::warn!(
                    automation_id,
                    error = %error,
                    "pausing after target_session_failed failed"
                );
            }
        }
    }

    /// The process loop: one tick per configured interval until cancellation.
    async fn run(&self, shutdown: tokio_util::sync::CancellationToken) -> Result<(), String> {
        let mut ticker = tokio::time::interval(self.config.tick);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                _ = ticker.tick() => {
                    if let Err(error) = self.run_once(unix_now()).await {
                        tracing::warn!(error = %error, "automation scheduler tick failed");
                    }
                }
            }
        }
    }
}

fn unavailable(operation: &'static str, error: StoreError) -> SwarmError {
    tracing::warn!(
        operation,
        error = %error,
        "automation scheduler store operation failed"
    );
    SwarmError::registry_unavailable(operation)
}
