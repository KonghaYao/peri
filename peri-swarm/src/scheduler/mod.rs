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
pub(crate) use wiring::run;
pub use wiring::{run_once, spawn};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::{timeout_at, Instant};

use crate::config::AutomationsConfig;
use crate::domain::official::unix_now;
use crate::domain::{
    issue_id, AutomationSchedule, AutomationStatus, AutomationTarget, ClaimAutomation,
    InvocationDone, InvocationError, InvocationPause, InvocationRow, InvocationSource,
    InvocationStatus, PauseReason, SwarmError, AUTOMATION_INVOCATION_ID_PREFIX,
};
use crate::store::{AutomationStore, DeliveryBinding, StoreError, SwarmStore};

use delivery::{deliver_invocation, DeliveryResult, DeliveryTargets};

/// Parsed scheduler knobs and the process facts one tick needs.
pub(crate) struct Scheduler {
    targets: Arc<dyn DeliveryTargets>,
    store: Arc<dyn SwarmStore>,
    workspace_root: PathBuf,
    config: AutomationsConfig,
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
        }
    }

    /// One scheduler tick at `now` (Unix seconds).
    ///
    /// Claiming happens before delivery so an occurrence that became due in
    /// this tick is delivered without waiting for the next one. A store failure
    /// aborts the tick and is retried; a per-row race is logged and skipped.
    pub(crate) async fn run_once(&self, now: i64) -> Result<(), SwarmError> {
        let automations = self.automations()?;
        let tick = Instant::now();
        self.enqueue_due(automations, now).await?;
        self.deliver_claimed(automations, elapsed_seconds(now, tick))
            .await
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

    /// One token per batch. A late finish or release from the same process
    /// cannot match a newer lease on the same invocation.
    async fn deliver_claimed(
        &self,
        store: &dyn AutomationStore,
        now: i64,
    ) -> Result<(), SwarmError> {
        let worker = format!("automation-{}", uuid::Uuid::now_v7());
        let started = Instant::now();
        let lease_until =
            now.saturating_add(i64::try_from(self.config.lease.as_secs()).unwrap_or(i64::MAX));
        // Unix tick time and elapsed seconds are both truncated. Reserve
        // those two seconds and include the claim SQL in the shared budget.
        let deadline = started + self.config.lease.saturating_sub(Duration::from_secs(2));
        let claimed = store
            .claim_invocations(now, self.config.batch, &worker, lease_until)
            .await
            .map_err(|error| unavailable("claim_invocations", error))?;
        // The store caps this to the configured batch (at most 64). No detached
        // tasks: a slow session cannot consume every other invocation's lease.
        futures::future::join_all(claimed.iter().map(|invocation| {
            self.deliver_one(store, invocation, &worker, now, started, deadline)
        }))
        .await;
        Ok(())
    }

    async fn deliver_one(
        &self,
        store: &dyn AutomationStore,
        invocation: &InvocationRow,
        worker: &str,
        now: i64,
        started: Instant,
        deadline: Instant,
    ) {
        let attempt = async {
            if Instant::now() >= deadline {
                return Some((None, delivery_timeout()));
            }
            let automation = match store.bind_delivery(invocation).await {
                Ok(DeliveryBinding::Ready(row)) => row,
                Ok(DeliveryBinding::LostClaim) => return None,
                Ok(DeliveryBinding::TargetChanged) => {
                    return Some((
                        None,
                        DeliveryResult::Failed {
                            error: InvocationError::new(
                                "target_changed",
                                "the automation target changed after delivery began",
                            ),
                            pause: false,
                        },
                    ));
                }
                Err(error) => {
                    tracing::warn!(
                        invocation_id = %invocation.id,
                        error = %error,
                        "cannot bind the delivery target"
                    );
                    return Some((
                        None,
                        DeliveryResult::Retry {
                            error: InvocationError::new(
                                "registry_unavailable",
                                "the automation target could not be verified",
                            ),
                        },
                    ));
                }
            };
            if Instant::now() >= deadline {
                return Some((None, delivery_timeout()));
            }
            let result = deliver_invocation(
                self.targets.as_ref(),
                &self.workspace_root,
                &automation,
                invocation,
            )
            .await;
            Some((Some(automation), result))
        };
        let (automation, result) = match timeout_at(deadline, attempt).await {
            Ok(Some(outcome)) => outcome,
            Ok(None) => return,
            Err(_) => {
                tracing::warn!(invocation_id = %invocation.id, "automation delivery exceeded its lease budget; acceptance is unknown");
                (None, delivery_timeout())
            }
        };
        self.finish(
            store,
            invocation,
            worker,
            automation.as_ref().map(|row| &row.target),
            result,
            elapsed_seconds(now, started),
        )
        .await;
    }

    /// Honours the current claim. `false` means the lease was already taken
    /// (another replica owns the delivery); a retryable failure below
    /// `max_attempts` releases the lease instead of writing a terminal state.
    ///
    /// A target failure pauses the automation in the same terminal write, so a
    /// completed once-schedule is reopened atomically. `expected_target` is the
    /// target read before delivery; the store only pauses while it still
    /// matches, so a concurrently replaced target is never stopped.
    async fn finish(
        &self,
        store: &dyn AutomationStore,
        invocation: &InvocationRow,
        worker: &str,
        expected_target: Option<&AutomationTarget>,
        result: DeliveryResult,
        now: i64,
    ) -> bool {
        let pause = match (&result, expected_target) {
            (DeliveryResult::Failed { pause: true, .. }, Some(target)) => Some(InvocationPause {
                reason: PauseReason::TargetSessionFailed,
                expected_target: target.clone(),
            }),
            _ => None,
        };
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
                        .release_invocation(&invocation.automation_id, &invocation.id, worker)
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
            worker: worker.to_owned(),
            status,
            session_id,
            error,
            skip_reason,
            pause,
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

    /// The process loop: one tick per configured interval until cancellation.
    async fn run(&self, shutdown: tokio_util::sync::CancellationToken) -> Result<(), String> {
        let mut ticker = tokio::time::interval(self.config.tick);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                _ = ticker.tick() => {}
            }
            // Stop taking work immediately. Unfinished leases expire and the
            // accepting session owns any work already handed off.
            tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                result = self.run_once(unix_now()) => {
                    if let Err(error) = result {
                        tracing::warn!(error = %error, "automation scheduler tick failed");
                    }
                }
            }
        }
    }
}

fn delivery_timeout() -> DeliveryResult {
    DeliveryResult::Retry {
        error: InvocationError::new(
            "delivery_timeout",
            "delivery was not confirmed within the lease budget",
        ),
    }
}

fn elapsed_seconds(now: i64, since: Instant) -> i64 {
    now.saturating_add(i64::try_from(since.elapsed().as_secs()).unwrap_or(i64::MAX))
}

fn unavailable(operation: &'static str, error: StoreError) -> SwarmError {
    tracing::warn!(
        operation,
        error = %error,
        "automation scheduler store operation failed"
    );
    SwarmError::registry_unavailable(operation)
}
