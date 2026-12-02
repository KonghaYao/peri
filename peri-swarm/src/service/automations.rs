//! Automation registry and invocation history
//! (`/v1/agents/automations`).
//!
//! Identity, timestamps and the official projection are minted here; the store
//! owns the compare-and-set transitions. The schedule is validated before a row
//! exists: a cron expression that parses but can never match (February 30) and
//! an unknown IANA zone are `400`, not a row that silently never fires.
//!
//! Every write that changes the target re-reads a saved agent and applies
//! [`super::agents::ensure_agent_applicable`] (`422` before persisting); delivery
//! repeats the check against the live definition (`plan §3.4`).

use std::collections::BTreeMap;

use crate::domain::official::unix_now;
use crate::domain::{
    issue_id, AutomationCreatedBy, AutomationDeleted, AutomationExpectation,
    AutomationInvocationsPage, AutomationPatch, AutomationRow, AutomationSchedule,
    AutomationStatus, AutomationTarget, AutomationWindow, AutomationsPage, ErrorCode, ErrorKind,
    InvocationRow, InvocationSource, InvocationStatus, OfficialAutomation,
    OfficialAutomationInvocation, ResourceWindow, SwarmError, AUTOMATION_ID_PREFIX,
    AUTOMATION_INVOCATION_ID_PREFIX,
};
use crate::scheduler::{initial_next_run_at, next_occurrence, resumed_next_run_at};
use crate::store::{AgentStore, AutomationStore, StoreError};

use super::automation_agent;

/// One validated `automations.create` body; identity and status are server-owned.
pub struct AutomationDraft {
    pub name: String,
    pub metadata: BTreeMap<String, String>,
    pub schedule: AutomationSchedule,
    pub target: AutomationTarget,
}

/// One validated `automations.update` body.
///
/// The official fields are kept separate instead of a prebuilt
/// [`AutomationSchedule`] because `expression`/`timezone` replace only their own
/// half of the stored periodic schedule, and the service is the one place that
/// knows the stored type.
#[derive(Clone, Debug, Default)]
pub struct AutomationUpdate {
    pub name: Option<String>,
    /// `null`/`{}` in the official body clears the map.
    pub metadata: Option<BTreeMap<String, String>>,
    pub target: Option<AutomationTarget>,
    pub expression: Option<String>,
    pub timezone: Option<String>,
    pub run_at: Option<i64>,
}

fn unavailable(operation: &'static str, error: StoreError) -> SwarmError {
    tracing::warn!(operation, error = %error, "automation operation failed");
    SwarmError::registry_unavailable(operation)
}

fn invalid_field(field: &str, message: &str) -> SwarmError {
    SwarmError::invalid_input(message).with_details(serde_json::json!({ "field": field }))
}

fn identity_conflict() -> SwarmError {
    SwarmError::new(
        ErrorKind::Conflict,
        ErrorCode::IdentityConflict,
        "automation identity conflict",
    )
}

/// `POST /v1/agents/automations`.
pub async fn create_automation(
    store: &dyn AutomationStore,
    agents: &dyn AgentStore,
    draft: AutomationDraft,
) -> Result<OfficialAutomation, SwarmError> {
    let now = unix_now();
    if let Some(run_at) = draft.schedule.run_at() {
        if run_at < now {
            return Err(invalid_field("run_at", "run_at must not be in the past"));
        }
    }
    let next_run_at = initial_next_run_at(&draft.schedule, now)?;
    if let Some(definition) = automation_agent::resolve_definition(agents, &draft.target).await? {
        automation_agent::ensure_applicable(&definition)?;
    }
    let row = AutomationRow {
        id: issue_id(AUTOMATION_ID_PREFIX),
        created_at: now,
        name: draft.name,
        status: AutomationStatus::Active,
        pause_reason: None,
        created_by: AutomationCreatedBy::Developer,
        metadata: draft.metadata,
        schedule: draft.schedule,
        next_run_at: Some(next_run_at),
        target: draft.target,
    };
    if let Err(error) = store.create_automation(row.clone()).await {
        tracing::warn!(automation_id = %row.id, error = %error, "create automation failed");
        return Err(match error {
            StoreError::NotFound(_) => match row.target.agent_id() {
                Some(agent_id) => SwarmError::unknown_saved_agent(agent_id),
                None => SwarmError::registry_unavailable("create_automation"),
            },
            StoreError::Conflict(_) => identity_conflict(),
            other => unavailable("create_automation", other),
        });
    }
    Ok(row.object())
}

/// `GET /v1/agents/automations/{automation_id}`.
pub async fn get_automation(
    store: &dyn AutomationStore,
    id: &str,
) -> Result<OfficialAutomation, SwarmError> {
    Ok(get_row(store, id).await?.object())
}

async fn get_row(store: &dyn AutomationStore, id: &str) -> Result<AutomationRow, SwarmError> {
    match store.get_automation(id).await {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err(SwarmError::unknown_automation(id)),
        Err(error) => Err(unavailable("get_automation", error)),
    }
}

fn automation_id(automation: &OfficialAutomation) -> &str {
    match automation {
        OfficialAutomation::Periodic(periodic) => &periodic.id,
        OfficialAutomation::Once(once) => &once.id,
    }
}

/// `GET /v1/agents/automations`: id-keyset page with the `session_id` filter.
pub async fn list_automations(
    store: &dyn AutomationStore,
    window: &AutomationWindow,
) -> Result<AutomationsPage, SwarmError> {
    let rows = store
        .list_automations(window)
        .await
        .map_err(|error| unavailable("list_automations", error))?;
    let data = rows.into_iter().map(|row| row.object()).collect();
    let limit = usize::try_from(window.limit).unwrap_or(usize::MAX);
    Ok(AutomationsPage::from_rows(data, limit, automation_id))
}

/// `POST /v1/agents/automations/{automation_id}` (the official update verb).
pub async fn update_automation(
    store: &dyn AutomationStore,
    agents: &dyn AgentStore,
    id: &str,
    update: AutomationUpdate,
) -> Result<OfficialAutomation, SwarmError> {
    let current = get_row(store, id).await?;
    let now = unix_now();
    let schedule_write =
        update.expression.is_some() || update.timezone.is_some() || update.run_at.is_some();
    let target_write = update.target.is_some();
    if current.status == AutomationStatus::Completed && (update.target.is_some() || schedule_write)
    {
        return Err(SwarmError::automation_state_conflict(id, "update"));
    }

    let mut patch = AutomationPatch {
        name: update.name,
        metadata: update.metadata,
        ..AutomationPatch::default()
    };
    if let Some(target) = update.target {
        if target.kind() != current.target.kind() {
            return Err(invalid_field(
                "target.type",
                "the target type cannot change",
            ));
        }
        if let Some(definition) = automation_agent::resolve_definition(agents, &target).await? {
            automation_agent::ensure_applicable(&definition)?;
        }
        patch.target = Some(target);
    }

    match &current.schedule {
        AutomationSchedule::Periodic {
            expression: stored_expression,
            timezone: stored_timezone,
        } => {
            if update.run_at.is_some() {
                return Err(invalid_field(
                    "run_at",
                    "run_at is only valid for a once automation",
                ));
            }
            if update.expression.is_some() || update.timezone.is_some() {
                let schedule = AutomationSchedule::Periodic {
                    expression: update
                        .expression
                        .unwrap_or_else(|| stored_expression.clone()),
                    timezone: update.timezone.unwrap_or_else(|| stored_timezone.clone()),
                };
                if current.status == AutomationStatus::Active {
                    patch.next_run_at = Some(next_occurrence(
                        schedule.expression().expect("periodic expression"),
                        schedule.timezone().expect("periodic timezone"),
                        now,
                    )?);
                }
                patch.schedule = Some(schedule);
            }
        }
        AutomationSchedule::Once { .. } => {
            if update.expression.is_some() || update.timezone.is_some() {
                return Err(invalid_field(
                    "expression",
                    "expression and timezone are only valid for a periodic automation",
                ));
            }
            if let Some(run_at) = update.run_at {
                if run_at < now {
                    return Err(invalid_field("run_at", "run_at must not be in the past"));
                }
                // Changing the occurrence would rewrite history once an
                // invocation was scheduled (`plan §1.4`).
                if !once_schedule_is_editable(&current) {
                    return Err(SwarmError::automation_state_conflict(id, "update"));
                }
                if current.status == AutomationStatus::Active {
                    patch.next_run_at = Some(run_at);
                }
                patch.schedule = Some(AutomationSchedule::Once { run_at });
            }
        }
    }

    // A schedule or target write was computed from `current`; the store only
    // applies it while the row still matches, so a concurrent tick/resume is
    // never overwritten with stale values. Name/metadata-only writes carry no
    // precondition and cannot conflict with a tick advancing `next_run_at`.
    if schedule_write || target_write {
        patch.expected = Some(AutomationExpectation {
            schedule: current.schedule.clone(),
            next_run_at: current.next_run_at,
            target: current.target.clone(),
        });
    }

    match store.update_automation(id, patch).await {
        Ok(row) => Ok(row.object()),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_automation(id)),
        Err(StoreError::Conflict(_)) => Err(SwarmError::automation_state_conflict(id, "update")),
        Err(error) => Err(unavailable("update_automation", error)),
    }
}

/// A once schedule may change only while no occurrence was scheduled: an active
/// row has not fired yet, and a paused row with no pause reason was paused by
/// the caller before delivery. A target failure means an invocation exists.
fn once_schedule_is_editable(row: &AutomationRow) -> bool {
    row.status == AutomationStatus::Active
        || (row.status == AutomationStatus::Paused && row.pause_reason.is_none())
}

/// `DELETE /v1/agents/automations/{automation_id}`.
pub async fn delete_automation(
    store: &dyn AutomationStore,
    id: &str,
) -> Result<AutomationDeleted, SwarmError> {
    match store.delete_automation(id).await {
        Ok(()) => Ok(AutomationDeleted::new(id)),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_automation(id)),
        Err(error) => Err(unavailable("delete_automation", error)),
    }
}

/// `POST /v1/agents/automations/{automation_id}/pause`.
pub async fn pause_automation(
    store: &dyn AutomationStore,
    id: &str,
) -> Result<OfficialAutomation, SwarmError> {
    match store.pause_automation(id, None).await {
        Ok(row) => Ok(row.object()),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_automation(id)),
        Err(StoreError::Conflict(_)) => Err(SwarmError::automation_state_conflict(id, "pause")),
        Err(error) => Err(unavailable("pause_automation", error)),
    }
}

/// `POST /v1/agents/automations/{automation_id}/resume`.
pub async fn resume_automation(
    store: &dyn AutomationStore,
    id: &str,
) -> Result<OfficialAutomation, SwarmError> {
    let current = get_row(store, id).await?;
    if current.status == AutomationStatus::Completed {
        return Err(SwarmError::automation_state_conflict(id, "resume"));
    }
    let now = unix_now();
    let next_run_at = match &current.schedule {
        AutomationSchedule::Periodic {
            expression,
            timezone,
        } => next_occurrence(expression, timezone, now)?,
        AutomationSchedule::Once { run_at } => resumed_next_run_at(*run_at, now),
    };
    match store.resume_automation(id, next_run_at).await {
        Ok(row) => Ok(row.object()),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_automation(id)),
        Err(StoreError::Conflict(_)) => Err(SwarmError::automation_state_conflict(id, "resume")),
        Err(error) => Err(unavailable("resume_automation", error)),
    }
}

/// `POST /v1/agents/automations/{automation_id}/invocations`: enqueue a manual
/// delivery without touching the schedule; `200` is the queue action.
pub async fn create_manual_invocation(
    store: &dyn AutomationStore,
    id: &str,
) -> Result<OfficialAutomationInvocation, SwarmError> {
    get_row(store, id).await?;
    let now = unix_now();
    let row = InvocationRow {
        automation_id: id.to_owned(),
        id: issue_id(AUTOMATION_INVOCATION_ID_PREFIX),
        created_at: now,
        scheduled_at: None,
        status: InvocationStatus::Queued,
        source: InvocationSource::Manual,
        session_id: None,
        error: None,
        skip_reason: None,
        claimed_by: None,
        lease_expires_at: None,
        attempts: 0,
        finished_at: None,
    };
    match store.create_invocation(row.clone()).await {
        Ok(()) => Ok(row.object()),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_automation(id)),
        Err(StoreError::Conflict(_)) => Err(identity_conflict()),
        Err(error) => Err(unavailable("create_invocation", error)),
    }
}

/// `GET /v1/agents/automations/{automation_id}/invocations`.
pub async fn list_invocations(
    store: &dyn AutomationStore,
    id: &str,
    window: &ResourceWindow,
) -> Result<AutomationInvocationsPage, SwarmError> {
    get_row(store, id).await?;
    let rows = store
        .list_invocations(id, window)
        .await
        .map_err(|error| unavailable("list_invocations", error))?;
    let data = rows.into_iter().map(|row| row.object()).collect();
    let limit = usize::try_from(window.limit).unwrap_or(usize::MAX);
    Ok(AutomationInvocationsPage::from_rows(data, limit, |row| {
        &row.id
    }))
}

/// `GET /v1/agents/automations/{automation_id}/invocations/{invocation_id}`.
///
/// The id is scoped to its automation: an invocation of another automation is
/// indistinguishable from an unknown one (`404`).
pub async fn get_invocation(
    store: &dyn AutomationStore,
    automation_id: &str,
    invocation_id: &str,
) -> Result<OfficialAutomationInvocation, SwarmError> {
    match store.get_invocation(automation_id, invocation_id).await {
        Ok(Some(row)) => Ok(row.object()),
        Ok(None) => Err(SwarmError::unknown_automation_invocation(
            automation_id,
            invocation_id,
        )),
        Err(error) => Err(unavailable("get_invocation", error)),
    }
}
