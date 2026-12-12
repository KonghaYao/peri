//! PostgreSQL half of [`AutomationStore`].
//!
//! Schedule state and every claim transition are compare-and-set statements.
//! `claim_automation` advances the schedule and inserts its invocation in one
//! transaction; a zero-row `UPDATE` means another replica won, and an
//! occurrence that already has an invocation rolls the transaction back.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::Row;

use super::budget::{
    commit_batch, is_foreign_key_violation, unexplained, unreadable, within_budget,
    within_budget_mapped,
};
use super::SwarmStateStore;
use crate::domain::{
    AutomationCreatedBy, AutomationKind, AutomationPatch, AutomationRow, AutomationSchedule,
    AutomationStatus, AutomationTarget, AutomationWindow, ClaimAutomation, InvocationDone,
    InvocationError, InvocationRow, InvocationSource, InvocationStatus, PauseReason,
    ResourceWindow, SkipReason,
};
use crate::store::automations::{
    apply_patch, constraint_violation, matches_occurrence, should_resume, target_digest,
    validate_automation, validate_claim, validate_finish, validate_invocation,
};
use crate::store::{AutomationStore, DeliveryBinding, StoreError};

const INSERT_AUTOMATION_SQL: &str = "INSERT INTO swarm_automations (id, created_at, name, type,
        status, pause_reason, created_by, metadata, expression, timezone, run_at, next_run_at,
        target_json, target_agent_id, target_session_id)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)";
const SELECT_AUTOMATION_SQL: &str = "SELECT id, created_at, name, type, status, pause_reason,
        created_by, metadata, expression, timezone, run_at, next_run_at, target_json,
        target_agent_id, target_session_id
     FROM swarm_automations WHERE id = $1";
const LOCK_AUTOMATION_SQL: &str = "SELECT id, created_at, name, type, status, pause_reason,
        created_by, metadata, expression, timezone, run_at, next_run_at, target_json,
        target_agent_id, target_session_id
     FROM swarm_automations WHERE id = $1 FOR UPDATE";
const UPDATE_AUTOMATION_SQL: &str = "UPDATE swarm_automations SET name = $2, type = $3,
        status = $4, pause_reason = $5, created_by = $6, metadata = $7, expression = $8,
        timezone = $9, run_at = $10, next_run_at = $11, target_json = $12,
        target_agent_id = $13, target_session_id = $14
     WHERE id = $1
     RETURNING id, created_at, name, type, status, pause_reason, created_by, metadata,
        expression, timezone, run_at, next_run_at, target_json, target_agent_id,
        target_session_id";
const DELETE_AUTOMATION_SQL: &str = "DELETE FROM swarm_automations WHERE id = $1";
// A one-time schedule is marked completed when its occurrence is claimed, so a
// delivery that finds the target session missing/dead reopens it as paused
// (`plan §5.3`). Only the scheduler's target-failure reason may do that; the
// manual pause route still reports `completed` as a conflict.
const PAUSE_AUTOMATION_SQL: &str = "UPDATE swarm_automations
     SET status = 'paused', next_run_at = NULL, pause_reason = $2
     WHERE id = $1
       AND (status = 'active'
            OR (type = 'once' AND status = 'completed' AND $2 = 'target_session_failed'))
     RETURNING id, created_at, name, type, status, pause_reason, created_by, metadata,
        expression, timezone, run_at, next_run_at, target_json, target_agent_id,
        target_session_id";
// Same status rules as `PAUSE_AUTOMATION_SQL`, with the target precondition of
// a delivery failure: a target replaced while the delivery was in flight is
// never paused.
const PAUSE_AUTOMATION_IF_TARGET_SQL: &str = "UPDATE swarm_automations
     SET status = 'paused', next_run_at = NULL, pause_reason = $2
     WHERE id = $1 AND target_json = $3::jsonb
       AND (status = 'active'
            OR (type = 'once' AND status = 'completed' AND $2 = 'target_session_failed'))";
const RESUME_AUTOMATION_SQL: &str = "UPDATE swarm_automations
     SET status = 'active', pause_reason = NULL,
         next_run_at = CASE WHEN type = 'once' THEN GREATEST($2::bigint,
             (SELECT MAX(scheduled_at) + 1 FROM swarm_automation_invocations
              WHERE automation_id = $1 AND scheduled_at IS NOT NULL))
             ELSE $2 END
     WHERE id = $1 AND status = 'paused'
     RETURNING id, created_at, name, type, status, pause_reason, created_by, metadata,
        expression, timezone, run_at, next_run_at, target_json, target_agent_id,
        target_session_id";
const LIST_AUTOMATIONS_SQL: &str = "SELECT id, created_at, name, type, status, pause_reason,
        created_by, metadata, expression, timezone, run_at, next_run_at, target_json,
        target_agent_id, target_session_id
     FROM swarm_automations
     WHERE ($1::text IS NULL OR target_session_id = $1)
       AND ($2 = '' OR CASE WHEN $3 THEN id > $2 ELSE id < $2 END)
     ORDER BY CASE WHEN $3 THEN id END ASC, CASE WHEN NOT $3 THEN id END DESC LIMIT $4";
const DUE_AUTOMATIONS_SQL: &str = "SELECT id, created_at, name, type, status, pause_reason,
        created_by, metadata, expression, timezone, run_at, next_run_at, target_json,
        target_agent_id, target_session_id
     FROM swarm_automations
     WHERE status = 'active' AND next_run_at IS NOT NULL AND next_run_at <= $1
     ORDER BY next_run_at, id LIMIT $2";
const AGENT_EXISTS_SQL: &str =
    "SELECT EXISTS (SELECT 1 FROM swarm_agents WHERE id = $1 FOR KEY SHARE)";

const INSERT_INVOCATION_SQL: &str = "INSERT INTO swarm_automation_invocations (automation_id, id,
        created_at, scheduled_at, status, source_json, session_id, error_json, skip_reason,
        claimed_by, lease_expires_at, attempts, finished_at)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
     ON CONFLICT DO NOTHING";
const SELECT_INVOCATION_SQL: &str = "SELECT automation_id, id, created_at, scheduled_at, status,
        source_json, session_id, error_json, skip_reason, claimed_by, lease_expires_at, attempts,
        finished_at
     FROM swarm_automation_invocations WHERE automation_id = $1 AND id = $2";
const LIST_INVOCATIONS_SQL: &str = "SELECT automation_id, id, created_at, scheduled_at, status,
        source_json, session_id, error_json, skip_reason, claimed_by, lease_expires_at, attempts,
        finished_at
     FROM swarm_automation_invocations
     WHERE automation_id = $1 AND ($2 = '' OR CASE WHEN $3 THEN id > $2 ELSE id < $2 END)
     ORDER BY CASE WHEN $3 THEN id END ASC, CASE WHEN NOT $3 THEN id END DESC LIMIT $4";
const LOCK_OCCURRENCE_SQL: &str = "SELECT id, created_at, name, type, status, pause_reason,
        created_by, metadata, expression, timezone, run_at, next_run_at, target_json,
        target_agent_id, target_session_id
     FROM swarm_automations
     WHERE id = $1 AND status = 'active' AND next_run_at = $2
     FOR UPDATE SKIP LOCKED";
const CLAIM_AUTOMATION_SQL: &str = "UPDATE swarm_automations
     SET next_run_at = $3, status = $4, pause_reason = NULL
     WHERE id = $1 AND status = 'active' AND next_run_at = $2";
const CLAIM_INVOCATIONS_SQL: &str = "WITH candidate AS (
        SELECT automation_id, id FROM swarm_automation_invocations
        WHERE status = 'queued' AND (lease_expires_at IS NULL OR lease_expires_at <= $1)
        ORDER BY created_at, id LIMIT $2
        FOR UPDATE SKIP LOCKED
     )
     UPDATE swarm_automation_invocations i
     SET claimed_by = $3, lease_expires_at = $4, attempts = i.attempts + 1
     FROM candidate c
     WHERE i.automation_id = c.automation_id AND i.id = c.id
       AND i.status = 'queued' AND (i.lease_expires_at IS NULL OR i.lease_expires_at <= $1)
     RETURNING i.automation_id, i.id, i.created_at, i.scheduled_at, i.status, i.source_json,
        i.session_id, i.error_json, i.skip_reason, i.claimed_by, i.lease_expires_at, i.attempts,
        i.finished_at";
const FINISH_INVOCATION_SQL: &str = "UPDATE swarm_automation_invocations
     SET status = $3, session_id = $4, error_json = $5, skip_reason = $6, finished_at = $7,
         claimed_by = NULL, lease_expires_at = NULL
     WHERE automation_id = $1 AND id = $2 AND status = 'queued' AND claimed_by = $8";
const RELEASE_INVOCATION_SQL: &str = "UPDATE swarm_automation_invocations
     SET claimed_by = NULL, lease_expires_at = NULL
     WHERE automation_id = $1 AND id = $2 AND status = 'queued' AND claimed_by = $3";

fn json_value<T: Serialize>(value: &T, field: &'static str) -> Result<Value, StoreError> {
    serde_json::to_value(value).map_err(|error| {
        StoreError::Unavailable(format!("cannot encode automation {field}: {error}"))
    })
}

fn decode_json<T: DeserializeOwned>(row: &PgRow, field: &'static str) -> Result<T, StoreError> {
    row.try_get::<Json<T>, _>(field)
        .map(|Json(value)| value)
        .map_err(|error| unreadable(format!("automation {field}: {error}")))
}

fn text_enum<T: DeserializeOwned>(raw: &str, field: &'static str) -> Result<T, StoreError> {
    serde_json::from_value(Value::String(raw.to_owned()))
        .map_err(|error| unreadable(format!("automation {field}={raw:?}: {error}")))
}

fn required_text(row: &PgRow, field: &'static str) -> Result<String, StoreError> {
    row.try_get(field)
        .map_err(|error| unreadable(format!("automation {field}: {error}")))
}

fn optional_text(row: &PgRow, field: &'static str) -> Result<Option<String>, StoreError> {
    row.try_get(field)
        .map_err(|error| unreadable(format!("automation {field}: {error}")))
}

fn decode_automation(row: &PgRow) -> Result<AutomationRow, StoreError> {
    let kind = text_enum::<AutomationKind>(&required_text(row, "type")?, "type")?;
    let schedule = match kind {
        AutomationKind::Periodic => AutomationSchedule::Periodic {
            expression: optional_text(row, "expression")?
                .ok_or_else(|| unreadable("automation periodic row without expression"))?,
            timezone: optional_text(row, "timezone")?
                .ok_or_else(|| unreadable("automation periodic row without timezone"))?,
        },
        AutomationKind::Once => AutomationSchedule::Once {
            run_at: row
                .try_get::<Option<i64>, _>("run_at")
                .map_err(|error| unreadable(format!("automation run_at: {error}")))?
                .ok_or_else(|| unreadable("automation one-time row without run_at"))?,
        },
    };
    let status = text_enum::<AutomationStatus>(&required_text(row, "status")?, "status")?;
    let pause_reason = optional_text(row, "pause_reason")?
        .map(|raw| text_enum::<PauseReason>(&raw, "pause_reason"))
        .transpose()?;
    Ok(AutomationRow {
        id: required_text(row, "id")?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| unreadable(format!("automation created_at: {error}")))?,
        name: required_text(row, "name")?,
        status,
        pause_reason,
        created_by: decode_json::<AutomationCreatedBy>(row, "created_by")?,
        metadata: decode_json(row, "metadata")?,
        schedule,
        next_run_at: row
            .try_get("next_run_at")
            .map_err(|error| unreadable(format!("automation next_run_at: {error}")))?,
        target: decode_json::<AutomationTarget>(row, "target_json")?,
    })
}

fn decode_invocation(row: &PgRow) -> Result<InvocationRow, StoreError> {
    let status = text_enum::<InvocationStatus>(&required_text(row, "status")?, "status")?;
    let skip_reason = optional_text(row, "skip_reason")?
        .map(|raw| text_enum::<SkipReason>(&raw, "skip_reason"))
        .transpose()?;
    let attempts: i32 = row
        .try_get("attempts")
        .map_err(|error| unreadable(format!("invocation attempts: {error}")))?;
    Ok(InvocationRow {
        automation_id: required_text(row, "automation_id")?,
        id: required_text(row, "id")?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| unreadable(format!("invocation created_at: {error}")))?,
        scheduled_at: row
            .try_get("scheduled_at")
            .map_err(|error| unreadable(format!("invocation scheduled_at: {error}")))?,
        status,
        source: decode_json::<InvocationSource>(row, "source_json")?,
        session_id: optional_text(row, "session_id")?,
        error: row
            .try_get::<Option<Json<InvocationError>>, _>("error_json")
            .map(|value| value.map(|Json(error)| error))
            .map_err(|error| unreadable(format!("invocation error_json: {error}")))?,
        skip_reason,
        claimed_by: optional_text(row, "claimed_by")?,
        lease_expires_at: row
            .try_get("lease_expires_at")
            .map_err(|error| unreadable(format!("invocation lease_expires_at: {error}")))?,
        attempts: u32::try_from(attempts)
            .map_err(|_| unreadable(format!("invocation attempts={attempts}")))?,
        finished_at: row
            .try_get("finished_at")
            .map_err(|error| unreadable(format!("invocation finished_at: {error}")))?,
    })
}

#[async_trait::async_trait]
impl AutomationStore for SwarmStateStore {
    async fn create_automation(&self, row: AutomationRow) -> Result<(), StoreError> {
        validate_automation(&row)?;
        let agent_id = row.target.agent_id().map(str::to_owned);
        commit_batch("create_automation", 3, async {
            let mut transaction = self.begin("create_automation").await?;
            if let Some(agent_id) = agent_id.as_deref() {
                require_agent(&mut transaction, agent_id).await?;
            }
            let kind = row.kind();
            let created_by = json_value(&row.created_by, "created_by")?;
            let metadata = json_value(&row.metadata, "metadata")?;
            let target = json_value(&row.target, "target_json")?;
            let affected = sqlx::query(INSERT_AUTOMATION_SQL)
                .bind(&row.id)
                .bind(row.created_at)
                .bind(&row.name)
                .bind(kind.as_str())
                .bind(row.status.as_str())
                .bind(row.pause_reason.map(PauseReason::as_str))
                .bind(Json(created_by))
                .bind(Json(metadata))
                .bind(row.schedule.expression())
                .bind(row.schedule.timezone())
                .bind(row.schedule.run_at())
                .bind(row.next_run_at)
                .bind(Json(target))
                .bind(row.target.agent_id())
                .bind(row.target.session_id())
                .execute(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("create_automation", error))?
                .rows_affected();
            if affected != 1 {
                return Err(unexplained("create_automation", affected));
            }
            Ok((transaction, ()))
        })
        .await
    }

    async fn get_automation(&self, id: &str) -> Result<Option<AutomationRow>, StoreError> {
        let rows = within_budget(
            "get_automation",
            sqlx::query(SELECT_AUTOMATION_SQL)
                .bind(id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_automation(row).map(Some),
            rows => Err(StoreError::Unavailable(format!(
                "get_automation: swarm state store returned {} rows where at most one was \
                 required",
                rows.len()
            ))),
        }
    }

    async fn list_automations(
        &self,
        window: &AutomationWindow,
    ) -> Result<Vec<AutomationRow>, StoreError> {
        let rows = within_budget(
            "list_automations",
            sqlx::query(LIST_AUTOMATIONS_SQL)
                .bind(window.session_id.clone())
                .bind(window.after.clone().unwrap_or_default())
                .bind(window.order == crate::domain::ItemOrder::Asc)
                .bind(i64::from(window.fetch_limit()))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_automation).collect()
    }

    async fn list_due_automations(
        &self,
        now: i64,
        limit: u32,
    ) -> Result<Vec<AutomationRow>, StoreError> {
        let rows = within_budget(
            "list_due_automations",
            sqlx::query(DUE_AUTOMATIONS_SQL)
                .bind(now)
                .bind(i64::from(limit))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_automation).collect()
    }

    async fn update_automation(
        &self,
        id: &str,
        patch: AutomationPatch,
    ) -> Result<AutomationRow, StoreError> {
        let agent_id = patch
            .target
            .as_ref()
            .and_then(AutomationTarget::agent_id)
            .map(str::to_owned);
        commit_batch("update_automation", 4, async {
            let mut transaction = self.begin("update_automation").await?;
            if let Some(agent_id) = agent_id.as_deref() {
                require_agent(&mut transaction, agent_id).await?;
            }
            let current = sqlx::query(LOCK_AUTOMATION_SQL)
                .bind(id.to_owned())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("update_automation", error))?;
            let mut row = current
                .as_ref()
                .map(decode_automation)
                .transpose()?
                .ok_or_else(|| StoreError::NotFound(format!("automation {id}")))?;
            // A failed one-time delivery may have been resumed and paused
            // again. Neither the current status nor pause_reason proves that
            // the original occurrence is still editable.
            let has_history = if patch.schedule.is_some() && row.schedule.run_at().is_some() {
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (
                    SELECT 1 FROM swarm_automation_invocations
                    WHERE automation_id = $1 AND scheduled_at IS NOT NULL)",
                )
                .bind(id)
                .fetch_one(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("update_automation", error))?
            } else {
                false
            };
            if let Err(error) = apply_patch(&mut row, &patch, has_history) {
                // A rejected edit still holds the schedule's row lock. Wait
                // for PostgreSQL to release it before reporting the conflict.
                // A rollback queued by Drop can hide the occurrence from a
                // subsequent SKIP LOCKED claim on another connection.
                transaction
                    .rollback()
                    .await
                    .map_err(|e| super::budget::classify("update_automation", e))?;
                return Err(error);
            }
            let updated =
                bind_update(sqlx::query(UPDATE_AUTOMATION_SQL).bind(id.to_owned()), &row)?
                    .fetch_optional(&mut *transaction)
                    .await
                    .map_err(|error| super::budget::classify("update_automation", error))?;
            let updated = updated
                .as_ref()
                .map(decode_automation)
                .transpose()?
                .ok_or_else(|| unexplained("update_automation", 0))?;
            Ok((transaction, updated))
        })
        .await
    }

    async fn delete_automation(&self, id: &str) -> Result<(), StoreError> {
        let affected = within_budget(
            "delete_automation",
            sqlx::query(DELETE_AUTOMATION_SQL)
                .bind(id.to_owned())
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(StoreError::NotFound(format!("automation {id}"))),
            other => Err(unexplained("delete_automation", other)),
        }
    }

    async fn pause_automation(
        &self,
        id: &str,
        reason: Option<&str>,
    ) -> Result<AutomationRow, StoreError> {
        if reason.is_some_and(|reason| reason != "target_session_failed") {
            return Err(constraint_violation("unknown pause_reason"));
        }
        commit_batch("pause_automation", 2, async {
            let mut transaction = self.begin("pause_automation").await?;
            let updated = sqlx::query(PAUSE_AUTOMATION_SQL)
                .bind(id.to_owned())
                .bind(reason)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("pause_automation", error))?;
            if let Some(row) = updated.as_ref() {
                let row = decode_automation(row)?;
                return Ok((transaction, row));
            }
            let current = sqlx::query(SELECT_AUTOMATION_SQL)
                .bind(id.to_owned())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("pause_automation", error))?;
            let current = current
                .as_ref()
                .map(decode_automation)
                .transpose()?
                .ok_or_else(|| StoreError::NotFound(format!("automation {id}")))?;
            if current.status == AutomationStatus::Completed {
                return Err(StoreError::Conflict(format!(
                    "automation {id} is completed"
                )));
            }
            Ok((transaction, current))
        })
        .await
    }

    async fn resume_if_unchanged(
        &self,
        expected: &AutomationRow,
        next_run_at: i64,
    ) -> Result<AutomationRow, StoreError> {
        let id = expected.id.as_str();
        if next_run_at < 0 {
            return Err(constraint_violation("next_run_at must be non-negative"));
        }
        commit_batch("resume_automation", 2, async {
            let mut transaction = self.begin("resume_automation").await?;
            let current = sqlx::query(LOCK_AUTOMATION_SQL)
                .bind(id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("resume_automation", error))?;
            let current = current
                .as_ref()
                .map(decode_automation)
                .transpose()?
                .ok_or_else(|| StoreError::NotFound(format!("automation {id}")))?;
            if !should_resume(&current, expected)? {
                return Ok((transaction, current));
            }
            let updated = sqlx::query(RESUME_AUTOMATION_SQL)
                .bind(id)
                .bind(next_run_at)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("resume_automation", error))?
                .ok_or_else(|| unexplained("resume_automation", 0))?;
            Ok((transaction, decode_automation(&updated)?))
        })
        .await
    }

    async fn claim_automation(&self, claim: ClaimAutomation) -> Result<bool, StoreError> {
        validate_claim(&claim)?;
        commit_batch("claim_automation", 3, async {
            let mut transaction = self.begin("claim_automation").await?;
            let candidate = sqlx::query(LOCK_OCCURRENCE_SQL)
                .bind(&claim.id)
                .bind(claim.expected_next_run_at)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("claim_automation", error))?;
            let Some(candidate) = candidate else {
                return Ok((transaction, false));
            };
            if !matches_occurrence(&decode_automation(&candidate)?, &claim) {
                return Ok((transaction, false));
            }
            let affected = sqlx::query(CLAIM_AUTOMATION_SQL)
                .bind(&claim.id)
                .bind(claim.expected_next_run_at)
                .bind(claim.next_run_at)
                .bind(claim.next_status.as_str())
                .execute(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("claim_automation", error))?
                .rows_affected();
            if affected != 1 {
                return Err(unexplained("claim_automation", affected));
            }
            let inserted = bind_invocation(sqlx::query(INSERT_INVOCATION_SQL), &claim.invocation)?
                .execute(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("claim_automation", error))?
                .rows_affected();
            if inserted != 1 {
                return Err(StoreError::Conflict(format!(
                    "occurrence {} of @{} already has an invocation",
                    claim.expected_next_run_at, claim.id
                )));
            }
            Ok((transaction, true))
        })
        .await
    }

    async fn create_invocation(&self, row: InvocationRow) -> Result<(), StoreError> {
        validate_invocation(&row)?;
        let automation_id = row.automation_id.clone();
        let affected = within_budget_mapped(
            "create_invocation",
            bind_invocation(sqlx::query(INSERT_INVOCATION_SQL), &row)?.execute(self.pool()),
            |error| {
                is_foreign_key_violation(error)
                    .then(|| StoreError::NotFound(format!("automation {automation_id}")))
            },
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(StoreError::Conflict(format!(
                "invocation {} already exists or its occurrence is taken",
                row.id
            ))),
            other => Err(unexplained("create_invocation", other)),
        }
    }

    async fn claim_invocations(
        &self,
        now: i64,
        batch: u32,
        worker: &str,
        lease_until: i64,
    ) -> Result<Vec<InvocationRow>, StoreError> {
        let rows = within_budget(
            "claim_invocations",
            sqlx::query(CLAIM_INVOCATIONS_SQL)
                .bind(now)
                .bind(i64::from(batch))
                .bind(worker.to_owned())
                .bind(lease_until)
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_invocation).collect()
    }

    async fn bind_delivery(&self, claim: &InvocationRow) -> Result<DeliveryBinding, StoreError> {
        const OP: &str = "bind_delivery";
        const LOCK_CLAIM: &str = "SELECT source_json->>'peri_target_sha256_v1'
            FROM swarm_automation_invocations
            WHERE automation_id = $1 AND id = $2 AND status = 'queued'
              AND claimed_by = $3 AND attempts = $4
            FOR UPDATE";
        const BIND: &str = "UPDATE swarm_automation_invocations
            SET source_json = source_json || jsonb_build_object('peri_target_sha256_v1', $3::text)
            WHERE automation_id = $1 AND id = $2";
        let attempts = i32::try_from(claim.attempts)
            .map_err(|_| constraint_violation("attempts exceed the column range"))?;
        commit_batch(OP, 3, async {
            let mut transaction = self.begin(OP).await?;
            // Parent first, the same lock order as delete + ON DELETE CASCADE.
            let row = sqlx::query(LOCK_AUTOMATION_SQL)
                .bind(&claim.automation_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify(OP, error))?;
            let Some(row) = row else {
                return Ok((transaction, DeliveryBinding::LostClaim));
            };
            let automation = decode_automation(&row)?;
            let digest = target_digest(&automation.target)?;
            let existing = sqlx::query_scalar::<_, Option<String>>(LOCK_CLAIM)
                .bind(&claim.automation_id)
                .bind(&claim.id)
                .bind(claim.claimed_by.as_deref())
                .bind(attempts)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify(OP, error))?;
            match existing {
                None => return Ok((transaction, DeliveryBinding::LostClaim)),
                Some(Some(saved)) if saved != digest => {
                    return Ok((transaction, DeliveryBinding::TargetChanged));
                }
                Some(Some(_)) => {}
                Some(None) => {
                    let affected = sqlx::query(BIND)
                        .bind(&claim.automation_id)
                        .bind(&claim.id)
                        .bind(digest)
                        .execute(&mut *transaction)
                        .await
                        .map_err(|error| super::budget::classify(OP, error))?
                        .rows_affected();
                    if affected != 1 {
                        return Err(unexplained(OP, affected));
                    }
                }
            }
            Ok((transaction, DeliveryBinding::Ready(Box::new(automation))))
        })
        .await
    }

    async fn finish_invocation(&self, done: InvocationDone) -> Result<bool, StoreError> {
        validate_finish(&done)?;
        let error = done
            .error
            .as_ref()
            .map(|error| json_value(error, "error_json"))
            .transpose()?
            .map(Json);
        let pause_reason = done.pause.as_ref().map(|pause| pause.reason.as_str());
        let expected_target = done
            .pause
            .as_ref()
            .map(|pause| json_value(&pause.expected_target, "target_json").map(Json))
            .transpose()?;
        commit_batch("finish_invocation", 3, async {
            let mut transaction = self.begin("finish_invocation").await?;
            if pause_reason.is_some() {
                // Avoid a child/parent lock inversion with delete or delivery.
                let locked =
                    sqlx::query("SELECT id FROM swarm_automations WHERE id = $1 FOR UPDATE")
                        .bind(&done.automation_id)
                        .fetch_optional(&mut *transaction)
                        .await
                        .map_err(|error| super::budget::classify("finish_invocation", error))?;
                if locked.is_none() {
                    return Ok((transaction, false));
                }
            }
            let affected = sqlx::query(FINISH_INVOCATION_SQL)
                .bind(&done.automation_id)
                .bind(&done.id)
                .bind(done.status.as_str())
                .bind(done.session_id.as_deref())
                .bind(error)
                .bind(done.skip_reason.map(SkipReason::as_str))
                .bind(done.finished_at)
                .bind(&done.worker)
                .execute(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("finish_invocation", error))?
                .rows_affected();
            match affected {
                1 => {}
                0 => return Ok((transaction, false)),
                other => return Err(unexplained("finish_invocation", other)),
            }
            if let (Some(reason), Some(target)) = (pause_reason, expected_target) {
                sqlx::query(PAUSE_AUTOMATION_IF_TARGET_SQL)
                    .bind(&done.automation_id)
                    .bind(reason)
                    .bind(target)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| super::budget::classify("finish_invocation", error))?;
                // Zero rows is not an error: the target changed or the stored
                // status does not allow pausing.
            }
            Ok((transaction, true))
        })
        .await
    }

    async fn release_invocation(
        &self,
        automation_id: &str,
        id: &str,
        worker: &str,
    ) -> Result<(), StoreError> {
        within_budget(
            "release_invocation",
            sqlx::query(RELEASE_INVOCATION_SQL)
                .bind(automation_id.to_owned())
                .bind(id.to_owned())
                .bind(worker.to_owned())
                .execute(self.pool()),
        )
        .await?;
        Ok(())
    }

    async fn get_invocation(
        &self,
        automation_id: &str,
        id: &str,
    ) -> Result<Option<InvocationRow>, StoreError> {
        let rows = within_budget(
            "get_invocation",
            sqlx::query(SELECT_INVOCATION_SQL)
                .bind(automation_id.to_owned())
                .bind(id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_invocation(row).map(Some),
            rows => Err(StoreError::Unavailable(format!(
                "get_invocation: swarm state store returned {} rows where at most one was \
                 required",
                rows.len()
            ))),
        }
    }

    async fn list_invocations(
        &self,
        automation_id: &str,
        window: &ResourceWindow,
    ) -> Result<Vec<InvocationRow>, StoreError> {
        let rows = within_budget(
            "list_invocations",
            sqlx::query(LIST_INVOCATIONS_SQL)
                .bind(automation_id.to_owned())
                .bind(window.after.clone().unwrap_or_default())
                .bind(window.order == crate::domain::ItemOrder::Asc)
                .bind(i64::from(window.fetch_limit()))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_invocation).collect()
    }
}

async fn require_agent(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    agent_id: &str,
) -> Result<(), StoreError> {
    let exists: bool = sqlx::query_scalar(AGENT_EXISTS_SQL)
        .bind(agent_id.to_owned())
        .fetch_one(&mut **transaction)
        .await
        .map_err(|error| super::budget::classify("require_agent", error))?;
    if exists {
        Ok(())
    } else {
        Err(StoreError::NotFound(format!("agent {agent_id}")))
    }
}

/// Bind `name, type, status, ...` (every mutable column) in one place so insert
/// and update cannot drift.
fn bind_update<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    row: &'q AutomationRow,
) -> Result<sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>, StoreError> {
    Ok(query
        .bind(&row.name)
        .bind(row.kind().as_str())
        .bind(row.status.as_str())
        .bind(row.pause_reason.map(PauseReason::as_str))
        .bind(Json(json_value(&row.created_by, "created_by")?))
        .bind(Json(json_value(&row.metadata, "metadata")?))
        .bind(row.schedule.expression())
        .bind(row.schedule.timezone())
        .bind(row.schedule.run_at())
        .bind(row.next_run_at)
        .bind(Json(json_value(&row.target, "target_json")?))
        .bind(row.target.agent_id())
        .bind(row.target.session_id()))
}

fn bind_invocation<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    row: &'q InvocationRow,
) -> Result<sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>, StoreError> {
    let attempts = i32::try_from(row.attempts)
        .map_err(|_| constraint_violation("attempts exceed the column range"))?;
    let error = row
        .error
        .as_ref()
        .map(|error| json_value(error, "error_json"))
        .transpose()?
        .map(Json);
    Ok(query
        .bind(&row.automation_id)
        .bind(&row.id)
        .bind(row.created_at)
        .bind(row.scheduled_at)
        .bind(row.status.as_str())
        .bind(Json(json_value(&row.source, "source_json")?))
        .bind(row.session_id.as_deref())
        .bind(error)
        .bind(row.skip_reason.map(SkipReason::as_str))
        .bind(row.claimed_by.as_deref())
        .bind(row.lease_expires_at)
        .bind(attempts)
        .bind(row.finished_at))
}

#[cfg(test)]
#[path = "automations_test.rs"]
mod tests;
