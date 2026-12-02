use async_trait::async_trait;

use crate::domain::{
    AutomationPatch, AutomationRow, AutomationWindow, ClaimAutomation, InvocationDone,
    InvocationRow, ResourceWindow,
};

use super::StoreError;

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
    /// `paused -> active` with the supplied next occurrence. An already active
    /// row is returned unchanged; `completed` is a conflict.
    async fn resume_automation(
        &self,
        id: &str,
        next_run_at: i64,
    ) -> Result<AutomationRow, StoreError>;

    /// One transaction: CAS the schedule from `expected_next_run_at` and insert
    /// its invocation. `Ok(false)` means another replica won; an occurrence
    /// that already exists is a conflict (fail closed).
    async fn claim_automation(&self, claim: ClaimAutomation) -> Result<bool, StoreError>;

    async fn create_invocation(&self, row: InvocationRow) -> Result<(), StoreError>;
    /// Lease up to `batch` queued invocations whose lease is absent or expired.
    /// Each returned row has `claimed_by = worker`, the new lease and
    /// `attempts + 1`.
    async fn claim_invocations(
        &self,
        now: i64,
        batch: u32,
        worker: &str,
        lease_until: i64,
    ) -> Result<Vec<InvocationRow>, StoreError>;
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
