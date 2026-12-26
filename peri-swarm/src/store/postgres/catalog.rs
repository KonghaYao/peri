//! PostgreSQL history and memory stores. Public IDs and the parent store
//! scope are matched in the statement that reads or writes each resource.

use std::collections::BTreeMap;

use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::Row;

use super::budget::{
    is_foreign_key_violation, unexplained, unreadable, within_budget, within_budget_mapped,
};
use super::SwarmStateStore;
use crate::domain::catalog::{
    MemoryNote, NoteMetadata, StoreCursor, StoreInfo, StoreKind, StoreMember, StorePatch,
};
use crate::domain::UpdateField;
use crate::store::{AgentStoreCatalog, StoreError};

type StoreRow = (
    String,
    Option<String>,
    Option<Json<BTreeMap<String, String>>>,
    i64,
);

fn decode_store((id, name, metadata, created_at): StoreRow) -> StoreInfo {
    StoreInfo {
        id,
        name,
        metadata: metadata.map(|Json(value)| value),
        created_at,
    }
}

fn replacement<T>(field: UpdateField<T>) -> Option<T> {
    match field {
        UpdateField::Keep | UpdateField::Clear => None,
        UpdateField::Set(value) => Some(value),
    }
}

fn missing_store() -> StoreError {
    StoreError::NotFound("store".into())
}

fn missing_note() -> StoreError {
    StoreError::NotFound("memory note".into())
}

fn decode_metadata(row: &PgRow) -> Result<NoteMetadata, StoreError> {
    Ok(NoteMetadata {
        id: row.try_get("note_id").map_err(unreadable)?,
        path: row.try_get("path").map_err(unreadable)?,
        revision: row.try_get("revision").map_err(unreadable)?,
        created_at: row.try_get("created_at").map_err(unreadable)?,
        updated_at: row.try_get("updated_at").map_err(unreadable)?,
    })
}

fn decode_note(row: &PgRow) -> Result<MemoryNote, StoreError> {
    Ok(MemoryNote {
        meta: decode_metadata(row)?,
        content: row.try_get("content").map_err(unreadable)?,
    })
}

// The outer row distinguishes a missing parent (no rows) from a valid empty
// page (one NULL child), using the very same snapshot as the page query.
fn decode_page<T>(
    rows: &[PgRow],
    decode: impl Fn(&PgRow) -> Result<T, StoreError>,
) -> Result<Vec<T>, StoreError> {
    let first = rows.first().ok_or_else(missing_store)?;
    if first
        .try_get::<Option<&str>, _>(0)
        .map_err(unreadable)?
        .is_none()
    {
        return Ok(Vec::new());
    }
    rows.iter().map(decode).collect()
}

// A failed compare-and-swap never mutates the note. Only this failure path
// needs a second read to distinguish a missing note from a stale revision.
async fn revision_error(store: &SwarmStateStore, parent: &str, id: &str) -> StoreError {
    let exists = within_budget(
        "check_note_revision",
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM swarm_memory_notes WHERE store_id = $1 AND note_id = $2)",
        )
        .bind(parent)
        .bind(id)
        .fetch_one(store.pool()),
    )
    .await;
    match exists {
        Ok(true) => StoreError::Conflict("memory note revision changed".into()),
        Ok(false) => missing_note(),
        Err(error) => error,
    }
}

#[async_trait]
impl AgentStoreCatalog for SwarmStateStore {
    async fn create_store(
        &self,
        kind: StoreKind,
        info: StoreInfo,
    ) -> Result<StoreInfo, StoreError> {
        let affected = within_budget(
            "create_store",
            sqlx::query(
                "INSERT INTO swarm_stores (store_id, kind, name, metadata, created_at)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(&info.id)
            .bind(kind.as_str())
            .bind(info.name.as_deref())
            .bind(info.metadata.as_ref().map(Json))
            .bind(info.created_at)
            .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(info),
            other => Err(unexplained("create_store", other)),
        }
    }

    async fn get_store(&self, kind: StoreKind, id: &str) -> Result<StoreInfo, StoreError> {
        within_budget(
            "get_store",
            sqlx::query_as::<_, StoreRow>(
                "SELECT store_id, name, metadata, created_at FROM swarm_stores
                 WHERE kind = $1 AND store_id = $2",
            )
            .bind(kind.as_str())
            .bind(id)
            .fetch_optional(self.pool()),
        )
        .await?
        .map(decode_store)
        .ok_or_else(missing_store)
    }

    async fn list_stores(
        &self,
        kind: StoreKind,
        after: Option<&StoreCursor>,
        limit: u32,
    ) -> Result<Vec<StoreInfo>, StoreError> {
        let rows = within_budget(
            "list_stores",
            sqlx::query_as::<_, StoreRow>(
                "SELECT store_id, name, metadata, created_at FROM swarm_stores
                 WHERE kind = $1 AND ($2::bigint IS NULL OR (created_at, store_id) < ($2, $3))
                 ORDER BY created_at DESC, store_id DESC LIMIT $4",
            )
            .bind(kind.as_str())
            .bind(after.map(|cursor| cursor.at))
            .bind(after.map(|cursor| cursor.id.as_str()))
            .bind(i64::from(limit) + 1)
            .fetch_all(self.pool()),
        )
        .await?;
        Ok(rows.into_iter().map(decode_store).collect())
    }

    async fn update_store(
        &self,
        kind: StoreKind,
        id: &str,
        patch: StorePatch,
    ) -> Result<StoreInfo, StoreError> {
        within_budget(
            "update_store",
            sqlx::query_as::<_, StoreRow>(
                "UPDATE swarm_stores SET name = CASE WHEN $3 THEN name ELSE $4 END,
                         metadata = CASE WHEN $5 THEN metadata ELSE $6 END
                 WHERE kind = $1 AND store_id = $2 RETURNING store_id, name, metadata, created_at",
            )
            .bind(kind.as_str())
            .bind(id)
            .bind(patch.name.is_keep())
            .bind(replacement(patch.name))
            .bind(patch.metadata.is_keep())
            .bind(replacement(patch.metadata).map(Json))
            .fetch_optional(self.pool()),
        )
        .await?
        .map(decode_store)
        .ok_or_else(missing_store)
    }

    async fn delete_history_store(&self, id: &str) -> Result<(), StoreError> {
        let affected = within_budget(
            "delete_history_store",
            sqlx::query("DELETE FROM swarm_stores WHERE store_id = $1 AND kind = 'history'")
                .bind(id)
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(missing_store()),
            other => Err(unexplained("delete_history_store", other)),
        }
    }

    async fn enroll_session(
        &self,
        store: &str,
        logical_id: &str,
        root_session_id: &str,
        enrolled_at: i64,
    ) -> Result<(), StoreError> {
        // Lock the exact session generation until the membership is inserted.
        // A duplicate enrollment keeps its original position in the listing.
        let present: bool = within_budget(
            "enroll_session",
            sqlx::query_scalar(
                "WITH parents AS (
                    SELECT p.store_id, s.logical_id
                    FROM swarm_stores p CROSS JOIN swarm_sessions s
                    WHERE p.store_id = $1 AND p.kind = 'history'
                      AND s.logical_id = $2 AND s.root_session_id = $3
                    FOR SHARE OF p, s
                 ), enrolled AS (
                    INSERT INTO swarm_history_sessions (store_id, logical_id, enrolled_at)
                    SELECT store_id, logical_id, $4 FROM parents
                    ON CONFLICT (store_id, logical_id) DO NOTHING
                 )
                 SELECT EXISTS (SELECT 1 FROM parents)",
            )
            .bind(store)
            .bind(logical_id)
            .bind(root_session_id)
            .bind(enrolled_at)
            .fetch_one(self.pool()),
        )
        .await?;
        if !present {
            return Err(StoreError::NotFound("history store or session".into()));
        }
        Ok(())
    }

    async fn list_members(
        &self,
        store: &str,
        after: Option<&StoreCursor>,
        limit: u32,
    ) -> Result<Vec<StoreMember>, StoreError> {
        // The session primary key uses the database collation, while the
        // membership cursor orders IDs bytewise. Match the indexed expression
        // on each side so a short page never requires scanning all sessions.
        let rows = within_budget(
            "list_members",
            sqlx::query(
                "SELECT page.logical_id, page.enrolled_at, page.root_session_id
                 FROM swarm_stores parent LEFT JOIN LATERAL (
                    SELECT m.logical_id, m.enrolled_at, s.root_session_id
                    FROM swarm_history_sessions m JOIN swarm_sessions s
                      ON s.logical_id = m.logical_id COLLATE \"default\"
                    WHERE m.store_id = parent.store_id
                      AND ($2::bigint IS NULL OR (m.enrolled_at, m.logical_id) < ($2, $3))
                    ORDER BY m.enrolled_at DESC, m.logical_id DESC LIMIT $4
                 ) page ON TRUE
                 WHERE parent.store_id = $1 AND parent.kind = 'history'
                 ORDER BY page.enrolled_at DESC, page.logical_id DESC",
            )
            .bind(store)
            .bind(after.map(|cursor| cursor.at))
            .bind(after.map(|cursor| cursor.id.as_str()))
            .bind(i64::from(limit) + 1)
            .fetch_all(self.pool()),
        )
        .await?;
        decode_page(&rows, |row| {
            Ok(StoreMember {
                cursor: StoreCursor {
                    id: row.try_get("logical_id").map_err(unreadable)?,
                    at: row.try_get("enrolled_at").map_err(unreadable)?,
                },
                root_session_id: row.try_get("root_session_id").map_err(unreadable)?,
            })
        })
    }

    async fn create_note(&self, store: &str, note: MemoryNote) -> Result<MemoryNote, StoreError> {
        let affected = within_budget_mapped(
            "create_note",
            sqlx::query(
                "INSERT INTO swarm_memory_notes
                    (note_id, store_id, path, content, revision, created_at, updated_at)
                 SELECT $2, store_id, $3, $4, $5, $6, $7 FROM swarm_stores
                 WHERE store_id = $1 AND kind = 'memory'",
            )
            .bind(store)
            .bind(&note.meta.id)
            .bind(&note.meta.path)
            .bind(&note.content)
            .bind(note.meta.revision)
            .bind(note.meta.created_at)
            .bind(note.meta.updated_at)
            .execute(self.pool()),
            |error| is_foreign_key_violation(error).then(missing_store),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(note),
            0 => Err(missing_store()),
            other => Err(unexplained("create_note", other)),
        }
    }

    async fn get_note(&self, store: &str, id: &str) -> Result<MemoryNote, StoreError> {
        let row = within_budget(
            "get_note",
            sqlx::query(
                "SELECT note_id, path, revision, created_at, updated_at, content
                 FROM swarm_memory_notes WHERE store_id = $1 AND note_id = $2",
            )
            .bind(store)
            .bind(id)
            .fetch_optional(self.pool()),
        )
        .await?
        .ok_or_else(missing_note)?;
        decode_note(&row)
    }

    async fn get_note_by_path(&self, store: &str, path: &str) -> Result<MemoryNote, StoreError> {
        let row = within_budget(
            "get_note_by_path",
            sqlx::query(
                "SELECT note_id, path, revision, created_at, updated_at, content
                 FROM swarm_memory_notes WHERE store_id = $1 AND path = $2",
            )
            .bind(store)
            .bind(path)
            .fetch_optional(self.pool()),
        )
        .await?
        .ok_or_else(missing_note)?;
        decode_note(&row)
    }

    async fn list_notes(
        &self,
        store: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<NoteMetadata>, StoreError> {
        let rows = within_budget(
            "list_notes",
            sqlx::query(
                "SELECT page.note_id, page.path, page.revision, page.created_at, page.updated_at
                 FROM swarm_stores parent LEFT JOIN LATERAL (
                    SELECT note_id, path, revision, created_at, updated_at FROM swarm_memory_notes
                    WHERE store_id = parent.store_id AND ($2::text IS NULL OR note_id < $2)
                    ORDER BY note_id DESC LIMIT $3
                 ) page ON TRUE
                 WHERE parent.store_id = $1 AND parent.kind = 'memory'
                 ORDER BY page.note_id DESC",
            )
            .bind(store)
            .bind(after)
            .bind(i64::from(limit) + 1)
            .fetch_all(self.pool()),
        )
        .await?;
        decode_page(&rows, decode_metadata)
    }

    async fn update_note(
        &self,
        store: &str,
        id: &str,
        expected: i64,
        content: &str,
        now: i64,
    ) -> Result<MemoryNote, StoreError> {
        let row = within_budget(
            "update_note",
            sqlx::query(
                "UPDATE swarm_memory_notes SET content = $4, revision = revision + 1,
                         updated_at = GREATEST(updated_at, $5)
                 WHERE store_id = $1 AND note_id = $2 AND revision = $3
                   AND revision < 9223372036854775807
                 RETURNING note_id, path, revision, created_at, updated_at, content",
            )
            .bind(store)
            .bind(id)
            .bind(expected)
            .bind(content)
            .bind(now)
            .fetch_optional(self.pool()),
        )
        .await?;
        match row {
            Some(row) => decode_note(&row),
            None => Err(revision_error(self, store, id).await),
        }
    }

    async fn delete_note(&self, store: &str, id: &str, expected: i64) -> Result<(), StoreError> {
        let affected = within_budget(
            "delete_note",
            sqlx::query(
                "DELETE FROM swarm_memory_notes
                 WHERE store_id = $1 AND note_id = $2 AND revision = $3",
            )
            .bind(store)
            .bind(id)
            .bind(expected)
            .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(revision_error(self, store, id).await),
            other => Err(unexplained("delete_note", other)),
        }
    }
}

#[cfg(test)]
#[path = "catalog_test.rs"]
mod tests;
