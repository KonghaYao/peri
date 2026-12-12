//! PostgreSQL lock checks for database isolation and Mini process ownership.
//!
//! Two hosts must never dispatch the same session set (`design §1`). Mini uses
//! the state database as the rendezvous point: a session-level PostgreSQL
//! advisory lock held on one **dedicated** connection. The lock owns no table
//! and writes no schema row; PostgreSQL releases it when that session ends, so
//! a crashed process cannot leave it behind. It only guards against accidental
//! double starts — it is not proof that the old host's external tools exited.
//!
//! The connection must not come from [`super::SwarmStateStore`]'s pool: a pool
//! connection can be recycled, and the lock is session-scoped. Advisory locks
//! are also session state in the wire sense, so a transaction-pooled deployment
//! (PgBouncer `pool_mode=transaction`) cannot hold them; such deployments are
//! **not verified** and require a direct or session-mode connection.

use std::time::Duration;

use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::Connection;
use tokio_util::sync::CancellationToken;

use crate::config::PostgresLocator;

use super::budget::REQUEST_BUDGET;
use super::{SwarmStateError, SwarmStateStoreConfig};

/// URL comparison cannot distinguish aliases or driver-level dbname
/// overrides. Before either schema is initialized, open one transaction per
/// target. Two independent backends can simultaneously hold the same random
/// exclusive advisory lock only when they address different databases.
///
/// Neither connection accesses application tables. Successful probes release
/// both locks and close both connections before the normal pools are opened.
/// Failure or cancellation drops the dedicated sockets and aborts startup.
pub(crate) async fn distinct_databases(
    session: &PostgresLocator,
    state: &PostgresLocator,
) -> Result<bool, String> {
    const PROBE: &str = "SELECT pg_catalog.pg_try_advisory_xact_lock($1)";
    let check = async {
        let (mut left, mut right) = tokio::try_join!(
            PgConnection::connect(session.as_str()),
            PgConnection::connect(state.as_str()),
        )?;
        let (mut a, mut b) = tokio::try_join!(left.begin(), right.begin())?;
        let key = uuid::Uuid::now_v7().as_u64_pair().1 as i64;
        let (first, second) = tokio::try_join!(
            sqlx::query_scalar::<_, bool>(PROBE)
                .bind(key)
                .fetch_one(&mut *a),
            sqlx::query_scalar::<_, bool>(PROBE)
                .bind(key)
                .fetch_one(&mut *b),
        )?;
        tokio::try_join!(a.rollback(), b.rollback())?;
        tokio::try_join!(left.close(), right.close())?;
        Ok::<_, sqlx::Error>(first && second)
    };
    match peri_time::timeout(REQUEST_BUDGET, check).await {
        Ok(Ok(distinct)) => Ok(distinct),
        Ok(Err(error)) => {
            let code = error.as_database_error().and_then(|db| db.code());
            // Driver errors may quote DSN options. Only SQLSTATE and the
            // sanitized targets can leave the database boundary.
            Err(format!(
                "lock probe failed for {} and {} (SQLSTATE {})",
                session.target(),
                state.target(),
                code.as_deref().unwrap_or("unavailable")
            ))
        }
        Err(_) => Err(format!("lock probe exceeded {REQUEST_BUDGET:?}")),
    }
}

/// Advisory lock key for the Mini process guard.
///
/// The ASCII bytes `periswm6` read as a big-endian `i64`. Single-key advisory
/// locks live in their own key space, so this value cannot collide with the
/// two-int schema locks (`1346720330, hashtext(current_schema())`). Advisory
/// locks are scoped to one database, so two Mini deployments with different
/// state databases never block each other.
pub(crate) const PROCESS_LOCK_KEY: i64 = 0x7065_7269_7377_6d36;

/// The monitor proves the lock session is alive at this cadence. A lost lock
/// must stop admission promptly, not after the old 30s window.
pub(crate) const PROCESS_LOCK_CHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Mini is a single-machine deployment. A stalled PostgreSQL session must
/// fail admission before the next process finishes its takeover delay.
const CHECK_BUDGET: Duration = Duration::from_secs(2);
/// Detection plus time for the old process to start draining. This delay
/// mitigates accidental overlap, but cannot fence a paused process.
pub(crate) const TAKEOVER_GRACE: Duration =
    Duration::from_secs(PROCESS_LOCK_CHECK_INTERVAL.as_secs() + CHECK_BUDGET.as_secs() + 2);
/// Closing the dedicated session must not hold up shutdown.
const RELEASE_BUDGET: Duration = Duration::from_secs(5);

const TRY_LOCK_SQL: &str = "SELECT pg_catalog.pg_try_advisory_lock($1)";
// A healthy socket alone is insufficient: an advisory unlock or session
// reset can leave the backend alive. The single-bigint lock space uses
// high/low 32-bit words in classid/objid and objsubid=1.
const CHECK_SQL: &str = "
    SELECT EXISTS (
      SELECT 1 FROM pg_catalog.pg_locks
      WHERE pid = pg_catalog.pg_backend_pid() AND locktype = 'advisory'
        AND granted AND mode = 'ExclusiveLock' AND objsubid = 1
        AND classid::bigint = (($1::bigint >> 32) & 4294967295)
        AND objid::bigint = ($1::bigint & 4294967295)
    )";

/// The held Mini process lock and the dedicated connection that owns it.
///
/// Dropping the value ends the connection; PostgreSQL then releases the lock.
/// [`Self::release`] performs the graceful close explicitly.
pub(crate) struct ProcessLock {
    connection: PgConnection,
    key: i64,
    target: String,
}

impl ProcessLock {
    /// Verify this backend still holds the exact advisory lock.
    ///
    /// Any failure means the lock may be gone; the caller must stop admitting
    /// work. The message names only [`crate::config::PostgresLocator::target`].
    pub(crate) async fn check(&mut self) -> Result<(), SwarmStateError> {
        match peri_time::timeout(
            CHECK_BUDGET,
            sqlx::query_scalar::<_, bool>(CHECK_SQL)
                .bind(self.key)
                .fetch_one(&mut self.connection),
        )
        .await
        {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => Err(SwarmStateError::ProcessLock(format!(
                "{}: the Mini backend no longer owns the advisory lock",
                self.target
            ))),
            Ok(Err(error)) => Err(SwarmStateError::ProcessLock(format!(
                "{}: {error}",
                self.target
            ))),
            Err(_) => Err(SwarmStateError::ProcessLock(format!(
                "{}: health check exceeded {CHECK_BUDGET:?}",
                self.target
            ))),
        }
    }

    /// Close the session so PostgreSQL releases the lock now.
    ///
    /// A failed close is logged, not retried: dropping the connection ends the
    /// session anyway.
    pub(crate) async fn release(self) {
        let Self {
            connection,
            key,
            target,
        } = self;
        match peri_time::timeout(RELEASE_BUDGET, connection.close()).await {
            Ok(Ok(())) => tracing::info!(target = %target, key, "mini process lock released"),
            Ok(Err(error)) => tracing::warn!(
                target = %target,
                key,
                error = %error,
                "mini process lock close failed; dropping the connection"
            ),
            Err(_) => tracing::warn!(
                target = %target,
                key,
                "mini process lock close exceeded the release budget; dropping the connection"
            ),
        }
    }
}

/// Try to take the Mini process lock on one dedicated connection.
///
/// `Ok(None)` means another session holds it. Every error names the redacted
/// `postgres://host:port/database` target and never the DSN.
pub(crate) async fn try_process_lock(
    config: &SwarmStateStoreConfig,
    key: i64,
) -> Result<Option<ProcessLock>, SwarmStateError> {
    let locator = &config.locator;
    let target = locator.target();
    // Parse errors may echo arbitrary query option values.
    let options: PgConnectOptions = locator
        .as_str()
        .parse()
        .map_err(|_| SwarmStateError::Connect(format!("{target}: unusable PostgreSQL DSN")))?;
    let mut connection =
        match peri_time::timeout(REQUEST_BUDGET, PgConnection::connect_with(&options)).await {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Err(SwarmStateError::Connect(format!("{target}: {error}"))),
            Err(_) => {
                return Err(SwarmStateError::Connect(format!(
                    "{target}: connect exceeded {REQUEST_BUDGET:?}"
                )))
            }
        };
    let acquired: bool = match peri_time::timeout(
        REQUEST_BUDGET,
        sqlx::query_scalar::<_, bool>(TRY_LOCK_SQL)
            .bind(key)
            .fetch_one(&mut connection),
    )
    .await
    {
        Ok(Ok(acquired)) => acquired,
        Ok(Err(error)) => {
            return Err(SwarmStateError::ProcessLock(format!("{target}: {error}")));
        }
        Err(_) => {
            return Err(SwarmStateError::ProcessLock(format!(
                "{target}: try lock exceeded {REQUEST_BUDGET:?}"
            )))
        }
    };
    if !acquired {
        // The session never held the lock; closing it is hygiene, not release.
        let _ = peri_time::timeout(RELEASE_BUDGET, connection.close()).await;
        return Ok(None);
    }
    tracing::info!(target = %target, key, "mini process lock acquired");
    Ok(Some(ProcessLock {
        connection,
        key,
        target,
    }))
}

/// Keep the lock session honest for the process lifetime.
///
/// The task owns the lock. A failed check exits with the error, which the
/// runner's required-task supervision turns into a process failure and drain.
/// Cancellation closes the session so the next Mini can start.
pub(crate) async fn monitor(lock: ProcessLock, shutdown: CancellationToken) -> Result<(), String> {
    monitor_with_interval(lock, shutdown, PROCESS_LOCK_CHECK_INTERVAL).await
}

async fn monitor_with_interval(
    mut lock: ProcessLock,
    shutdown: CancellationToken,
    interval: Duration,
) -> Result<(), String> {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The session was just exercised to acquire the lock; the first check
    // follows one full interval.
    ticker.tick().await;
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                lock.release().await;
                return Ok(());
            }
            _ = ticker.tick() => {
                if let Err(error) = lock.check().await {
                    tracing::error!(
                        error = %error,
                        "mini process lock check failed; stopping new admission"
                    );
                    // Drop the failed socket now. A graceful release attempt
                    // could block admission shutdown for another five seconds.
                    return Err(error.to_string());
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "process_lock_test.rs"]
mod process_lock_tests;
