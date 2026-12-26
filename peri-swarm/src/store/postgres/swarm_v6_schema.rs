//! v6 history stores, session membership and memory notes. Only derived
//! indexes are repairable. Never recreate a missing constraint or data table.

use sqlx::{Postgres, Transaction};

use super::{schema_failure, IndexSpec, SwarmStateError};

pub(super) const DDL: &str = include_str!("swarm_v6_schema.sql");

pub(super) const EXPECTED_COLUMNS: [(&str, &[&str]); 3] = [
    (
        "swarm_stores",
        &["store_id", "kind", "name", "metadata", "created_at"],
    ),
    (
        "swarm_history_sessions",
        &["store_id", "logical_id", "enrolled_at"],
    ),
    (
        "swarm_memory_notes",
        &[
            "note_id",
            "store_id",
            "path",
            "content",
            "revision",
            "created_at",
            "updated_at",
        ],
    ),
];

pub(super) const INDEXES: [IndexSpec; 4] = [
    IndexSpec {
        name: "swarm_stores_by_kind",
        table: "swarm_stores",
        columns: "kind, created_at DESC, store_id DESC",
        unique: false,
        partial: false,
        ddl: "CREATE INDEX swarm_stores_by_kind ON swarm_stores (kind, created_at DESC, store_id DESC)",
    },
    IndexSpec {
        name: "swarm_history_by_store",
        table: "swarm_history_sessions",
        columns: "store_id, enrolled_at DESC, logical_id DESC",
        unique: false,
        partial: false,
        ddl: "CREATE INDEX swarm_history_by_store ON swarm_history_sessions (store_id, enrolled_at DESC, logical_id DESC)",
    },
    IndexSpec {
        name: "swarm_history_by_session",
        table: "swarm_history_sessions",
        columns: "logical_id",
        unique: false,
        partial: false,
        ddl: "CREATE INDEX swarm_history_by_session ON swarm_history_sessions (logical_id)",
    },
    IndexSpec {
        name: "swarm_notes_by_store",
        table: "swarm_memory_notes",
        columns: "store_id, note_id DESC",
        unique: false,
        partial: false,
        ddl: "CREATE INDEX swarm_notes_by_store ON swarm_memory_notes (store_id, note_id DESC)",
    },
];

// Include the owning table, not just constraint names, which are table-local.
// Full definitions distinguish e.g. cascading FKs and weaker CHECK expressions.
const CONSTRAINTS: [(&str, &str, &str); 17] = [
    ("swarm_history_sessions", "swarm_history_sessions_enrolled_at_check", "CHECK ((enrolled_at >= 0))"),
    ("swarm_history_sessions", "swarm_history_sessions_logical_id_fkey", "FOREIGN KEY (logical_id) REFERENCES swarm_sessions(logical_id) ON DELETE CASCADE"),
    ("swarm_history_sessions", "swarm_history_sessions_pkey", "PRIMARY KEY (store_id, logical_id)"),
    ("swarm_history_sessions", "swarm_history_sessions_store_id_check", "CHECK (starts_with(store_id, 'histstore_'::text))"),
    ("swarm_history_sessions", "swarm_history_sessions_store_id_fkey", "FOREIGN KEY (store_id) REFERENCES swarm_stores(store_id) ON DELETE CASCADE"),
    ("swarm_memory_notes", "swarm_memory_notes_check", "CHECK ((updated_at >= created_at))"),
    ("swarm_memory_notes", "swarm_memory_notes_created_at_check", "CHECK ((created_at >= 0))"),
    ("swarm_memory_notes", "swarm_memory_notes_note_id_check", "CHECK (starts_with(note_id, 'note_'::text))"),
    ("swarm_memory_notes", "swarm_memory_notes_pkey", "PRIMARY KEY (note_id)"),
    ("swarm_memory_notes", "swarm_memory_notes_revision_check", "CHECK ((revision >= 1))"),
    ("swarm_memory_notes", "swarm_memory_notes_store_id_check", "CHECK (starts_with(store_id, 'memstore_'::text))"),
    ("swarm_memory_notes", "swarm_memory_notes_store_id_fkey", "FOREIGN KEY (store_id) REFERENCES swarm_stores(store_id) ON DELETE CASCADE"),
    ("swarm_memory_notes", "swarm_memory_notes_store_id_path_key", "UNIQUE (store_id, path)"),
    ("swarm_stores", "swarm_stores_created_at_check", "CHECK ((created_at >= 0))"),
    ("swarm_stores", "swarm_stores_kind_check", "CHECK ((((kind = 'history'::text) AND starts_with(store_id, 'histstore_'::text)) OR ((kind = 'memory'::text) AND starts_with(store_id, 'memstore_'::text))))"),
    ("swarm_stores", "swarm_stores_metadata_check", "CHECK ((jsonb_typeof(metadata) = 'object'::text))"),
    ("swarm_stores", "swarm_stores_pkey", "PRIMARY KEY (store_id)"),
];

pub(super) async fn refuse_existing_names(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let mut names: Vec<_> = EXPECTED_COLUMNS.iter().map(|(table, _)| *table).collect();
    names.extend(INDEXES.iter().map(|index| index.name));
    names.extend(CONSTRAINTS.iter().map(|(_, name, _)| *name));
    let collision: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM pg_catalog.pg_class
             WHERE relnamespace = pg_catalog.current_schema()::regnamespace AND relname::text = ANY($1)
            UNION ALL
            SELECT 1 FROM pg_catalog.pg_constraint
             WHERE connamespace = pg_catalog.current_schema()::regnamespace AND conname::text = ANY($1)
        )",
    )
    .bind(names)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v6 names", error))?;
    if collision {
        return Err(SwarmStateError::Schema(
            "the existing schema already contains a reserved v6 store object".into(),
        ));
    }
    Ok(())
}

pub(super) async fn create(tx: &mut Transaction<'_, Postgres>) -> Result<(), SwarmStateError> {
    sqlx::raw_sql(DDL)
        .execute(&mut **tx)
        .await
        .map_err(|error| schema_failure("create v6 stores", error))?;
    Ok(())
}

/// The shared shape check already verifies required tables and column names.
/// Check their types, nullability and bytewise ordering as well.
pub(super) async fn verify_shape(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let tables: Vec<_> = EXPECTED_COLUMNS.iter().map(|(table, _)| *table).collect();
    let columns: Vec<(String, String, String, bool, bool, String)> = sqlx::query_as(
        "SELECT t.relname::text, a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod),
                a.attnotnull, a.atthasdef, COALESCE(c.collname::text, '')
         FROM pg_catalog.pg_attribute a
         JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
         LEFT JOIN pg_catalog.pg_collation c ON c.oid = a.attcollation
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname::text = ANY($1) AND a.attnum > 0 AND NOT a.attisdropped",
    )
    .bind(&tables)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v6 columns", error))?;
    for (table, name, ty, not_null, has_default, collation) in columns {
        let expected = match name.as_str() {
            "store_id" | "note_id" | "logical_id" | "path" => ("text", true, "C"),
            "kind" | "content" => ("text", true, "default"),
            "name" => ("text", false, "default"),
            "metadata" => ("jsonb", false, ""),
            "created_at" | "updated_at" | "enrolled_at" | "revision" => ("bigint", true, ""),
            _ => continue,
        };
        if has_default || (ty.as_str(), not_null, collation.as_str()) != expected {
            return Err(SwarmStateError::Schema(format!(
                "invalid v6 column: {table}.{name}"
            )));
        }
    }

    let definitions: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT t.relname::text, c.conname::text, pg_catalog.pg_get_constraintdef(c.oid, false)
         FROM pg_catalog.pg_constraint c
         JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname::text = ANY($1) AND c.contype IN ('c', 'p', 'f', 'u')
           AND c.convalidated AND NOT c.condeferrable",
    )
    .bind(tables)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v6 constraints", error))?;
    for (table, name, expected) in CONSTRAINTS {
        if !definitions
            .iter()
            .any(|(owner, key, actual)| owner == table && key == name && actual == expected)
        {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v6 constraint: {name}"
            )));
        }
    }
    if definitions.len() != CONSTRAINTS.len() {
        return Err(SwarmStateError::Schema("unexpected v6 constraint".into()));
    }
    Ok(())
}
