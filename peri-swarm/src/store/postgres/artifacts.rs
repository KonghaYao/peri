//! PostgreSQL half of [`ArtifactStore`].
//!
//! One additive `swarm_artifacts` table (schema v5). The blob store owns the
//! bytes, size, content type and ETag; this module persists only the approved
//! nine columns. A duplicate `artifact_id` or `(logical_id, idempotency_key)`
//! is a unique violation reported as [`StoreError::Conflict`]; a missing owning
//! session is a foreign-key violation mapped to [`StoreError::NotFound`].
//! Deleting a session cascades to its artifact rows through the database.

use async_trait::async_trait;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::Row;

use super::budget::{
    is_foreign_key_violation, unexpected_row_count, unexplained, unreadable, within_budget,
    within_budget_mapped,
};
use super::SwarmStateStore;
use crate::domain::{ArtifactRow, ArtifactsWindow, ItemOrder};
use crate::store::{ArtifactStore, StoreError};

const INSERT_ARTIFACT_SQL: &str = "INSERT INTO swarm_artifacts (
    artifact_id, logical_id, name, sha256, metadata_json, source, created_at,
    expires_at, idempotency_key)
SELECT $1, logical_id, $3, $4, $5, $6, $7, $8, $9 FROM swarm_sessions
WHERE logical_id = $2 AND root_session_id = $10 FOR KEY SHARE";

const SELECT_ARTIFACT_SQL: &str = "SELECT artifact_id, logical_id, name, sha256, metadata_json,
        source, created_at, expires_at, idempotency_key
     FROM swarm_artifacts WHERE logical_id = $1 AND artifact_id = $2";

const SELECT_ARTIFACT_BY_IDEMPOTENCY_SQL: &str =
    "SELECT artifact_id, logical_id, name, sha256, metadata_json, source, created_at, expires_at,
        idempotency_key
     FROM swarm_artifacts WHERE logical_id = $1 AND idempotency_key = $2
       AND EXISTS (SELECT 1 FROM swarm_sessions WHERE logical_id = $1 AND root_session_id = $3)";

const DELETE_ARTIFACT_SQL: &str =
    "DELETE FROM swarm_artifacts WHERE logical_id = $1 AND artifact_id = $2";

const LIST_ASC_SQL: &str = "SELECT artifact_id, logical_id, name, sha256, metadata_json, source,
        created_at, expires_at, idempotency_key
     FROM swarm_artifacts WHERE logical_id = $1
     ORDER BY created_at ASC, artifact_id ASC LIMIT $2";

const LIST_ASC_AFTER_SQL: &str = "SELECT artifact_id, logical_id, name, sha256, metadata_json,
        source, created_at, expires_at, idempotency_key
     FROM swarm_artifacts
     WHERE logical_id = $1 AND (created_at > $2 OR (created_at = $2 AND artifact_id > $3))
     ORDER BY created_at ASC, artifact_id ASC LIMIT $4";

const LIST_DESC_SQL: &str = "SELECT artifact_id, logical_id, name, sha256, metadata_json, source,
        created_at, expires_at, idempotency_key
     FROM swarm_artifacts WHERE logical_id = $1
     ORDER BY created_at DESC, artifact_id DESC LIMIT $2";

const LIST_DESC_AFTER_SQL: &str = "SELECT artifact_id, logical_id, name, sha256, metadata_json,
        source, created_at, expires_at, idempotency_key
     FROM swarm_artifacts
     WHERE logical_id = $1 AND (created_at < $2 OR (created_at = $2 AND artifact_id < $3))
     ORDER BY created_at DESC, artifact_id DESC LIMIT $4";

fn decode_artifact(row: &PgRow) -> Result<ArtifactRow, StoreError> {
    let metadata = row
        .try_get::<Json<Value>, _>("metadata_json")
        .map_err(|error| unreadable(format!("artifact metadata_json: {error}")))?;
    let metadata = match metadata.0 {
        Value::Object(map) => map,
        _ => return Err(unreadable("artifact metadata_json is not an object")),
    };
    Ok(ArtifactRow {
        artifact_id: row
            .try_get("artifact_id")
            .map_err(|error| unreadable(format!("artifact artifact_id: {error}")))?,
        logical_id: row
            .try_get("logical_id")
            .map_err(|error| unreadable(format!("artifact logical_id: {error}")))?,
        name: row
            .try_get("name")
            .map_err(|error| unreadable(format!("artifact name: {error}")))?,
        sha256: row
            .try_get("sha256")
            .map_err(|error| unreadable(format!("artifact sha256: {error}")))?,
        metadata,
        source: row
            .try_get("source")
            .map_err(|error| unreadable(format!("artifact source: {error}")))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| unreadable(format!("artifact created_at: {error}")))?,
        expires_at: row
            .try_get("expires_at")
            .map_err(|error| unreadable(format!("artifact expires_at: {error}")))?,
        idempotency_key: row
            .try_get("idempotency_key")
            .map_err(|error| unreadable(format!("artifact idempotency_key: {error}")))?,
    })
}

impl SwarmStateStore {
    /// Cursor lookup used by [`Self::list_artifacts`].
    async fn fetch_artifact(
        &self,
        logical_id: &str,
        artifact_id: &str,
    ) -> Result<Option<ArtifactRow>, StoreError> {
        let rows = within_budget(
            "get_artifact",
            sqlx::query(SELECT_ARTIFACT_SQL)
                .bind(logical_id.to_owned())
                .bind(artifact_id.to_owned())
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_artifact(row).map(Some),
            rows => Err(unexpected_row_count("get_artifact", rows.len())),
        }
    }
}

#[async_trait]
impl ArtifactStore for SwarmStateStore {
    async fn lock_artifact_session(
        &self,
        logical_id: &str,
        root_session_id: &str,
    ) -> Result<Box<dyn Send>, StoreError> {
        let mut tx = within_budget("lock_artifact_session", self.pool().begin()).await?;
        let row = within_budget(
            "lock_artifact_session",
            sqlx::query(
                "SELECT 1 FROM swarm_sessions WHERE logical_id = $1 AND root_session_id = $2
             AND state NOT IN ('vault_mutating', 'vault_stop_unconfirmed') FOR KEY SHARE",
            )
            .bind(logical_id)
            .bind(root_session_id)
            .fetch_optional(&mut *tx),
        )
        .await?;
        if row.is_none() {
            return Err(StoreError::NotFound(format!("session {logical_id}")));
        }
        // Read-only. SQLx rolls the transaction back when the guard drops.
        Ok(Box::new(tx))
    }

    async fn create_artifact(
        &self,
        root_session_id: &str,
        row: ArtifactRow,
    ) -> Result<(), StoreError> {
        let metadata = Value::Object(row.metadata.clone());
        let affected = within_budget_mapped(
            "create_artifact",
            sqlx::query(INSERT_ARTIFACT_SQL)
                .bind(&row.artifact_id)
                .bind(&row.logical_id)
                .bind(&row.name)
                .bind(&row.sha256)
                .bind(Json(metadata))
                .bind(&row.source)
                .bind(row.created_at)
                .bind(row.expires_at)
                .bind(row.idempotency_key.as_deref())
                .bind(root_session_id)
                .execute(self.pool()),
            |error| {
                is_foreign_key_violation(error)
                    .then(|| StoreError::NotFound(format!("session {}", row.logical_id)))
            },
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(StoreError::NotFound(format!("session {}", row.logical_id))),
            other => Err(unexplained("create_artifact", other)),
        }
    }

    async fn get_artifact(
        &self,
        logical_id: &str,
        artifact_id: &str,
    ) -> Result<Option<ArtifactRow>, StoreError> {
        self.fetch_artifact(logical_id, artifact_id).await
    }

    async fn get_artifact_by_idempotency(
        &self,
        logical_id: &str,
        root_session_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<ArtifactRow>, StoreError> {
        let rows = within_budget(
            "get_artifact_by_idempotency",
            sqlx::query(SELECT_ARTIFACT_BY_IDEMPOTENCY_SQL)
                .bind(logical_id.to_owned())
                .bind(idempotency_key.to_owned())
                .bind(root_session_id)
                .fetch_all(self.pool()),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_artifact(row).map(Some),
            rows => Err(unexpected_row_count(
                "get_artifact_by_idempotency",
                rows.len(),
            )),
        }
    }

    async fn list_artifacts(
        &self,
        logical_id: &str,
        window: &ArtifactsWindow,
    ) -> Result<Vec<ArtifactRow>, StoreError> {
        // The service rejects an unknown cursor; a missing row here simply
        // selects nothing.
        let after = match window.after.as_deref() {
            Some(after) => self.fetch_artifact(logical_id, after).await?,
            None => None,
        };
        if window.after.is_some() && after.is_none() {
            return Ok(Vec::new());
        }
        let probe = i64::from(window.fetch_limit());
        let rows = match (window.order, after) {
            (ItemOrder::Asc, Some(after)) => {
                within_budget(
                    "list_artifacts",
                    sqlx::query(LIST_ASC_AFTER_SQL)
                        .bind(logical_id.to_owned())
                        .bind(after.created_at)
                        .bind(after.artifact_id)
                        .bind(probe)
                        .fetch_all(self.pool()),
                )
                .await?
            }
            (ItemOrder::Asc, None) => {
                within_budget(
                    "list_artifacts",
                    sqlx::query(LIST_ASC_SQL)
                        .bind(logical_id.to_owned())
                        .bind(probe)
                        .fetch_all(self.pool()),
                )
                .await?
            }
            (ItemOrder::Desc, Some(after)) => {
                within_budget(
                    "list_artifacts",
                    sqlx::query(LIST_DESC_AFTER_SQL)
                        .bind(logical_id.to_owned())
                        .bind(after.created_at)
                        .bind(after.artifact_id)
                        .bind(probe)
                        .fetch_all(self.pool()),
                )
                .await?
            }
            (ItemOrder::Desc, None) => {
                within_budget(
                    "list_artifacts",
                    sqlx::query(LIST_DESC_SQL)
                        .bind(logical_id.to_owned())
                        .bind(probe)
                        .fetch_all(self.pool()),
                )
                .await?
            }
        };
        rows.iter().map(decode_artifact).collect()
    }

    async fn delete_artifact(
        &self,
        logical_id: &str,
        artifact_id: &str,
    ) -> Result<bool, StoreError> {
        let affected = within_budget(
            "delete_artifact",
            sqlx::query(DELETE_ARTIFACT_SQL)
                .bind(logical_id.to_owned())
                .bind(artifact_id.to_owned())
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(unexplained("delete_artifact", other)),
        }
    }
}
