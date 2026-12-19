//! v5 session artifacts: one additive table and three indexes.
//!
//! Mirrors [`super::swarm_v4_schema`]: the DDL is one owned file, reserved names
//! are refused before it runs, and verification checks the catalog rather than
//! trusting the DDL text. A same-named weaker column, constraint or index is
//! rejected. The table stores only artifact identity and metadata; the blob
//! size, content type and ETag stay in the blob store and are read live.

use std::collections::BTreeSet;

use sqlx::{Postgres, Row, Transaction};

use super::{schema_failure, IndexSpec, SwarmStateError};

pub(super) const DDL: &str = include_str!("swarm_v5_schema.sql");

/// Columns appended as the new `swarm_artifacts` table.
pub(super) const EXPECTED_COLUMNS: [(&str, &[&str]); 1] = [(
    "swarm_artifacts",
    &[
        "artifact_id",
        "logical_id",
        "name",
        "sha256",
        "metadata_json",
        "source",
        "created_at",
        "expires_at",
        "idempotency_key",
    ],
)];

/// Index order matches [`super::schema::verify_indexes`] registration.
pub(super) const INDEXES: [IndexSpec; 3] = [
    IndexSpec {
        name: "swarm_artifacts_by_session",
        table: "swarm_artifacts",
        columns: "logical_id, created_at DESC, artifact_id DESC",
        unique: false,
        partial: false,
        ddl: "CREATE INDEX swarm_artifacts_by_session \
              ON swarm_artifacts (logical_id, created_at DESC, artifact_id DESC)",
    },
    IndexSpec {
        name: "swarm_artifacts_by_idempotency",
        table: "swarm_artifacts",
        columns: "logical_id, idempotency_key",
        unique: true,
        partial: true,
        ddl: "CREATE UNIQUE INDEX swarm_artifacts_by_idempotency \
              ON swarm_artifacts (logical_id, idempotency_key) \
              WHERE idempotency_key IS NOT NULL",
    },
    IndexSpec {
        name: "swarm_artifacts_by_sha256",
        table: "swarm_artifacts",
        columns: "sha256",
        unique: false,
        partial: false,
        ddl: "CREATE INDEX swarm_artifacts_by_sha256 ON swarm_artifacts (sha256)",
    },
];

const CHECK_CONSTRAINTS: [(&str, &[&str]); 7] = [
    (
        "swarm_artifacts_name_check",
        &["octet_length(name) >= 1", "octet_length(name) <= 255"],
    ),
    (
        "swarm_artifacts_sha256_check",
        &["sha256 ~ '^[0-9a-f]{64}$'"],
    ),
    (
        "swarm_artifacts_metadata_json_check",
        &["jsonb_typeof(metadata_json) = 'object'"],
    ),
    (
        "swarm_artifacts_source_check",
        &["char_length(source) >= 1", "char_length(source) <= 64"],
    ),
    ("swarm_artifacts_created_at_check", &["created_at >= 0"]),
    // `expires_at` compares with `created_at`, so PostgreSQL promotes this
    // column CHECK to a table constraint named `<table>_check`.
    (
        "swarm_artifacts_check",
        &["expires_at IS NULL", "expires_at >= created_at"],
    ),
    (
        "swarm_artifacts_idempotency_key_check",
        &[
            "idempotency_key IS NULL",
            "char_length(idempotency_key) >= 1",
            "char_length(idempotency_key) <= 128",
        ],
    ),
];

/// Ignore whitespace outside SQL string literals. Literal content is
/// significant: without this, `'a b'` and `'ab'` would normalize alike.
fn compact(text: &str) -> String {
    let mut compacted = String::with_capacity(text.len());
    let mut in_literal = false;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\'' {
            if in_literal && characters.peek() == Some(&'\'') {
                compacted.push('\'');
                compacted.push(characters.next().expect("peeked quote"));
                continue;
            }
            in_literal = !in_literal;
            compacted.push(character);
            continue;
        }
        if in_literal || !character.is_whitespace() {
            compacted.push(character);
        }
    }
    compacted
}

/// Refuse a partially hand-added v5 object instead of adopting it.
pub(super) async fn refuse_existing_names(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let collision: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM pg_catalog.pg_class c
             WHERE c.relnamespace = pg_catalog.current_schema()::regnamespace
               AND c.relname IN ($1, $2, $3, $4)
            UNION ALL
            SELECT 1 FROM pg_catalog.pg_constraint c
             WHERE c.connamespace = pg_catalog.current_schema()::regnamespace
               AND c.conname IN (
                   'swarm_artifacts_pkey', 'swarm_artifacts_logical_id_fkey',
                   'swarm_artifacts_name_check', 'swarm_artifacts_sha256_check',
                   'swarm_artifacts_metadata_json_check', 'swarm_artifacts_source_check',
                   'swarm_artifacts_created_at_check', 'swarm_artifacts_check',
                   'swarm_artifacts_idempotency_key_check'
               )
        )",
    )
    .bind("swarm_artifacts")
    .bind(INDEXES[0].name)
    .bind(INDEXES[1].name)
    .bind(INDEXES[2].name)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 names", error))?;
    if collision {
        return Err(SwarmStateError::Schema(
            "the existing schema already contains a reserved v5 artifacts object".into(),
        ));
    }
    Ok(())
}

pub(super) async fn create(tx: &mut Transaction<'_, Postgres>) -> Result<(), SwarmStateError> {
    sqlx::raw_sql(DDL)
        .execute(&mut **tx)
        .await
        .map_err(|error| schema_failure("create v5 session artifacts", error))?;
    Ok(())
}

/// v5 `pg_attribute` shape: types, nullability, collation and default.
pub(super) async fn verify_columns(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let rows = sqlx::query(
        "SELECT a.attname::text,
                a.atttypid = 'text'::regtype AS is_text,
                a.atttypid = 'jsonb'::regtype AS is_jsonb,
                a.atttypid = 'int8'::regtype AS is_bigint,
                a.attnotnull,
                a.atthasdef,
                COALESCE(c.collname, '') AS collation
         FROM pg_catalog.pg_attribute a
         JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
         LEFT JOIN pg_catalog.pg_collation c ON c.oid = a.attcollation
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname = 'swarm_artifacts'
           AND a.attnum > 0 AND NOT a.attisdropped",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 columns", error))?;
    let mut seen = BTreeSet::new();
    for row in &rows {
        let name: String = row
            .try_get("attname")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column name: {error}")))?;
        let is_text: bool = row
            .try_get("is_text")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column type: {error}")))?;
        let is_jsonb: bool = row
            .try_get("is_jsonb")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column type: {error}")))?;
        let is_bigint: bool = row
            .try_get("is_bigint")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column type: {error}")))?;
        let not_null: bool = row
            .try_get("attnotnull")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column nullability: {error}")))?;
        let has_default: bool = row
            .try_get("atthasdef")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column default: {error}")))?;
        let collation: String = row
            .try_get("collation")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column collation: {error}")))?;
        let correct = match name.as_str() {
            "artifact_id" => is_text && not_null && !has_default && collation == "C",
            // Unqualified TEXT columns report the catalog's `default` collation
            // (attcollation = 100), while non-collatable jsonb/int8 columns
            // report none.
            "logical_id" | "name" | "sha256" | "source" => {
                is_text && not_null && !has_default && collation == "default"
            }
            "metadata_json" => is_jsonb && not_null && has_default && collation.is_empty(),
            "created_at" => is_bigint && not_null && !has_default && collation.is_empty(),
            "expires_at" => is_bigint && !not_null && !has_default && collation.is_empty(),
            "idempotency_key" => is_text && !not_null && !has_default && collation == "default",
            _ => false,
        };
        if !correct {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v5 column: swarm_artifacts.{name}"
            )));
        }
        seen.insert(name);
    }
    if seen.len() != 9 {
        return Err(SwarmStateError::Schema(
            "missing or invalid v5 columns on swarm_artifacts".into(),
        ));
    }
    Ok(())
}

/// Primary key, foreign key with cascade and the seven named CHECK constraints.
pub(super) async fn verify_constraints(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let primary: Vec<String> = sqlx::query_scalar(
        "SELECT a.attname::text
         FROM pg_catalog.pg_constraint c
         JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
         JOIN pg_catalog.pg_attribute a
           ON a.attrelid = t.oid AND a.attnum = ANY(c.conkey)
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname = 'swarm_artifacts'
           AND c.contype = 'p' AND c.convalidated AND NOT c.condeferrable",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 primary key", error))?;
    if primary != ["artifact_id"] {
        return Err(SwarmStateError::Schema(
            "missing or invalid v5 primary key on swarm_artifacts".into(),
        ));
    }

    let foreign: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT a.attname::text,
                ref.relname::text,
                pg_catalog.pg_get_constraintdef(c.oid, false),
                c.confdeltype::text
         FROM pg_catalog.pg_constraint c
         JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
         JOIN pg_catalog.pg_class ref ON ref.oid = c.confrelid
         JOIN pg_catalog.pg_attribute a
           ON a.attrelid = t.oid AND a.attnum = ANY(c.conkey)
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname = 'swarm_artifacts'
           AND c.contype = 'f' AND c.convalidated AND NOT c.condeferrable",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 foreign key", error))?;
    let Some((column, target, definition, delete_action)) = foreign else {
        return Err(SwarmStateError::Schema(
            "missing or invalid v5 foreign key on swarm_artifacts".into(),
        ));
    };
    let definition = compact(&definition);
    if column != "logical_id"
        || target != "swarm_sessions"
        || delete_action != "c"
        || !definition.contains(&compact("REFERENCES swarm_sessions(logical_id)"))
        || !definition.contains(&compact("ON DELETE CASCADE"))
    {
        return Err(SwarmStateError::Schema(
            "missing or invalid v5 foreign key on swarm_artifacts".into(),
        ));
    }

    let definitions: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.conname::text, pg_catalog.pg_get_constraintdef(c.oid, false)
         FROM pg_catalog.pg_constraint c
         JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname = 'swarm_artifacts'
           AND c.contype = 'c' AND c.convalidated AND NOT c.condeferrable",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 constraints", error))?;
    let actual: Vec<(String, String)> = definitions
        .into_iter()
        .map(|(name, definition)| (name, compact(&definition)))
        .collect();
    if actual.len() != CHECK_CONSTRAINTS.len() {
        return Err(SwarmStateError::Schema(
            "missing or invalid v5 constraints on swarm_artifacts".into(),
        ));
    }
    for (name, fragments) in CHECK_CONSTRAINTS {
        let Some((_, definition)) = actual.iter().find(|(found, _)| found == name) else {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v5 constraint: {name}"
            )));
        };
        if !fragments
            .iter()
            .all(|fragment| definition.contains(&compact(fragment)))
        {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v5 constraint: {name}"
            )));
        }
    }
    Ok(())
}

/// The partial unique index must carry exactly the idempotency predicate; the
/// other index shapes are registered as [`IndexSpec`] values in `schema.rs`.
pub(super) async fn verify_indexes(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let predicate: Option<String> = sqlx::query_scalar(
        "SELECT pg_catalog.pg_get_expr(i.indpred, i.indrelid)
         FROM pg_catalog.pg_index i
         JOIN pg_catalog.pg_class idx ON idx.oid = i.indexrelid
         WHERE idx.relnamespace = pg_catalog.current_schema()::regnamespace
           AND idx.relname = 'swarm_artifacts_by_idempotency'",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 index", error))?;
    let Some(predicate) = predicate else {
        return Err(SwarmStateError::Schema(
            "missing or invalid index: swarm_artifacts_by_idempotency".into(),
        ));
    };
    if compact(&predicate) != compact("(idempotency_key IS NOT NULL)") {
        return Err(SwarmStateError::Schema(
            "missing or invalid index: swarm_artifacts_by_idempotency".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::compact;

    #[test]
    fn compact_ignores_whitespace_outside_literals() {
        assert_eq!(
            compact("CHECK ((octet_length(name) >= 1))"),
            compact("CHECK((octet_length(name)>=1))")
        );
        assert_ne!(compact("'a b'"), compact("'ab'"));
    }
}
