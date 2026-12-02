//! v4 session agent snapshot: two additive columns, one backfill and one index.
//!
//! Mirrors [`super::swarm_v3_schema`]: the DDL is one owned file, reserved names
//! are refused before it runs, and verification checks the catalog rather than
//! trusting the DDL text. A same-named weaker column, constraint or index is
//! rejected. The snapshot columns are mandatory; old rows are backfilled to the
//! root defaults before the NOT NULL constraints are added.

use std::collections::BTreeSet;

use sqlx::{Postgres, Transaction};

use super::{schema_failure, IndexSpec, SwarmStateError};

pub(super) const DDL: &str = include_str!("swarm_v4_schema.sql");

/// Columns appended to the already-verified `swarm_sessions` table.
pub(super) const EXPECTED_COLUMNS: [(&str, &[&str]); 1] =
    [("swarm_sessions", &["agent_id", "agent_json"])];

pub(super) const INDEX: IndexSpec = IndexSpec {
    name: "swarm_sessions_by_agent_id",
    table: "swarm_sessions",
    columns: "agent_id, logical_id",
    unique: false,
    partial: false,
    ddl: "CREATE INDEX swarm_sessions_by_agent_id ON swarm_sessions (agent_id, logical_id)",
};

/// Resolved root attributes written by the migration; pinned equal to
/// [`crate::domain::SessionAgentAttributes::default`] by a unit test.
#[cfg(test)]
pub(super) const BACKFILL_JSON: &str = "{\"name\":null,\
     \"reasoning\":{\"effort\":null,\"summary\":null},\
     \"text\":{\"format\":{\"type\":\"text\"},\"verbosity\":\"medium\"},\
     \"service_tier\":\"auto\",\
     \"multi_agent\":{\"enabled\":false,\"max_concurrent_subagents\":null},\
     \"compaction\":{\"async\":false},\
     \"experimental\":{\"time_awareness\":false}}";

pub(super) const AGENT_ID_CHECK: &str = "swarm_sessions_agent_id_v4_check";
pub(super) const AGENT_JSON_CHECK: &str = "swarm_sessions_agent_json_v4_check";

const AGENT_ID_CHECK_DEF: &str =
    "CHECK(((char_length(agent_id)>=1)AND(char_length(agent_id)<=64)))";
const AGENT_JSON_CHECK_DEF: &str = "CHECK(((jsonb_typeof(agent_json)='object'::text)\
AND(agent_json ?& ARRAY['name'::text,'reasoning'::text,'text'::text,'service_tier'::text,\
'multi_agent'::text,'compaction'::text,'experimental'::text])\
AND(jsonb_typeof((agent_json -> 'name'::text))=ANY(ARRAY['null'::text,'string'::text]))\
AND((agent_id<>'root'::text)OR(jsonb_typeof((agent_json -> 'name'::text))='null'::text))\
AND(jsonb_typeof((agent_json -> 'reasoning'::text))='object'::text)\
AND(jsonb_typeof((agent_json -> 'text'::text))='object'::text)\
AND(jsonb_typeof((agent_json -> 'service_tier'::text))='string'::text)\
AND(jsonb_typeof((agent_json -> 'multi_agent'::text))='object'::text)\
AND(jsonb_typeof((agent_json -> 'compaction'::text))='object'::text)\
AND(jsonb_typeof((agent_json -> 'experimental'::text))='object'::text)))";

/// Ignore whitespace outside SQL string literals. Literal content is
/// significant: without this, `'root'` and `'r oot'` would normalize alike and
/// a drifted CHECK could pass verification. A doubled quote (`''`) is an
/// escaped quote, not the end of the literal.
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

/// Refuse a partially hand-added v4 object instead of adopting it.
pub(super) async fn refuse_existing_names(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let collision: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM pg_catalog.pg_class c
             WHERE c.relnamespace = pg_catalog.current_schema()::regnamespace
               AND c.relname::text = $1
            UNION ALL
            SELECT 1 FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
             WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
               AND t.relname = 'swarm_sessions'
               AND a.attname IN ('agent_id', 'agent_json')
               AND a.attnum > 0 AND NOT a.attisdropped
            UNION ALL
            SELECT 1 FROM pg_catalog.pg_constraint c
             WHERE c.connamespace = pg_catalog.current_schema()::regnamespace
               AND c.conname IN ($2, $3)
        )",
    )
    .bind(INDEX.name)
    .bind(AGENT_ID_CHECK)
    .bind(AGENT_JSON_CHECK)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v4 names", error))?;
    if collision {
        return Err(SwarmStateError::Schema(
            "the existing schema already contains a reserved v4 session agent object".into(),
        ));
    }
    Ok(())
}

pub(super) async fn create(tx: &mut Transaction<'_, Postgres>) -> Result<(), SwarmStateError> {
    sqlx::raw_sql(DDL)
        .execute(&mut **tx)
        .await
        .map_err(|error| schema_failure("create v4 session agent snapshot", error))?;
    Ok(())
}

/// v4 `pg_attribute` shape: `agent_id` is `TEXT COLLATE "C"`, `agent_json` is
/// `JSONB`, both NOT NULL without a default.
pub(super) async fn verify_columns(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let rows = sqlx::query(
        "SELECT a.attname::text,
                a.atttypid = 'text'::regtype AS is_text,
                a.atttypid = 'jsonb'::regtype AS is_jsonb,
                a.attnotnull,
                a.atthasdef,
                COALESCE(c.collname, '') AS collation
         FROM pg_catalog.pg_attribute a
         JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
         LEFT JOIN pg_catalog.pg_collation c ON c.oid = a.attcollation
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname = 'swarm_sessions'
           AND a.attname IN ('agent_id', 'agent_json')
           AND a.attnum > 0 AND NOT a.attisdropped",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v4 columns", error))?;
    let mut seen = BTreeSet::new();
    for row in &rows {
        use sqlx::Row as _;
        let name: String = row
            .try_get("attname")
            .map_err(|error| SwarmStateError::Schema(format!("v4 column name: {error}")))?;
        let is_text: bool = row
            .try_get("is_text")
            .map_err(|error| SwarmStateError::Schema(format!("v4 column type: {error}")))?;
        let is_jsonb: bool = row
            .try_get("is_jsonb")
            .map_err(|error| SwarmStateError::Schema(format!("v4 column type: {error}")))?;
        let not_null: bool = row
            .try_get("attnotnull")
            .map_err(|error| SwarmStateError::Schema(format!("v4 column nullability: {error}")))?;
        let has_default: bool = row
            .try_get("atthasdef")
            .map_err(|error| SwarmStateError::Schema(format!("v4 column default: {error}")))?;
        let collation: String = row
            .try_get("collation")
            .map_err(|error| SwarmStateError::Schema(format!("v4 column collation: {error}")))?;
        let correct = match name.as_str() {
            "agent_id" => is_text && not_null && !has_default && collation == "C",
            "agent_json" => is_jsonb && not_null && !has_default && collation.is_empty(),
            _ => false,
        };
        if !correct {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v4 column: swarm_sessions.{name}"
            )));
        }
        seen.insert(name);
    }
    if seen.len() != 2 {
        return Err(SwarmStateError::Schema(
            "missing or invalid v4 columns on swarm_sessions".into(),
        ));
    }
    Ok(())
}

/// The two named CHECK constraints must exist, be validated and have exactly
/// the owned definition (whitespace-insensitive, so only shape drift matters).
pub(super) async fn verify_constraints(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let definitions: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.conname::text, pg_catalog.pg_get_constraintdef(c.oid, false)
         FROM pg_catalog.pg_constraint c
         JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname = 'swarm_sessions'
           AND c.contype = 'c' AND c.convalidated AND NOT c.condeferrable
           AND c.conname IN ($1, $2)",
    )
    .bind(AGENT_ID_CHECK)
    .bind(AGENT_JSON_CHECK)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v4 constraints", error))?;
    let actual: BTreeSet<(String, String)> = definitions
        .into_iter()
        .map(|(name, definition)| (name, compact(&definition)))
        .collect();
    let expected = BTreeSet::from([
        (AGENT_ID_CHECK.to_owned(), compact(AGENT_ID_CHECK_DEF)),
        (AGENT_JSON_CHECK.to_owned(), compact(AGENT_JSON_CHECK_DEF)),
    ]);
    if actual != expected {
        return Err(SwarmStateError::Schema(
            "missing or invalid v4 constraint on swarm_sessions".into(),
        ));
    }
    Ok(())
}

/// The v4 index must have exactly the two key columns, no INCLUDE, expression,
/// opclass or non-default ordering. Column order and btree/uniqueness/partiality
/// are checked by [`super::schema`]'s registered [`IndexSpec`]; the `USING` part
/// of the catalog definition pins the remaining shape without depending on
/// schema qualification.
pub(super) async fn verify_index(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    use sqlx::Row as _;
    let shape = sqlx::query(
        "SELECT pg_catalog.split_part(pg_catalog.pg_get_indexdef(idx.oid), ' USING ', 2)
                AS using_part,
                i.indnkeyatts, i.indnatts
         FROM pg_catalog.pg_index i
         JOIN pg_catalog.pg_class idx ON idx.oid = i.indexrelid
         WHERE idx.relnamespace = pg_catalog.current_schema()::regnamespace
           AND idx.relname = $1",
    )
    .bind(INDEX.name)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v4 index", error))?;
    let Some(shape) = shape else {
        return Err(SwarmStateError::Schema(format!(
            "missing or invalid index: {}",
            INDEX.name
        )));
    };
    let using_part: String = shape
        .try_get("using_part")
        .map_err(|error| SwarmStateError::Schema(format!("v4 index definition: {error}")))?;
    let key_count: i16 = shape
        .try_get("indnkeyatts")
        .map_err(|error| SwarmStateError::Schema(format!("v4 index keys: {error}")))?;
    let total_attributes: i16 = shape
        .try_get("indnatts")
        .map_err(|error| SwarmStateError::Schema(format!("v4 index attributes: {error}")))?;
    if key_count != 2
        || total_attributes != 2
        || compact(&using_part) != compact("btree (agent_id, logical_id)")
    {
        return Err(SwarmStateError::Schema(format!(
            "missing or invalid index: {}",
            INDEX.name
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::compact;

    #[test]
    fn compact_ignores_whitespace_only_outside_string_literals() {
        assert_eq!(
            compact("CHECK ((agent_id <> 'root'::text))"),
            compact("CHECK((agent_id<>'root'::text))")
        );
        assert_eq!(
            compact("CHECK (name = 'a b')"),
            compact("CHECK(name='a b')")
        );
        // Whitespace inside a literal is data: the drifted CHECK must differ.
        assert_ne!(compact("'root'"), compact("'r oot'"));
        assert_ne!(compact("CHECK (name = 'a b')"), compact("CHECK(name='ab')"));
    }

    #[test]
    fn compact_treats_a_doubled_quote_as_an_escape() {
        assert_eq!(compact("CHECK (x = 'it''s')"), compact("CHECK(x='it''s')"));
        assert_ne!(compact("CHECK (x = 'it''s')"), compact("CHECK(x='its')"));
    }
}
