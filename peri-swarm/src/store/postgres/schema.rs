//! Owned schema, version metadata and the fail-closed initializer.
//!
//! `swarm_meta` is a single-row identity table. It records the logical schema
//! version, the storage engine (`postgres`) and the contract
//! (`peri.swarm.postgres/v1`). A database is only initialized when it carries
//! **no relation at all**; anything else without this build's `swarm_meta` is
//! refused, so a misdirected DSN can never adopt the Peri session store.
//!
//! Every future schema change must bump [`SWARM_STATE_SCHEMA_VERSION`], run its
//! additive migration and update the version row **in the same transaction that
//! holds the advisory lock**. 未知版本拒绝启动，不支持降级；迁移只更新原身份行的版本号。

use std::collections::{BTreeMap, BTreeSet};

use sqlx::postgres::Postgres;
use sqlx::Row;

use super::budget::classify;
use super::SwarmStateError;
use crate::store::StoreError;

/// Logical schema version recorded in `swarm_meta.version`.
///
/// Bump only together with an explicit, additive migration.
pub const SWARM_STATE_SCHEMA_VERSION: i64 = 5;
const V4_SCHEMA_VERSION: i64 = 4;
const V3_SCHEMA_VERSION: i64 = 3;
const V2_SCHEMA_VERSION: i64 = 2;
const LEGACY_SCHEMA_VERSION: i64 = 1;

#[path = "swarm_v3_schema.rs"]
mod swarm_v3_schema;
#[path = "swarm_v4_schema.rs"]
mod swarm_v4_schema;
#[path = "swarm_v5_schema.rs"]
mod swarm_v5_schema;
#[path = "vault_schema.rs"]
mod vault_schema;

/// One shape generation the initializer can verify.
///
/// Every version **up to** the epoch is authoritative: V2 requires the v1 and
/// Vault objects, V3 additionally requires the Agents objects, V4 additionally
/// requires the session agent snapshot columns and constraint, V5 additionally
/// requires template object metadata, environment applications and the
/// automation template reference.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum SchemaEpoch {
    V1,
    V2,
    V3,
    V4,
    V5,
}

/// One index this build owns.
///
/// Verification compares catalog facts (`indisvalid`, parent table, key
/// columns, uniqueness and partiality); `ddl` only runs when repair is allowed.
pub(super) struct IndexSpec {
    pub(super) name: &'static str,
    pub(super) table: &'static str,
    pub(super) columns: &'static str,
    pub(super) unique: bool,
    pub(super) partial: bool,
    pub(super) ddl: &'static str,
}

/// Storage engine recorded in `swarm_meta.engine`. A PostgreSQL database can
/// never be a Loom/SQLite database, so this makes a hand-copied file obvious.
pub(super) const SWARM_STATE_ENGINE: &str = "postgres";

/// Contract recorded in `swarm_meta.contract`.
pub(super) const SWARM_STATE_CONTRACT: &str = "peri.swarm.postgres/v1";

/// Serializes initialization between replicas of one schema. The first key
/// differs from the session store's (`1346720329`), so the two initializers
/// never block each other.
pub(super) const LOCK_SCHEMA_SQL: &str = "SELECT pg_catalog.pg_advisory_xact_lock(1346720330, \
     pg_catalog.hashtext(pg_catalog.current_schema()))";
pub(super) const LOCK_VAULTS_SHARED_SQL: &str =
    "SELECT pg_catalog.pg_advisory_xact_lock_shared(1346720330, \
     pg_catalog.hashtext(pg_catalog.current_schema()))";

/// Every relation in the schema this connection writes to. Any relation means
/// the database already has an owner; only a relation-free schema may be
/// initialized.
const RELATIONS_SQL: &str = "SELECT c.relname::text FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = current_schema() AND c.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
    ORDER BY c.relname";

/// Tables (not views/sequences) of the schema: the shape check's input.
const TABLES_SQL: &str = "SELECT c.relname::text FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = current_schema() AND c.relkind IN ('r', 'p')
    ORDER BY c.relname";

const COLUMNS_SQL: &str = "SELECT table_name::text, column_name::text
    FROM information_schema.columns
    WHERE table_schema = current_schema() ORDER BY table_name, ordinal_position";

const SELECT_META_SQL: &str = "SELECT singleton, version, engine, contract FROM swarm_meta";

const PIN_VERSION_SQL: &str =
    "INSERT INTO swarm_meta (singleton, version, engine, contract, created_at)
    VALUES (0, $1, $2, $3, $4)";

const CREATE_META_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS swarm_meta (
    singleton  SMALLINT PRIMARY KEY CHECK (singleton = 0),
    version    BIGINT NOT NULL,
    engine     TEXT   NOT NULL,
    contract   TEXT   NOT NULL,
    created_at TEXT   NOT NULL
)";

const CREATE_TABLE_SQL: [&str; 5] = [
    "CREATE TABLE IF NOT EXISTS swarm_sessions (
        logical_id       TEXT PRIMARY KEY,
        root_session_id  TEXT NOT NULL UNIQUE,
        actor_key        TEXT NOT NULL,
        cwd              TEXT NOT NULL,
        state            TEXT NOT NULL,
        model            TEXT,
        instructions     TEXT,
        mcp_json         TEXT,
        environment_json TEXT NOT NULL,
        metadata_json    TEXT,
        prompt_cache_options_json TEXT,
        created_at       TEXT NOT NULL,
        last_activity_at TEXT NOT NULL,
        last_item_seq    BIGINT NOT NULL DEFAULT 0
    )",
    "CREATE TABLE IF NOT EXISTS swarm_items (
        logical_id   TEXT NOT NULL,
        seq          BIGINT NOT NULL,
        item_id      TEXT NOT NULL,
        kind         TEXT NOT NULL,
        source       TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        created_at   TEXT NOT NULL,
        truncated    BOOLEAN NOT NULL DEFAULT FALSE,
        PRIMARY KEY (logical_id, seq)
    )",
    "CREATE TABLE IF NOT EXISTS swarm_inputs (
        logical_id   TEXT NOT NULL,
        input_id     TEXT NOT NULL,
        fingerprint  TEXT NOT NULL,
        state        TEXT NOT NULL,
        created_at   TEXT NOT NULL,
        PRIMARY KEY (logical_id, input_id)
    )",
    "CREATE TABLE IF NOT EXISTS swarm_bindings (
        logical_env_id   TEXT PRIMARY KEY,
        logical_id       TEXT NOT NULL,
        sandbox_id       TEXT NOT NULL,
        workspace_path   TEXT NOT NULL,
        sandbox_root     TEXT NOT NULL,
        settings_profile TEXT,
        token_file       TEXT,
        last_run_id      TEXT,
        last_used_at     TEXT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS swarm_turns (
        logical_id   TEXT NOT NULL,
        turn_id      TEXT NOT NULL,
        status       TEXT NOT NULL,
        created_at   BIGINT NOT NULL,
        started_at   BIGINT,
        completed_at BIGINT,
        error_json   TEXT,
        usage_json   TEXT,
        subagent_id  TEXT,
        PRIMARY KEY (logical_id, turn_id)
    )",
];

/// Plain index: `item_id` may repeat across an item's historical delta/complete
/// rows (new data writes one row per item), and several rows may share an id
/// only for pre-granularity history.
const CREATE_INDEX_SQL: [&str; 2] = [
    "CREATE INDEX IF NOT EXISTS swarm_items_by_id ON swarm_items (logical_id, item_id)",
    "CREATE INDEX IF NOT EXISTS swarm_turns_by_created ON swarm_turns (logical_id, created_at, turn_id)",
];

/// Columns this build reads and writes. Subset semantics: an additive column
/// from a later build is tolerated, a missing one is not.
const EXPECTED_V1_COLUMNS: [(&str, &[&str]); 6] = [
    (
        "swarm_meta",
        &["singleton", "version", "engine", "contract", "created_at"],
    ),
    (
        "swarm_sessions",
        &[
            "logical_id",
            "root_session_id",
            "actor_key",
            "cwd",
            "state",
            "model",
            "instructions",
            "mcp_json",
            "environment_json",
            "metadata_json",
            "prompt_cache_options_json",
            "created_at",
            "last_activity_at",
            "last_item_seq",
        ],
    ),
    (
        "swarm_items",
        &[
            "logical_id",
            "seq",
            "item_id",
            "kind",
            "source",
            "payload_json",
            "created_at",
            "truncated",
        ],
    ),
    (
        "swarm_inputs",
        &[
            "logical_id",
            "input_id",
            "fingerprint",
            "state",
            "created_at",
        ],
    ),
    (
        "swarm_bindings",
        &[
            "logical_env_id",
            "logical_id",
            "sandbox_id",
            "workspace_path",
            "sandbox_root",
            "settings_profile",
            "token_file",
            "last_run_id",
            "last_used_at",
        ],
    ),
    (
        "swarm_turns",
        &[
            "logical_id",
            "turn_id",
            "status",
            "created_at",
            "started_at",
            "completed_at",
            "error_json",
            "usage_json",
            "subagent_id",
        ],
    ),
];

use swarm_v3_schema::EXPECTED_COLUMNS as V3_EXPECTED_COLUMNS;
use swarm_v4_schema::EXPECTED_COLUMNS as V4_EXPECTED_COLUMNS;
use swarm_v5_schema::EXPECTED_COLUMNS as V5_EXPECTED_COLUMNS;
use vault_schema::EXPECTED_COLUMNS as VAULT_EXPECTED_COLUMNS;

/// Version identity read back from `swarm_meta`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MetaRow {
    pub(super) version: i64,
    pub(super) engine: String,
    pub(super) contract: String,
}

/// Verify (and, for a relation-free schema, create) the owned schema.
///
/// Order matters: the advisory lock is taken **before** the catalog read, so two
/// replicas opening the same empty database cannot both decide to initialize
/// it. An existing `swarm_meta` is validated before any DDL runs, so a database
/// written by a newer build is rejected without being touched.
///
/// Recovery is deliberately asymmetric: a missing **authoritative** table is a
/// data-loss signal and fails closed (an empty `swarm_inputs` would silently
/// drop every idempotency receipt), while derived objects (indexes) are
/// re-created. `CREATE TABLE IF NOT EXISTS` therefore only runs on a fresh
/// database.
pub(super) async fn ensure_schema(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    sqlx::query(LOCK_SCHEMA_SQL)
        .execute(&mut **transaction)
        .await
        .map_err(|error| schema_failure("lock schema", error))?;
    let relations = relation_names(transaction, RELATIONS_SQL).await?;
    if relations.iter().any(|name| name == "swarm_meta") {
        let meta = read_meta(transaction).await?;
        require_supported_meta(&meta)?;
        match meta.version {
            LEGACY_SCHEMA_VERSION => {
                verify_shape(transaction, SchemaEpoch::V1).await?;
                vault_schema::refuse_existing_names(transaction).await?;
                vault_schema::create(transaction).await?;
                verify_shape(transaction, SchemaEpoch::V2).await?;
                verify_indexes(transaction, SchemaEpoch::V2, true).await?;
                swarm_v3_schema::refuse_existing_names(transaction).await?;
                swarm_v3_schema::create(transaction).await?;
                verify_shape(transaction, SchemaEpoch::V3).await?;
                verify_indexes(transaction, SchemaEpoch::V3, true).await?;
                migrate_to_v4(transaction).await?;
                migrate_to_v5(transaction).await?;
                migrate_version(transaction, LEGACY_SCHEMA_VERSION).await
            }
            V2_SCHEMA_VERSION => {
                verify_shape(transaction, SchemaEpoch::V2).await?;
                verify_indexes(transaction, SchemaEpoch::V2, true).await?;
                swarm_v3_schema::refuse_existing_names(transaction).await?;
                swarm_v3_schema::create(transaction).await?;
                verify_shape(transaction, SchemaEpoch::V3).await?;
                verify_indexes(transaction, SchemaEpoch::V3, true).await?;
                migrate_to_v4(transaction).await?;
                migrate_to_v5(transaction).await?;
                migrate_version(transaction, V2_SCHEMA_VERSION).await
            }
            V3_SCHEMA_VERSION => {
                verify_shape(transaction, SchemaEpoch::V3).await?;
                verify_indexes(transaction, SchemaEpoch::V3, true).await?;
                migrate_to_v4(transaction).await?;
                migrate_to_v5(transaction).await?;
                migrate_version(transaction, V3_SCHEMA_VERSION).await
            }
            V4_SCHEMA_VERSION => {
                verify_shape(transaction, SchemaEpoch::V4).await?;
                verify_indexes(transaction, SchemaEpoch::V4, true).await?;
                migrate_to_v5(transaction).await?;
                migrate_version(transaction, V4_SCHEMA_VERSION).await
            }
            _ => {
                verify_shape(transaction, SchemaEpoch::V5).await?;
                verify_indexes(transaction, SchemaEpoch::V5, true).await
            }
        }
    } else if !relations.is_empty() {
        Err(adopt_refusal(&relations))
    } else {
        create_v1_schema(transaction).await?;
        vault_schema::create(transaction).await?;
        swarm_v3_schema::create(transaction).await?;
        swarm_v4_schema::create(transaction).await?;
        swarm_v5_schema::create(transaction).await?;
        verify_shape(transaction, SchemaEpoch::V5).await?;
        verify_indexes(transaction, SchemaEpoch::V5, false).await?;
        pin_version(transaction).await
    }
}

/// Add the v4 snapshot columns to an already-verified v3 schema and verify the
/// new shape before the caller advances the version row in the same transaction.
async fn migrate_to_v4(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    swarm_v4_schema::refuse_existing_names(transaction).await?;
    swarm_v4_schema::create(transaction).await?;
    verify_shape(transaction, SchemaEpoch::V4).await?;
    verify_indexes(transaction, SchemaEpoch::V4, false).await
}

/// Add the v5 template/application objects to an already-verified v4 schema.
/// The caller advances the version row to 5 once, in the same transaction.
async fn migrate_to_v5(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    swarm_v5_schema::refuse_existing_names(transaction).await?;
    swarm_v5_schema::create(transaction).await?;
    verify_shape(transaction, SchemaEpoch::V5).await?;
    verify_indexes(transaction, SchemaEpoch::V5, false).await
}

/// 已持有同一个 schema/维护锁；只核验，不在恢复或重封路径上执行 DDL。
pub(super) async fn require_current_schema(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let meta = read_meta(transaction).await?;
    require_supported_meta(&meta)?;
    if meta.version != SWARM_STATE_SCHEMA_VERSION {
        return Err(SwarmStateError::SchemaVersion {
            found: meta.version,
            expected: SWARM_STATE_SCHEMA_VERSION,
        });
    }
    verify_shape(transaction, SchemaEpoch::V5).await?;
    verify_indexes(transaction, SchemaEpoch::V5, false).await
}

pub(super) async fn verify_after_commit_error(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let meta = read_meta(transaction).await?;
    require_supported_meta(&meta)?;
    if meta.version == SWARM_STATE_SCHEMA_VERSION {
        return require_current_schema(transaction).await;
    }
    if meta.version == V4_SCHEMA_VERSION {
        verify_shape(transaction, SchemaEpoch::V4).await?;
        verify_indexes(transaction, SchemaEpoch::V4, false).await?;
        swarm_v5_schema::refuse_existing_names(transaction).await?;
        return Err(SwarmStateError::Schema(
            "schema advance did not commit; intact v4 found, restart to retry".into(),
        ));
    }
    if meta.version == V3_SCHEMA_VERSION {
        verify_shape(transaction, SchemaEpoch::V3).await?;
        verify_indexes(transaction, SchemaEpoch::V3, false).await?;
        swarm_v4_schema::refuse_existing_names(transaction).await?;
        swarm_v5_schema::refuse_existing_names(transaction).await?;
        return Err(SwarmStateError::Schema(
            "schema advance did not commit; intact v3 found, restart to retry".into(),
        ));
    }
    if meta.version == V2_SCHEMA_VERSION {
        verify_shape(transaction, SchemaEpoch::V2).await?;
        verify_indexes(transaction, SchemaEpoch::V2, false).await?;
        swarm_v3_schema::refuse_existing_names(transaction).await?;
        swarm_v4_schema::refuse_existing_names(transaction).await?;
        swarm_v5_schema::refuse_existing_names(transaction).await?;
        return Err(SwarmStateError::Schema(
            "schema advance did not commit; intact v2 found, restart to retry".into(),
        ));
    }
    verify_shape(transaction, SchemaEpoch::V1).await?;
    vault_schema::refuse_existing_names(transaction).await?;
    verify_indexes(transaction, SchemaEpoch::V1, false).await?;
    swarm_v3_schema::refuse_existing_names(transaction).await?;
    swarm_v4_schema::refuse_existing_names(transaction).await?;
    swarm_v5_schema::refuse_existing_names(transaction).await?;
    Err(SwarmStateError::Schema(
        "schema advance did not commit; intact v1 found, restart to retry".into(),
    ))
}

/// Fail closed on any identity this build does not own.
fn require_supported_meta(meta: &MetaRow) -> Result<(), SwarmStateError> {
    if meta.engine != SWARM_STATE_ENGINE || meta.contract != SWARM_STATE_CONTRACT {
        return Err(SwarmStateError::Schema(format!(
            "swarm_meta records engine={:?} contract={:?}; this build owns engine={:?} \
             contract={:?}. Point PERI_SWARM_STATE_STORE at the database this build created, or \
             restore it from a backup",
            meta.engine, meta.contract, SWARM_STATE_ENGINE, SWARM_STATE_CONTRACT
        )));
    }
    if !matches!(
        meta.version,
        LEGACY_SCHEMA_VERSION
            | V2_SCHEMA_VERSION
            | V3_SCHEMA_VERSION
            | V4_SCHEMA_VERSION
            | SWARM_STATE_SCHEMA_VERSION
    ) {
        return Err(SwarmStateError::SchemaVersion {
            found: meta.version,
            expected: SWARM_STATE_SCHEMA_VERSION,
        });
    }
    Ok(())
}

/// A schema that already has content is never treated as a fresh database.
fn adopt_refusal(relations: &[String]) -> SwarmStateError {
    if relations.iter().any(|name| name == "peri_store_meta") {
        return SwarmStateError::Schema(format!(
            "the target database already holds the Peri session store (relations: {}); \
             PERI_SWARM_STATE_STORE must name a different database than \
             PERI_SWARM_SESSION_STORE",
            relation_list(relations)
        ));
    }
    SwarmStateError::Schema(format!(
        "the target schema is not empty (relations: {}) but has no swarm_meta; refusing to \
         initialize over an existing schema. Point PERI_SWARM_STATE_STORE at an empty dedicated \
         database, or restore the intended Swarm state database from a backup",
        relation_list(relations)
    ))
}

fn relation_list(relations: &[String]) -> String {
    const SHOWN: usize = 8;
    let mut names: Vec<&str> = relations.iter().take(SHOWN).map(String::as_str).collect();
    if relations.len() > SHOWN {
        names.push("…");
    }
    names.join(", ")
}

/// Authoritative tables the catalog does not own, in declaration order.
///
/// Later epochs append columns (and here no new table) to an existing table, so
/// the table list is de-duplicated instead of repeating `swarm_sessions`.
fn missing_tables(tables: &[String], epoch: SchemaEpoch) -> Vec<&'static str> {
    let mut missing = Vec::new();
    for (table, _) in expected_columns(epoch) {
        if tables.iter().any(|present| present == table) || missing.contains(&table) {
            continue;
        }
        missing.push(table);
    }
    missing
}

/// Columns this build requires but `actual` lacks, one `table.column` per entry.
fn expected_columns(
    epoch: SchemaEpoch,
) -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    let vault = if epoch >= SchemaEpoch::V2 {
        VAULT_EXPECTED_COLUMNS.len()
    } else {
        0
    };
    let v3 = if epoch >= SchemaEpoch::V3 {
        V3_EXPECTED_COLUMNS.len()
    } else {
        0
    };
    let v4 = if epoch >= SchemaEpoch::V4 {
        V4_EXPECTED_COLUMNS.len()
    } else {
        0
    };
    let v5 = if epoch >= SchemaEpoch::V5 {
        V5_EXPECTED_COLUMNS.len()
    } else {
        0
    };
    EXPECTED_V1_COLUMNS
        .into_iter()
        .chain(VAULT_EXPECTED_COLUMNS.into_iter().take(vault))
        .chain(V3_EXPECTED_COLUMNS.into_iter().take(v3))
        .chain(V4_EXPECTED_COLUMNS.into_iter().take(v4))
        .chain(V5_EXPECTED_COLUMNS.into_iter().take(v5))
}

fn missing_columns(actual: &BTreeMap<String, BTreeSet<String>>, epoch: SchemaEpoch) -> Vec<String> {
    let mut missing = Vec::new();
    for (table, columns) in expected_columns(epoch) {
        let present = actual.get(table);
        for column in columns {
            if !present.is_some_and(|present| present.contains(*column)) {
                missing.push(format!("{table}.{column}"));
            }
        }
    }
    missing
}

async fn relation_names(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    sql: &'static str,
) -> Result<Vec<String>, SwarmStateError> {
    let rows = sqlx::query(sql)
        .fetch_all(&mut **transaction)
        .await
        .map_err(|error| schema_failure("read catalog", error))?;
    rows.iter()
        .map(|row| {
            row.try_get::<String, _>(0)
                .map_err(|error| SwarmStateError::Schema(format!("catalog name: {error}")))
        })
        .collect()
}

async fn read_meta(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<MetaRow, SwarmStateError> {
    let rows = sqlx::query(SELECT_META_SQL)
        .fetch_all(&mut **transaction)
        .await
        .map_err(|error| schema_failure("read swarm_meta", error))?;
    let row =
        match rows.as_slice() {
            [row] => row,
            [] => return Err(SwarmStateError::Schema(
                "swarm_meta has no identity row; this build never re-creates an identity it did \
                 not write. Restore the Swarm state database from a backup, or drop and re-create \
                 the empty database"
                    .to_owned(),
            )),
            rows => {
                return Err(SwarmStateError::Schema(format!(
                    "swarm_meta has {} identity rows; exactly one is required",
                    rows.len()
                )))
            }
        };
    let singleton: i16 = row
        .try_get("singleton")
        .map_err(|error| schema_failure("read identity marker", error))?;
    if singleton != 0 {
        return Err(SwarmStateError::Schema(
            "swarm_meta must have singleton = 0".into(),
        ));
    }
    Ok(MetaRow {
        version: row
            .try_get("version")
            .map_err(|error| SwarmStateError::Schema(format!("swarm_meta.version: {error}")))?,
        engine: row
            .try_get("engine")
            .map_err(|error| SwarmStateError::Schema(format!("swarm_meta.engine: {error}")))?,
        contract: row
            .try_get("contract")
            .map_err(|error| SwarmStateError::Schema(format!("swarm_meta.contract: {error}")))?,
    })
}

/// Create the whole owned schema. Only a relation-free database reaches here.
async fn create_v1_schema(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let mut statements = Vec::with_capacity(1 + CREATE_TABLE_SQL.len() + CREATE_INDEX_SQL.len());
    statements.push(CREATE_META_TABLE_SQL);
    statements.extend(CREATE_TABLE_SQL);
    statements.extend(CREATE_INDEX_SQL);
    run_ddl(transaction, statements).await
}

async fn verify_indexes(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    epoch: SchemaEpoch,
    repair: bool,
) -> Result<(), SwarmStateError> {
    let mut indexes = Vec::new();
    for (name, table, columns, ddl) in [
        (
            "swarm_items_by_id",
            "swarm_items",
            "logical_id, item_id",
            CREATE_INDEX_SQL[0],
        ),
        (
            "swarm_turns_by_created",
            "swarm_turns",
            "logical_id, created_at, turn_id",
            CREATE_INDEX_SQL[1],
        ),
    ] {
        indexes.push(IndexSpec {
            name,
            table,
            columns,
            unique: false,
            partial: false,
            ddl,
        });
    }
    if epoch >= SchemaEpoch::V2 {
        indexes.push(vault_schema::INDEX);
    }
    if epoch >= SchemaEpoch::V3 {
        indexes.extend(swarm_v3_schema::INDEXES);
    }
    if epoch >= SchemaEpoch::V4 {
        indexes.push(swarm_v4_schema::INDEX);
    }
    if epoch >= SchemaEpoch::V5 {
        indexes.push(swarm_v5_schema::INDEX);
    }
    for index in indexes {
        let correct = sqlx::query_scalar::<_, bool>(
            "SELECT COALESCE(i.indisvalid AND i.indisready AND i.indisunique = $4
                 AND (i.indpred IS NOT NULL) = $5
                 AND parent.relname = $2 AND parent.relnamespace = idx.relnamespace
                 AND pg_catalog.split_part(pg_catalog.pg_get_indexdef(idx.oid), ' USING ', 2)
                     LIKE 'btree (' || $3 || ')%', false)
             FROM pg_catalog.pg_class idx
             LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = idx.oid
             LEFT JOIN pg_catalog.pg_class parent ON parent.oid = i.indrelid
             WHERE idx.relnamespace = pg_catalog.current_schema()::regnamespace
               AND idx.relname = $1",
        )
        .bind(index.name)
        .bind(index.table)
        .bind(index.columns)
        .bind(index.unique)
        .bind(index.partial)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| schema_failure("verify index", error))?;
        match correct {
            Some(true) => {}
            None if repair => run_ddl(transaction, vec![index.ddl]).await?,
            _ => {
                return Err(SwarmStateError::Schema(format!(
                    "missing or invalid index: {}",
                    index.name
                )))
            }
        }
    }
    if epoch >= SchemaEpoch::V4 {
        swarm_v4_schema::verify_index(transaction).await?;
    }
    if epoch >= SchemaEpoch::V5 {
        swarm_v5_schema::verify_index_predicate(transaction).await?;
    }
    Ok(())
}

async fn run_ddl(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    statements: Vec<&'static str>,
) -> Result<(), SwarmStateError> {
    for sql in statements {
        sqlx::query(sql)
            .execute(&mut **transaction)
            .await
            .map_err(|error| schema_failure("apply ddl", error))?;
    }
    Ok(())
}

async fn migrate_version(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    from: i64,
) -> Result<(), SwarmStateError> {
    let affected = sqlx::query(
        "UPDATE swarm_meta SET version = $1
         WHERE singleton = 0 AND version = $2 AND engine = $3 AND contract = $4",
    )
    .bind(SWARM_STATE_SCHEMA_VERSION)
    .bind(from)
    .bind(SWARM_STATE_ENGINE)
    .bind(SWARM_STATE_CONTRACT)
    .execute(&mut **transaction)
    .await
    .map_err(|error| schema_failure("advance schema version", error))?
    .rows_affected();
    if affected != 1 {
        return Err(SwarmStateError::Schema(
            "schema version advance must affect one identity row".into(),
        ));
    }
    Ok(())
}

async fn pin_version(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    sqlx::query(PIN_VERSION_SQL)
        .bind(SWARM_STATE_SCHEMA_VERSION)
        .bind(SWARM_STATE_ENGINE)
        .bind(SWARM_STATE_CONTRACT)
        .bind(peri_time::now_utc_rfc3339())
        .execute(&mut **transaction)
        .await
        .map_err(|error| schema_failure("pin schema version", error))?;
    Ok(())
}

/// 权威表或列缺失时拒绝启动，不用空表掩盖数据丢失。
async fn verify_shape(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    epoch: SchemaEpoch,
) -> Result<(), SwarmStateError> {
    let tables = relation_names(transaction, TABLES_SQL).await?;
    let mut problems: Vec<String> = missing_tables(&tables, epoch)
        .into_iter()
        .map(|table| format!("{table} (table)"))
        .collect();
    let rows = sqlx::query(COLUMNS_SQL)
        .fetch_all(&mut **transaction)
        .await
        .map_err(|error| schema_failure("read columns", error))?;
    let mut actual: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in &rows {
        let table: String = row
            .try_get(0)
            .map_err(|error| SwarmStateError::Schema(format!("column table: {error}")))?;
        let column: String = row
            .try_get(1)
            .map_err(|error| SwarmStateError::Schema(format!("column name: {error}")))?;
        actual.entry(table).or_default().insert(column);
    }
    problems.extend(missing_columns(&actual, epoch));
    if problems.is_empty() {
        if epoch >= SchemaEpoch::V2 {
            vault_schema::verify_constraints(transaction).await?;
        }
        if epoch >= SchemaEpoch::V3 {
            swarm_v3_schema::verify_constraints(transaction).await?;
        }
        if epoch >= SchemaEpoch::V4 {
            swarm_v4_schema::verify_columns(transaction).await?;
            swarm_v4_schema::verify_constraints(transaction).await?;
        }
        if epoch >= SchemaEpoch::V5 {
            swarm_v5_schema::verify_columns(transaction).await?;
            swarm_v5_schema::verify_constraints(transaction).await?;
            swarm_v5_schema::verify_no_body_columns(transaction).await?;
        }
        return Ok(());
    }
    Err(SwarmStateError::Schema(format!(
        "swarm state schema is incomplete (missing: {}); the database was modified outside this \
         build. Restore it from a backup, or point PERI_SWARM_STATE_STORE at a fresh empty \
         database and re-import (see peri-swarm/README.md#升级与回退状态库)",
        problems.join(", ")
    )))
}

/// Map a SQLx failure of the schema phase into [`SwarmStateError`].
///
/// The inner text is the driver's own diagnostic (never the DSN); nothing here
/// renders a credential.
pub(super) fn schema_failure(operation: &'static str, error: sqlx::Error) -> SwarmStateError {
    match classify(operation, error) {
        StoreError::Unavailable(detail)
        | StoreError::Conflict(detail)
        | StoreError::Unsupported(detail)
        | StoreError::NotFound(detail) => SwarmStateError::Schema(detail),
        // Schema DDL never deletes a referenced row; keep the phase fail-closed
        // if a future statement reports one.
        StoreError::TemplateObject(_) => {
            SwarmStateError::Schema("unexpected template object error".into())
        }
        StoreError::InUse {
            resource, count, ..
        } => SwarmStateError::Schema(format!(
            "schema statement reported {count} referenced {resource} row(s)"
        )),
    }
}

#[cfg(test)]
#[path = "schema_test.rs"]
mod tests;
