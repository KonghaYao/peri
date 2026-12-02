//! In-memory v3 state (Agents, environment templates, Automations).
//!
//! A child module of `memory.rs`: it shares the parent's `Mutex<MemoryState>`
//! and executes the same uniqueness, status and compare-and-set checks as the
//! PostgreSQL store, without reading a system clock. Callers supply every
//! timestamp; the store never mints an id.

use std::collections::BTreeMap;

use async_trait::async_trait;

use super::MemorySwarmStore;
use crate::domain::{
    AgentPatch, AgentRow, AutomationPatch, AutomationRow, AutomationSchedule, AutomationStatus,
    AutomationWindow, ClaimAutomation, InvocationDone, InvocationRow, InvocationStatus, ItemOrder,
    ResourceWindow, TemplatePatch, TemplateRow,
};
use crate::objects::TemplateObjectStore;
use crate::store::{AgentStore, AutomationStore, StoreError, TemplateReplacement, TemplateStore};

/// Rows owned by the v3 port.
#[derive(Debug, Default)]
pub(super) struct MemoryV3 {
    pub(super) agents: BTreeMap<String, AgentRow>,
    pub(super) templates: BTreeMap<String, TemplateRow>,
    pub(super) automations: BTreeMap<String, AutomationRow>,
    pub(super) invocations: BTreeMap<String, BTreeMap<String, InvocationRow>>,
}

impl MemoryV3 {
    /// Remove every invocation of a deleted automation (the PostgreSQL FK is
    /// `ON DELETE CASCADE`).
    pub(super) fn cascade_automation(&mut self, id: &str) {
        self.invocations.remove(id);
    }
}

/// A row the PostgreSQL CHECK constraints would reject is reported as
/// unavailable in memory too, so both stores fail the same write.
fn constraint_violation(detail: &str) -> StoreError {
    StoreError::Unavailable(format!("swarm automation constraint: {detail}"))
}

fn validate_automation(row: &AutomationRow) -> Result<(), StoreError> {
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
        crate::domain::AutomationTarget::NewSession { session_id, .. } => {
            if session_id.is_some() {
                return Err(constraint_violation(
                    "a new_session target has no session_id",
                ));
            }
        }
        crate::domain::AutomationTarget::ExistingSession { agent_id, .. } => {
            if agent_id.is_some() {
                return Err(constraint_violation(
                    "an existing_session target has no agent_id",
                ));
            }
        }
    }
    Ok(())
}

fn validate_invocation(row: &InvocationRow) -> Result<(), StoreError> {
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

fn occurrence_taken(
    state: &MemoryV3,
    automation_id: &str,
    scheduled_at: i64,
    except_id: Option<&str>,
) -> bool {
    state.invocations.get(automation_id).is_some_and(|rows| {
        rows.values().any(|row| {
            row.scheduled_at == Some(scheduled_at)
                && except_id.is_none_or(|except| except != row.id)
        })
    })
}

fn page_rows<T: Clone>(
    mut rows: Vec<T>,
    order: ItemOrder,
    after: Option<&str>,
    limit: u32,
    id: impl Fn(&T) -> &str,
) -> Vec<T> {
    rows.sort_by(|left, right| id(left).cmp(id(right)));
    if let Some(after) = after {
        rows.retain(|row| match order {
            ItemOrder::Asc => id(row) > after,
            ItemOrder::Desc => id(row) < after,
        });
    }
    if order == ItemOrder::Desc {
        rows.reverse();
    }
    let take = usize::try_from(limit.saturating_add(1)).unwrap_or(usize::MAX);
    rows.truncate(take);
    rows
}

#[async_trait]
impl AgentStore for MemorySwarmStore {
    async fn create_agent(&self, row: AgentRow) -> Result<(), StoreError> {
        let mut state = self.lock();
        let agents = &mut state.v3.agents;
        if agents.contains_key(&row.id) {
            return Err(StoreError::Conflict(format!(
                "agent {} already exists",
                row.id
            )));
        }
        agents.insert(row.id.clone(), row);
        Ok(())
    }

    async fn get_agent(&self, id: &str) -> Result<Option<AgentRow>, StoreError> {
        #[cfg(test)]
        if self
            .agent_read_failure
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Unavailable(
                "agents registry unavailable".to_owned(),
            ));
        }
        Ok(self.lock().v3.agents.get(id).cloned())
    }

    async fn list_agents(&self, window: &ResourceWindow) -> Result<Vec<AgentRow>, StoreError> {
        let state = self.lock();
        Ok(page_rows(
            state.v3.agents.values().cloned().collect(),
            window.order,
            window.after.as_deref(),
            window.limit,
            |row| &row.id,
        ))
    }

    async fn update_agent(&self, id: &str, patch: AgentPatch) -> Result<AgentRow, StoreError> {
        let mut state = self.lock();
        let row = state
            .v3
            .agents
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(format!("agent {id}")))?;
        patch.apply_to(&mut row.definition);
        row.updated_at = patch.updated_at;
        Ok(row.clone())
    }

    async fn delete_agent(&self, id: &str) -> Result<(), StoreError> {
        let mut state = self.lock();
        // `BTreeMap` iteration is id order, so the first hit is stable.
        let referencing: Vec<&str> = state
            .v3
            .automations
            .values()
            .filter(|row| row.target.agent_id() == Some(id))
            .map(|row| row.id.as_str())
            .collect();
        if let Some(first_id) = referencing.first() {
            return Err(StoreError::InUse {
                resource: "automation",
                first_id: Some((*first_id).to_owned()),
                count: u64::try_from(referencing.len()).unwrap_or(u64::MAX),
            });
        }
        state
            .v3
            .agents
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| StoreError::NotFound(format!("agent {id}")))
    }
}

#[async_trait]
impl TemplateStore for MemorySwarmStore {
    async fn create_template(&self, row: TemplateRow) -> Result<(), StoreError> {
        row.validate()
            .map_err(|reason| StoreError::Unavailable(format!("invalid template: {reason}")))?;
        let _write = self.template_writes.lock().await;
        let mut state = self.lock();
        let templates = &mut state.v3.templates;
        if templates.contains_key(&row.id) {
            return Err(StoreError::Conflict(format!(
                "environment template {} already exists",
                row.id
            )));
        }
        templates.insert(row.id.clone(), row);
        Ok(())
    }

    async fn get_template(&self, id: &str) -> Result<Option<TemplateRow>, StoreError> {
        Ok(self.lock().v3.templates.get(id).cloned())
    }

    async fn list_templates(
        &self,
        window: &ResourceWindow,
    ) -> Result<Vec<TemplateRow>, StoreError> {
        let state = self.lock();
        Ok(page_rows(
            state.v3.templates.values().cloned().collect(),
            window.order,
            window.after.as_deref(),
            window.limit,
            |row| &row.id,
        ))
    }

    async fn update_template_with_files(
        &self,
        id: &str,
        patch: TemplatePatch,
        replacement: Option<TemplateReplacement<'_>>,
    ) -> Result<(TemplateRow, Option<String>), StoreError> {
        let _write = self.template_writes.lock().await;
        let mut row = self
            .get_template(id)
            .await?
            .ok_or_else(|| StoreError::NotFound("environment template".into()))?;
        patch.apply_to(&mut row);
        let retired = if let Some(replacement) = replacement {
            replacement.apply_to(&mut row).await?
        } else {
            row.validate()
                .map_err(|reason| StoreError::Unavailable(reason.into()))?;
            None
        };
        self.lock().v3.templates.insert(id.to_owned(), row.clone());
        Ok((row, retired))
    }

    async fn delete_retired_template_object(
        &self,
        id: &str,
        key: &str,
        objects: &dyn TemplateObjectStore,
    ) -> Result<(), StoreError> {
        let _write = self.template_writes.lock().await;
        if self
            .get_template(id)
            .await?
            .is_none_or(|row| row.artifact.blob_key != key)
        {
            objects.delete(key).await?;
        }
        Ok(())
    }

    async fn delete_template(&self, id: &str) -> Result<String, StoreError> {
        // D1 的 automation target 类型没有模板引用；D3 才加入引用写入及内存裁决。
        let _write = self.template_writes.lock().await;
        self.lock()
            .v3
            .templates
            .remove(id)
            .map(|row| row.artifact.blob_key)
            .ok_or_else(|| StoreError::NotFound("environment template".into()))
    }
}

/// Apply a pause to one row. Shared by the manual pause route and the
/// delivery-failure terminal write so both keep the same status rules:
/// `active` pauses, `paused` is unchanged, a completed one-time row reopens
/// only for `target_session_failed`, and a completed periodic row is rejected
/// (the manual route reports it; the terminal write leaves it alone).
fn apply_pause(row: &mut AutomationRow, reason: Option<&str>) -> Result<bool, StoreError> {
    let reopen_completed_once = reason == Some("target_session_failed")
        && matches!(&row.schedule, AutomationSchedule::Once { .. });
    if row.status == AutomationStatus::Completed && !reopen_completed_once {
        return Err(StoreError::Conflict(format!(
            "automation {} is completed",
            row.id
        )));
    }
    if row.status == AutomationStatus::Paused {
        return Ok(false);
    }
    row.status = AutomationStatus::Paused;
    row.next_run_at = None;
    row.pause_reason = reason.map(|_| crate::domain::PauseReason::TargetSessionFailed);
    Ok(true)
}

#[async_trait]
impl AutomationStore for MemorySwarmStore {
    async fn create_automation(&self, row: AutomationRow) -> Result<(), StoreError> {
        validate_automation(&row)?;
        let mut state = self.lock();
        if let Some(agent_id) = row.target.agent_id() {
            if !state.v3.agents.contains_key(agent_id) {
                return Err(StoreError::NotFound(format!("agent {agent_id}")));
            }
        }
        let automations = &mut state.v3.automations;
        if automations.contains_key(&row.id) {
            return Err(StoreError::Conflict(format!(
                "automation {} already exists",
                row.id
            )));
        }
        automations.insert(row.id.clone(), row);
        Ok(())
    }

    async fn get_automation(&self, id: &str) -> Result<Option<AutomationRow>, StoreError> {
        Ok(self.lock().v3.automations.get(id).cloned())
    }

    async fn list_automations(
        &self,
        window: &AutomationWindow,
    ) -> Result<Vec<AutomationRow>, StoreError> {
        let state = self.lock();
        let rows = state
            .v3
            .automations
            .values()
            .filter(|row| {
                window
                    .session_id
                    .as_deref()
                    .is_none_or(|session| row.target.session_id() == Some(session))
            })
            .cloned()
            .collect();
        Ok(page_rows(
            rows,
            window.order,
            window.after.as_deref(),
            window.limit,
            |row| &row.id,
        ))
    }

    async fn list_due_automations(
        &self,
        now: i64,
        limit: u32,
    ) -> Result<Vec<AutomationRow>, StoreError> {
        let state = self.lock();
        let mut due: Vec<AutomationRow> = state
            .v3
            .automations
            .values()
            .filter(|row| {
                row.status == AutomationStatus::Active
                    && row.next_run_at.is_some_and(|next| next <= now)
            })
            .cloned()
            .collect();
        due.sort_by(|left, right| {
            left.next_run_at
                .cmp(&right.next_run_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        due.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(due)
    }

    async fn update_automation(
        &self,
        id: &str,
        patch: AutomationPatch,
    ) -> Result<AutomationRow, StoreError> {
        let mut state = self.lock();
        if let Some(agent_id) = patch
            .target
            .as_ref()
            .and_then(crate::domain::AutomationTarget::agent_id)
        {
            if !state.v3.agents.contains_key(agent_id) {
                return Err(StoreError::NotFound(format!("agent {agent_id}")));
            }
        }
        let row = state
            .v3
            .automations
            .get(id)
            .ok_or_else(|| StoreError::NotFound(format!("automation {id}")))?
            .clone();
        if let Some(expected) = &patch.expected {
            if row.schedule != expected.schedule
                || row.next_run_at != expected.next_run_at
                || row.target != expected.target
            {
                return Err(StoreError::Conflict(format!(
                    "automation {id} changed since it was read"
                )));
            }
        }
        let mut next = row;
        patch.apply_to(&mut next);
        validate_automation(&next)?;
        state.v3.automations.insert(id.to_owned(), next.clone());
        Ok(next)
    }

    async fn delete_automation(&self, id: &str) -> Result<(), StoreError> {
        let mut state = self.lock();
        state
            .v3
            .automations
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| StoreError::NotFound(format!("automation {id}")))?;
        state.v3.cascade_automation(id);
        Ok(())
    }

    async fn pause_automation(
        &self,
        id: &str,
        reason: Option<&str>,
    ) -> Result<AutomationRow, StoreError> {
        if reason.is_some_and(|reason| reason != "target_session_failed") {
            return Err(constraint_violation("unknown pause_reason"));
        }
        let mut state = self.lock();
        let row = state
            .v3
            .automations
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(format!("automation {id}")))?;
        apply_pause(row, reason)?;
        Ok(row.clone())
    }

    async fn resume_automation(
        &self,
        id: &str,
        next_run_at: i64,
    ) -> Result<AutomationRow, StoreError> {
        if next_run_at < 0 {
            return Err(constraint_violation("next_run_at must be non-negative"));
        }
        let mut state = self.lock();
        let row = state
            .v3
            .automations
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(format!("automation {id}")))?;
        if row.status == AutomationStatus::Completed {
            return Err(StoreError::Conflict(format!(
                "automation {id} is completed"
            )));
        }
        if row.status == AutomationStatus::Active {
            return Ok(row.clone());
        }
        row.status = AutomationStatus::Active;
        row.next_run_at = Some(next_run_at);
        row.pause_reason = None;
        Ok(row.clone())
    }

    async fn claim_automation(&self, claim: ClaimAutomation) -> Result<bool, StoreError> {
        if claim.invocation.automation_id != claim.id
            || claim.invocation.scheduled_at != Some(claim.expected_next_run_at)
        {
            return Err(constraint_violation(
                "the claimed invocation must match the automation occurrence",
            ));
        }
        validate_invocation(&claim.invocation)?;
        if claim.invocation.status != InvocationStatus::Queued {
            return Err(constraint_violation("a claimed invocation must be queued"));
        }
        let mut state = self.lock();
        if occurrence_taken(
            &state.v3,
            &claim.id,
            claim.expected_next_run_at,
            Some(&claim.invocation.id),
        ) {
            return Err(StoreError::Conflict(format!(
                "occurrence {} of @{} already has an invocation",
                claim.expected_next_run_at, claim.id
            )));
        }
        let Some(row) = state.v3.automations.get_mut(&claim.id) else {
            return Ok(false);
        };
        if row.status != AutomationStatus::Active
            || row.next_run_at != Some(claim.expected_next_run_at)
        {
            return Ok(false);
        }
        let mut next = row.clone();
        next.status = claim.next_status;
        next.next_run_at = claim.next_run_at;
        next.pause_reason = None;
        validate_automation(&next)?;
        *row = next;
        state
            .v3
            .invocations
            .entry(claim.id)
            .or_default()
            .insert(claim.invocation.id.clone(), claim.invocation);
        Ok(true)
    }

    async fn create_invocation(&self, row: InvocationRow) -> Result<(), StoreError> {
        validate_invocation(&row)?;
        let mut state = self.lock();
        if !state.v3.automations.contains_key(&row.automation_id) {
            return Err(StoreError::NotFound(format!(
                "automation {}",
                row.automation_id
            )));
        }
        if let Some(scheduled_at) = row.scheduled_at {
            if occurrence_taken(&state.v3, &row.automation_id, scheduled_at, Some(&row.id)) {
                return Err(StoreError::Conflict(format!(
                    "occurrence {scheduled_at} of @{} already has an invocation",
                    row.automation_id
                )));
            }
        }
        let rows = state
            .v3
            .invocations
            .entry(row.automation_id.clone())
            .or_default();
        if rows.contains_key(&row.id) {
            return Err(StoreError::Conflict(format!(
                "invocation {} already exists",
                row.id
            )));
        }
        rows.insert(row.id.clone(), row);
        Ok(())
    }

    async fn claim_invocations(
        &self,
        now: i64,
        batch: u32,
        worker: &str,
        lease_until: i64,
    ) -> Result<Vec<InvocationRow>, StoreError> {
        let mut state = self.lock();
        let mut candidates: Vec<(i64, String, String)> = Vec::new();
        for (automation_id, rows) in &state.v3.invocations {
            for row in rows.values() {
                if row.status == InvocationStatus::Queued
                    && row.lease_expires_at.is_none_or(|lease| lease <= now)
                {
                    candidates.push((row.created_at, row.id.clone(), automation_id.clone()));
                }
            }
        }
        candidates.sort_unstable();
        let take = usize::try_from(batch).unwrap_or(usize::MAX);
        candidates.truncate(take);
        let mut claimed = Vec::with_capacity(candidates.len());
        for (_, id, automation_id) in candidates {
            let Some(row) = state
                .v3
                .invocations
                .get_mut(&automation_id)
                .and_then(|rows| rows.get_mut(&id))
            else {
                continue;
            };
            row.claimed_by = Some(worker.to_owned());
            row.lease_expires_at = Some(lease_until);
            row.attempts = row.attempts.saturating_add(1);
            claimed.push(row.clone());
        }
        Ok(claimed)
    }

    async fn finish_invocation(&self, done: InvocationDone) -> Result<bool, StoreError> {
        if done.status == InvocationStatus::Queued {
            return Err(constraint_violation("a finished invocation is terminal"));
        }
        if done.error.is_some() && done.status != InvocationStatus::Failed {
            return Err(constraint_violation("error requires failed"));
        }
        if done.skip_reason.is_some() && done.status != InvocationStatus::Skipped {
            return Err(constraint_violation("skip_reason requires skipped"));
        }
        let mut state = self.lock();
        let Some(existing) = state
            .v3
            .invocations
            .get(&done.automation_id)
            .and_then(|rows| rows.get(&done.id))
            .cloned()
        else {
            return Ok(false);
        };
        if existing.status != InvocationStatus::Queued
            || existing.claimed_by.as_deref() != Some(&done.worker)
        {
            return Ok(false);
        }
        let mut row = existing;
        row.status = done.status;
        row.session_id = done.session_id;
        row.error = done.error;
        row.skip_reason = done.skip_reason;
        row.finished_at = Some(done.finished_at);
        row.claimed_by = None;
        row.lease_expires_at = None;
        validate_invocation(&row)?;
        // Applied under the same lock as the terminal state: the pause cannot
        // be lost between the two writes.
        let paused = match done.pause {
            Some(pause) => state
                .v3
                .automations
                .get(&done.automation_id)
                .cloned()
                .filter(|automation| automation.target == pause.expected_target)
                .and_then(|automation| {
                    let mut next = automation;
                    apply_pause(&mut next, Some(pause.reason.as_str())).ok()?;
                    Some(next)
                }),
            None => None,
        };
        state
            .v3
            .invocations
            .entry(done.automation_id.clone())
            .or_default()
            .insert(done.id.clone(), row);
        if let Some(automation) = paused {
            state.v3.automations.insert(done.automation_id, automation);
        }
        Ok(true)
    }

    async fn release_invocation(
        &self,
        automation_id: &str,
        id: &str,
        worker: &str,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        if let Some(row) = state
            .v3
            .invocations
            .get_mut(automation_id)
            .and_then(|rows| rows.get_mut(id))
        {
            if row.status == InvocationStatus::Queued && row.claimed_by.as_deref() == Some(worker) {
                row.claimed_by = None;
                row.lease_expires_at = None;
            }
        }
        Ok(())
    }

    async fn get_invocation(
        &self,
        automation_id: &str,
        id: &str,
    ) -> Result<Option<InvocationRow>, StoreError> {
        Ok(self
            .lock()
            .v3
            .invocations
            .get(automation_id)
            .and_then(|rows| rows.get(id))
            .cloned())
    }

    async fn list_invocations(
        &self,
        automation_id: &str,
        window: &ResourceWindow,
    ) -> Result<Vec<InvocationRow>, StoreError> {
        let state = self.lock();
        let rows = state
            .v3
            .invocations
            .get(automation_id)
            .map(|rows| rows.values().cloned().collect())
            .unwrap_or_default();
        Ok(page_rows(
            rows,
            window.order,
            window.after.as_deref(),
            window.limit,
            |row| &row.id,
        ))
    }
}

#[cfg(test)]
#[path = "memory_v3_test.rs"]
mod tests;
