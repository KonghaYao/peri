//! Independent Swarm state database on PostgreSQL.
//!
//! Swarm facts live in **their own** database (`design §4.1`). The Peri session
//! store keeps its `peri_store_meta` / canonical schema; this module never
//! probes, initializes or migrates it. It opens `PERI_SWARM_STATE_STORE` (a
//! PostgreSQL DSN) directly with SQLx, owns its DDL and records its own schema
//! identity in `swarm_meta`.
//!
//! ```text
//! Peri session store  (peri_store_meta, canonical shape)  <- Resources / AcpChild
//! Swarm state store   (swarm_meta, swarm_* tables)        <- this module
//! ```
//!
//! Opening is fail closed: an unparseable DSN, an unreachable server, a
//! non-empty database without this build's `swarm_meta`, or an unknown schema
//! version aborts the process instead of falling back to a local file or
//! silently reusing the session store. 只有缺失的派生索引可修复；权威对象不重建。
//! 旧版本迁移只在持有 schema 锁的事务内追加新对象并更新版本号。
//!
//! ## Statement shape
//!
//! Every statement is a `&'static str` in [`sql`] with `$n` binding; dynamic
//! values (ids, timestamps, JSON text) only travel as bound parameters. Writes
//! are either single auto-commit statements or one explicit transaction, so a
//! failure is observable and is never retried or renumbered here. A unique
//! violation is reported as [`StoreError::Conflict`] and left for the caller to
//! resolve by reading again.
//!
//! Timeouts name their phase: the bounded pre-commit phase is rolled back on
//! expiry (`nothing was applied`, safe to retry), while a `COMMIT` that gets no
//! reply is an **unknown outcome** — the server may have committed, so the
//! caller re-reads its rows by key instead of replaying the write.
//!
//! ## Field encoding
//!
//! The layout keeps the port contract fixed (`.peri/plans/S6a-report.md` §1.2):
//!
//! | [`crate::store`] row | column | encoding |
//! | --- | --- | --- |
//! | `state` / `kind` / `InputState` | `state` / `kind` / `state` | `as_str()` text |
//! | `environment` | `environment_json` | serde JSON text |
//! | `source` | `source` | serde JSON text |
//! | `payload` | `payload_json` | serde JSON text |
//! | `mcp_tools` | `mcp_json` | canonical [`McpToolSpec`](crate::domain::McpToolSpec) JSON array, `NULL` = none |
//! | `truncated` | `truncated` | `BOOLEAN` |
//! | `seq` / `last_item_seq` | `seq` / `last_item_seq` | `BIGINT` (i64 range) |
//!
//! `item_id` is deliberately **not** unique: history written before item
//! granularity has one row per delta plus a later `complete:true` row for the
//! same id (`design §9.5`). `(logical_id, seq)` is the primary key and
//! `swarm_items_by_id` is a plain index.

mod agents;
mod artifacts;
mod automations;
mod budget;
mod catalog;
mod codec;
mod item;
pub(crate) mod process_lock;
mod schema;
mod session;
mod sql;
mod store_impl;
mod templates;
mod turn;
mod vault_mounts;
mod vault_rekey;
mod vaults;

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;

pub use schema::SWARM_STATE_SCHEMA_VERSION;
pub use vault_rekey::{VaultRekeyError, VaultRekeyOutcome};

use super::StoreError;
use crate::config::PostgresLocator;
use budget::REQUEST_BUDGET;

/// Fixed per-connection setup: keep catalog checks and unqualified relation
/// names in one schema, and bound server-side work when a caller disappears.
///
/// Same policy as the session store's PostgreSQL transport
/// (`peri-resources/src/sessions/remote/native_postgres.rs`): a stricter DBA
/// `statement_timeout` wins; the budget is only an upper bound.
const AFTER_CONNECT_SQL: &str = "SELECT pg_catalog.set_config('search_path', pg_catalog.quote_ident(pg_catalog.current_schema()), false),
        pg_catalog.set_config('statement_timeout',
            LEAST(COALESCE(NULLIF(setting::bigint, 0), $1), $1)::text, false)
     FROM pg_catalog.pg_settings WHERE name = 'statement_timeout'";

/// Where the independent Swarm state database is.
///
/// The locator carries the DSN (credentials included). Its `Debug` is redacted
/// and errors/logs only ever render [`PostgresLocator::target`].
#[derive(Clone, Debug)]
pub struct SwarmStateStoreConfig {
    pub locator: PostgresLocator,
}

/// Why the Swarm state database could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum SwarmStateError {
    #[error("cannot connect to the swarm state store: {0}")]
    Connect(String),
    #[error(
        "swarm state store schema version {found} is not supported by this build (expected {expected}): \
         this operation cannot use that schema version. Deploy the build that owns \
         version {found}, or provision an empty PostgreSQL database for PERI_SWARM_STATE_STORE \
         (see peri-swarm/README.md#升级与回退)"
    )]
    SchemaVersion { found: i64, expected: i64 },
    #[error("swarm state store schema check failed: {0}")]
    Schema(String),
    /// The Mini process guard could not be taken or was lost mid-run. The
    /// detail starts with the redacted target, never the DSN.
    #[error("swarm state store process lock failed: {0}")]
    ProcessLock(String),
}

/// One reading of the state-store pool, reported by the runtime snapshot.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PoolStats {
    /// Connections the pool has opened (idle + checked out).
    pub size: u32,
    /// Connections currently idle in the pool.
    pub num_idle: u32,
    /// Configured connection ceiling.
    pub max: u32,
}

/// Swarm state database over one shared SQLx pool.
///
/// The pool is shared by the gateway and every actor of the process. Each
/// statement runs on its own connection, so a failed auto-commit write is
/// observable without leaking a partial transaction.
pub struct SwarmStateStore {
    pool: PgPool,
}

impl std::fmt::Debug for SwarmStateStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SwarmStateStore")
            .finish_non_exhaustive()
    }
}

impl SwarmStateStore {
    /// Connect and verify (or create) the owned schema.
    ///
    /// The DSN is never rendered: failures name `postgres://host:port/db`.
    pub async fn open(config: &SwarmStateStoreConfig) -> Result<Self, SwarmStateError> {
        let store = Self::connect(config).await?;
        store.ensure_schema().await?;
        Ok(store)
    }

    /// 维护排空只能连接并验证当前版本，不允许初始化或迁移。
    pub(crate) async fn open_existing_current(
        config: &SwarmStateStoreConfig,
    ) -> Result<Self, SwarmStateError> {
        let store = Self::connect(config).await?;
        let mut tx = store
            .pool
            .begin()
            .await
            .map_err(|_| SwarmStateError::Schema("cannot verify existing schema".into()))?;
        schema::require_current_schema(&mut tx).await?;
        tx.rollback()
            .await
            .map_err(|_| SwarmStateError::Schema("cannot finish schema check".into()))?;
        Ok(store)
    }

    async fn connect(config: &SwarmStateStoreConfig) -> Result<Self, SwarmStateError> {
        let target = config.locator.target();
        // Driver parse errors can echo option values from the DSN.
        let options: PgConnectOptions =
            config.locator.as_str().parse().map_err(|_| {
                SwarmStateError::Connect(format!("{target}: unusable PostgreSQL DSN"))
            })?;
        let pool = PgPoolOptions::new()
            // The gateway and every actor append through this pool. Eight keeps a
            // burst of concurrent turns from queueing behind one connection while
            // staying modest against a server's connection limit.
            .max_connections(8)
            .min_connections(0)
            .acquire_timeout(REQUEST_BUDGET)
            .after_connect(|connection, _| {
                Box::pin(async move {
                    sqlx::query(AFTER_CONNECT_SQL)
                        .bind(REQUEST_BUDGET.as_millis() as i64)
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(options)
            .await
            .map_err(|error| SwarmStateError::Connect(format!("{target}: {error}")))?;
        Ok(Self { pool })
    }

    /// Close the pool. `Ok` only proves every pooled connection was closed.
    pub async fn close(&self) -> Result<(), StoreError> {
        match peri_time::timeout(REQUEST_BUDGET, self.pool.close()).await {
            Ok(()) => Ok(()),
            Err(_) => Err(StoreError::Unavailable(format!(
                "close: swarm state store close exceeded {REQUEST_BUDGET:?}; the pool is marked closed"
            ))),
        }
    }

    /// The pool shared by the gateway and every actor.
    pub(super) fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Current pool occupancy; a closed pool reports its last known size.
    ///
    /// The session store exposes no comparable counters, so the snapshot
    /// reports that side as `null` instead of a guessed value.
    #[must_use]
    pub fn pool_stats(&self) -> PoolStats {
        PoolStats {
            size: self.pool.size(),
            num_idle: u32::try_from(self.pool.num_idle()).unwrap_or(u32::MAX),
            max: self.pool.options().get_max_connections(),
        }
    }

    /// Start one explicit transaction. A dropped transaction rolls back.
    pub(super) async fn begin(
        &self,
        operation: &'static str,
    ) -> Result<sqlx::Transaction<'_, sqlx::Postgres>, StoreError> {
        self.pool
            .begin()
            .await
            .map_err(|error| budget::classify(operation, error))
    }

    /// Verify the schema in one transaction: a concurrent first open either
    /// waits for this one or finds its `swarm_meta` row.
    async fn ensure_schema(&self) -> Result<(), SwarmStateError> {
        // `current_schema()` is NULL when the DSN's `search_path` names no
        // existing schema. The per-connection setup would then leave the unqualified
        // DDL nowhere to go, so fail before creating anything.
        let current: Option<String> = sqlx::query_scalar("SELECT current_schema()::text")
            .fetch_one(&self.pool)
            .await
            .map_err(|error| schema::schema_failure("current schema", error))?;
        if current.is_none() {
            return Err(SwarmStateError::Schema(
                "the DSN's search_path does not resolve to an existing schema; name an existing \
                 schema in the DSN `options` parameter or remove the `search_path` option"
                    .to_owned(),
            ));
        }
        let mut transaction = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(|error| schema::schema_failure("begin schema check", error))?;
        schema::ensure_schema(&mut transaction).await?;
        if matches!(
            peri_time::timeout(REQUEST_BUDGET, transaction.commit()).await,
            Ok(Ok(()))
        ) {
            return Ok(());
        }

        // 只对账，不重放 DDL。连接池重取事务，并等待可能仍在执行的 COMMIT 释放锁。
        let mut probe = self
            .pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(|_| {
                SwarmStateError::Schema("schema COMMIT outcome could not be confirmed".into())
            })?;
        sqlx::query(schema::LOCK_SCHEMA_SQL)
            .execute(&mut *probe)
            .await
            .map_err(|_| {
                SwarmStateError::Schema("schema COMMIT outcome could not be confirmed".into())
            })?;
        schema::verify_after_commit_error(&mut probe).await
    }
}

/// Commit one explicit transaction.
///
/// A failed `COMMIT` means PostgreSQL rolled the transaction back, so nothing
/// was applied. A `COMMIT` that gets **no reply** within the budget is different
/// and is reported as an unknown outcome: the server may have committed before
/// the connection stalled, so the caller must re-read its rows by key (or by
/// `(logical_id, seq)`) instead of retrying blindly.
pub(super) async fn commit(
    operation: &'static str,
    transaction: sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), StoreError> {
    commit_with_budget(REQUEST_BUDGET, operation, transaction).await
}

/// [`commit`] with an explicit budget (tests drive short ones).
pub(super) async fn commit_with_budget(
    budget: std::time::Duration,
    operation: &'static str,
    transaction: sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<(), StoreError> {
    match peri_time::timeout(budget, transaction.commit()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            tracing::error!(operation, error = %error, "swarm state store commit failed");
            Err(budget::classify(operation, error))
        }
        Err(_) => Err(commit_outcome_unknown(operation, budget)),
    }
}

/// The failure of a `COMMIT` that got no reply.
///
/// Kept separate so the branch is testable without engineering a real stuck
/// socket: tokio polls the inner future first, so a local `COMMIT` completes on
/// its first poll and never trips a short budget.
pub(super) fn commit_outcome_unknown(
    operation: &'static str,
    budget: std::time::Duration,
) -> StoreError {
    StoreError::Unavailable(format!(
        "{operation}: COMMIT was sent but no reply arrived within {budget:?}; the outcome is \
         unknown — the transaction may have committed. Re-read the rows by key before retrying; \
         do not replay the write blindly"
    ))
}

/// Roll back one explicit transaction. A failed rollback is already reported by
/// the caller's failure path, so this only logs.
pub(super) async fn rollback(
    operation: &'static str,
    transaction: sqlx::Transaction<'_, sqlx::Postgres>,
) {
    if let Err(error) = transaction.rollback().await {
        tracing::warn!(operation, error = %error, "swarm state store rollback failed");
    }
}

#[cfg(test)]
#[path = "integration_test.rs"]
mod integration_tests;

#[cfg(test)]
#[path = "contract_test/mod.rs"]
mod contract_tests;

#[cfg(test)]
#[path = "test_fixture.rs"]
mod test_fixture;
