use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::domain::{
    AutomationPatch, AutomationRow, AutomationStatus, AutomationTarget, AutomationWindow,
    ClaimAutomation, InvocationDone, InvocationRow, InvocationSource, InvocationStatus,
    ResourceWindow,
};

use super::StoreError;

/// Admission result before crossing the service boundary. A changed target
/// must never receive an invocation already attempted against another session.
#[derive(Debug, PartialEq)]
pub enum DeliveryBinding {
    Ready(Box<AutomationRow>),
    LostClaim,
    TargetChanged,
}

/// Persistence and multi-replica coordination of Automations.
///
/// Every schedule/invocation transition is a compare-and-set: a claimed
/// occurrence and a finished delivery affect exactly one row, and a lost race
/// is reported as `false` instead of being replayed. Implementations must
/// enqueue the invocation in the same transaction that advances the schedule.
#[async_trait]
pub trait AutomationStore: Send + Sync {
    async fn create_automation(&self, row: AutomationRow) -> Result<(), StoreError>;
    async fn get_automation(&self, id: &str) -> Result<Option<AutomationRow>, StoreError>;
    /// Id keyset page with the optional official `session_id` filter; returns
    /// at most `window.fetch_limit()` rows.
    async fn list_automations(
        &self,
        window: &AutomationWindow,
    ) -> Result<Vec<AutomationRow>, StoreError>;
    /// Active schedules whose stored occurrence is due at `now`, ordered by
    /// `(next_run_at, id)`; at most `limit` rows.
    ///
    /// This is a candidate probe only: each row still has to win
    /// [`AutomationStore::claim_automation`], which is what makes exactly one
    /// replica enqueue the occurrence.
    async fn list_due_automations(
        &self,
        now: i64,
        limit: u32,
    ) -> Result<Vec<AutomationRow>, StoreError>;
    async fn update_automation(
        &self,
        id: &str,
        patch: AutomationPatch,
    ) -> Result<AutomationRow, StoreError>;
    /// Delete the automation and cascade its invocation history.
    async fn delete_automation(&self, id: &str) -> Result<(), StoreError>;

    /// `active -> paused`, clearing `next_run_at`. An already paused row is
    /// returned unchanged; `completed` is a conflict.
    async fn pause_automation(
        &self,
        id: &str,
        reason: Option<&str>,
    ) -> Result<AutomationRow, StoreError>;
    /// Resume by ID. Callers computing the next occurrence from a snapshot
    /// should instead pass that snapshot directly to `resume_if_unchanged`.
    async fn resume_automation(
        &self,
        id: &str,
        next_run_at: i64,
    ) -> Result<AutomationRow, StoreError> {
        let current = self
            .get_automation(id)
            .await?
            .ok_or_else(|| StoreError::NotFound(format!("automation {id}")))?;
        self.resume_if_unchanged(&current, next_run_at).await
    }
    /// `paused -> active` with the supplied next occurrence. Recheck the
    /// schedule used to compute it. An already active row is returned
    /// unchanged, a completed or concurrently rescheduled row conflicts.
    async fn resume_if_unchanged(
        &self,
        _expected: &AutomationRow,
        _next_run_at: i64,
    ) -> Result<AutomationRow, StoreError> {
        Err(StoreError::Unsupported(
            "conditional automation resume".to_owned(),
        ))
    }

    /// One transaction: CAS the schedule from `expected_next_run_at` and insert
    /// its invocation. `Ok(false)` means another replica won; an occurrence
    /// that already exists is a conflict (fail closed).
    async fn claim_automation(&self, claim: ClaimAutomation) -> Result<bool, StoreError>;

    async fn create_invocation(&self, row: InvocationRow) -> Result<(), StoreError>;
    /// Lease up to `batch` queued invocations whose lease is absent or expired.
    /// Each returned row has `claimed_by = worker`, the new lease and
    /// `attempts + 1`. The worker token must be unique for each batch,
    /// including batches acquired by the same process after a timeout.
    async fn claim_invocations(
        &self,
        now: i64,
        batch: u32,
        worker: &str,
        lease_until: i64,
    ) -> Result<Vec<InvocationRow>, StoreError>;
    /// Verify the claim and bind its first delivery target atomically. Later
    /// claims may only deliver to the original target. Unbound legacy rows
    /// acquire a binding on their first post-upgrade delivery.
    async fn bind_delivery(&self, _claim: &InvocationRow) -> Result<DeliveryBinding, StoreError> {
        Err(StoreError::Unsupported(
            "automation delivery binding".to_owned(),
        ))
    }
    /// Terminal write of the current claim. `Ok(false)` means the lease was
    /// already lost, so the caller must not deliver again.
    async fn finish_invocation(&self, done: InvocationDone) -> Result<bool, StoreError>;
    /// Clear the claim of one still-queued invocation so another tick can
    /// retry it.
    async fn release_invocation(
        &self,
        automation_id: &str,
        id: &str,
        worker: &str,
    ) -> Result<(), StoreError>;

    async fn get_invocation(
        &self,
        automation_id: &str,
        id: &str,
    ) -> Result<Option<InvocationRow>, StoreError>;
    /// Id keyset page within one automation; returns at most
    /// `window.limit + 1` rows.
    async fn list_invocations(
        &self,
        automation_id: &str,
        window: &ResourceWindow,
    ) -> Result<Vec<InvocationRow>, StoreError>;
}

/// A row the PostgreSQL CHECK constraints would reject is reported as
/// unavailable in memory too, so both stores fail the same write.
pub(super) fn constraint_violation(detail: &str) -> StoreError {
    StoreError::Unavailable(format!("swarm automation constraint: {detail}"))
}

pub(super) fn validate_automation(row: &AutomationRow) -> Result<(), StoreError> {
    if row.created_at < 0
        || row.schedule.run_at().is_some_and(|value| value < 0)
        || row.next_run_at.is_some_and(|value| value < 0)
        || !(1..=256).contains(&row.name.len())
    {
        return Err(constraint_violation("invalid automation timestamp or name"));
    }
    let type_name = row.kind().as_str();
    match (row.status, row.next_run_at.is_some()) {
        (AutomationStatus::Active, true) => {}
        (AutomationStatus::Active, false) => {
            return Err(constraint_violation("an active schedule needs next_run_at"))
        }
        (AutomationStatus::Paused | AutomationStatus::Completed, false) => {}
        (AutomationStatus::Paused | AutomationStatus::Completed, true) => {
            return Err(constraint_violation(
                "a paused or completed schedule must not keep next_run_at",
            ))
        }
    }
    if row.status == AutomationStatus::Completed && type_name != "once" {
        return Err(constraint_violation(
            "only a one-time schedule can complete",
        ));
    }
    if row.pause_reason.is_some() && row.status != AutomationStatus::Paused {
        return Err(constraint_violation("pause_reason requires paused"));
    }
    match &row.target {
        AutomationTarget::NewSession { session_id, .. } => {
            if session_id.is_some() {
                return Err(constraint_violation(
                    "a new_session target has no session_id",
                ));
            }
        }
        AutomationTarget::ExistingSession { agent_id, .. } => {
            if agent_id.is_some() {
                return Err(constraint_violation(
                    "an existing_session target has no agent_id",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_invocation(row: &InvocationRow) -> Result<(), StoreError> {
    if row.created_at < 0
        || row.scheduled_at.is_some_and(|value| value < 0)
        || i32::try_from(row.attempts).is_err()
    {
        return Err(constraint_violation(
            "invalid invocation timestamp or attempts",
        ));
    }
    if row.claimed_by.is_some() != row.lease_expires_at.is_some() {
        return Err(constraint_violation(
            "claimed_by and lease_expires_at are set together",
        ));
    }
    if row.status != InvocationStatus::Queued
        && (row.claimed_by.is_some() || row.lease_expires_at.is_some())
    {
        return Err(constraint_violation(
            "a terminal invocation must not keep a claim",
        ));
    }
    if row.skip_reason.is_some() && row.status != InvocationStatus::Skipped {
        return Err(constraint_violation("skip_reason requires skipped"));
    }
    if row.error.is_some() && row.status != InvocationStatus::Failed {
        return Err(constraint_violation("error requires failed"));
    }
    Ok(())
}

pub(super) fn validate_claim(claim: &ClaimAutomation) -> Result<(), StoreError> {
    let row = &claim.invocation;
    validate_invocation(row)?;
    if row.automation_id != claim.id || row.scheduled_at != Some(claim.expected_next_run_at) {
        return Err(constraint_violation(
            "the claimed invocation must match the automation occurrence",
        ));
    }
    if row.status != InvocationStatus::Queued || row.claimed_by.is_some() || row.attempts != 0 {
        return Err(constraint_violation(
            "a new scheduled invocation must be unclaimed and queued",
        ));
    }
    if claim
        .next_run_at
        .is_some_and(|next| next <= claim.expected_next_run_at)
    {
        return Err(constraint_violation("the next occurrence must advance"));
    }
    Ok(())
}

/// A schedule edit may keep the same next occurrence while changing the cron
/// expression. The old tick must then recompute its successor from a new read.
pub(super) fn matches_occurrence(row: &AutomationRow, claim: &ClaimAutomation) -> bool {
    row.status == AutomationStatus::Active
        && row.next_run_at == Some(claim.expected_next_run_at)
        && match &claim.invocation.source {
            InvocationSource::Automation { automation } => **automation == row.object(),
            InvocationSource::Manual => true,
        }
}

pub(super) fn should_resume(
    row: &AutomationRow,
    expected: &AutomationRow,
) -> Result<bool, StoreError> {
    match row.status {
        AutomationStatus::Active => Ok(false),
        AutomationStatus::Paused if row.schedule == expected.schedule => Ok(true),
        AutomationStatus::Paused | AutomationStatus::Completed => Err(StoreError::Conflict(
            format!("automation {} was completed or rescheduled", row.id),
        )),
    }
}

pub(super) fn apply_patch(
    row: &mut AutomationRow,
    patch: &AutomationPatch,
    has_scheduled_history: bool,
) -> Result<(), StoreError> {
    if let Some(schedule) = &patch.schedule {
        if schedule.kind() != row.kind() {
            return Err(constraint_violation("a schedule cannot change type"));
        }
        if has_scheduled_history && row.schedule.run_at().is_some() {
            return Err(StoreError::Conflict(format!(
                "automation {} already scheduled a one-time invocation",
                row.id
            )));
        }
    }
    if let Some(expected) = &patch.expected {
        if row.schedule != expected.schedule
            || row.next_run_at != expected.next_run_at
            || row.target != expected.target
        {
            return Err(StoreError::Conflict(format!(
                "automation {} changed since it was read",
                row.id
            )));
        }
    }
    patch.apply_to(row);
    validate_automation(row)
}

pub(super) fn validate_finish(done: &InvocationDone) -> Result<(), StoreError> {
    if done.status == InvocationStatus::Queued {
        return Err(constraint_violation("a finished invocation is terminal"));
    }
    if done.error.is_some() && done.status != InvocationStatus::Failed {
        return Err(constraint_violation("error requires failed"));
    }
    if done.skip_reason.is_some() && done.status != InvocationStatus::Skipped {
        return Err(constraint_violation("skip_reason requires skipped"));
    }
    if done.pause.is_some() && done.status != InvocationStatus::Failed {
        return Err(constraint_violation(
            "a target failure is required to pause",
        ));
    }
    Ok(())
}

/// The saved agent is referenced by ID: its live configuration is resolved
/// and frozen only by the session owner. Sorting also covers arbitrary nested
/// metadata, whose key order may change on a JSONB round trip.
pub(super) fn target_digest(target: &AutomationTarget) -> Result<String, StoreError> {
    let encode_error =
        |error| StoreError::Unavailable(format!("cannot encode delivery target: {error}"));
    let mut value = serde_json::to_value(target).map_err(encode_error)?;
    value.sort_all_objects();
    let bytes = serde_json::to_vec(&value).map_err(encode_error)?;
    let digest = Sha256::digest(bytes);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}
