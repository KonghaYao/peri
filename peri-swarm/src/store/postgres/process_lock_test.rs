//! Tests for the Mini process guard.
//!
//! The exclusive cases need an isolated PostgreSQL at
//! `PERI_TEST_POSTGRES_URL`; the redaction and key-shape cases are plain unit
//! tests. Advisory locks are scoped to one database rather than one schema, so
//! the exclusive tests use distinct keys to stay independent when run in
//! parallel. The fixed production key is exercised by the two-process case,
//! which also runs the full Mini entry in this process.
//!
//! Two-process entry (manual or `--ignored`):
//!
//! ```text
//! PERI_TEST_POSTGRES_URL=postgresql://... \
//!   cargo test -p peri-swarm --lib -- a_second_process_is_refused_until_the_holder_exits \
//!   --ignored --nocapture
//! ```
//!
//! The driver spawns this same test binary (`process_lock_holder_helper`) in a
//! second process, so both sides are genuine OS processes sharing one database.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use sqlx::postgres::PgConnection;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::bootstrap::BootstrapError;
use crate::config::PostgresLocator;

const TEST_POSTGRES_ENV: &str = "PERI_TEST_POSTGRES_URL";
const HELPER_ENV: &str = "PERI_LOCK_HELPER";
const HELPER_LOCKED: &str = "PERI_LOCK_HELPER_LOCKED";

/// Keys derived from the production key for tests that must not contend with
/// the two-process case, which uses the production key itself.
const EXCLUSIVE_KEY: i64 = PROCESS_LOCK_KEY ^ 0x04;
const LOST_BACKEND_KEY: i64 = PROCESS_LOCK_KEY ^ 0x01;
const MONITOR_CANCEL_KEY: i64 = PROCESS_LOCK_KEY ^ 0x02;
const MONITOR_LOSS_KEY: i64 = PROCESS_LOCK_KEY ^ 0x03;
const RESET_KEY: i64 = PROCESS_LOCK_KEY ^ 0x05;

fn test_dsn() -> Option<String> {
    match std::env::var(TEST_POSTGRES_ENV) {
        Ok(value) if !value.trim().is_empty() => Some(value),
        _ => {
            eprintln!("skipping the Mini process lock test: set {TEST_POSTGRES_ENV}");
            None
        }
    }
}

fn test_config(dsn: &str) -> SwarmStateStoreConfig {
    SwarmStateStoreConfig {
        locator: PostgresLocator::parse(dsn, TEST_POSTGRES_ENV)
            .expect("the test DSN is a PostgreSQL DSN"),
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
}

// ── key shape and redaction ─────────────────────────────────────────────────

#[test]
fn the_process_lock_key_is_the_documented_ascii_bytes() {
    assert_eq!(PROCESS_LOCK_KEY.to_be_bytes(), *b"periswm6");
    assert_eq!(PROCESS_LOCK_KEY, 8_099_005_302_130_044_214);
}

#[tokio::test]
async fn a_connect_error_never_renders_the_password() {
    const SECRET: &str = "process-lock-secret-value";
    let locator = PostgresLocator::parse(
        &format!("postgresql://peri:{SECRET}@127.0.0.1:1/peri_swarm_state"),
        TEST_POSTGRES_ENV,
    )
    .expect("valid DSN");
    let config = SwarmStateStoreConfig { locator };
    let error = match try_process_lock(&config, PROCESS_LOCK_KEY).await {
        Err(error) => error,
        Ok(_) => panic!("nothing listens on port 1"),
    };
    let message = error.to_string();
    assert!(
        !message.contains(SECRET),
        "the error leaked the password: {message}"
    );
    assert!(
        message.contains("postgres://127.0.0.1:1/peri_swarm_state"),
        "the error must name the redacted target: {message}"
    );
}

#[tokio::test]
async fn a_driver_parse_error_never_renders_query_parameters() {
    let config = test_config("postgres://127.0.0.1:1/sessions?sslmode=unexpected-sensitive-option");
    let error = match try_process_lock(&config, PROCESS_LOCK_KEY).await {
        Err(error) => error,
        Ok(_) => panic!("an invalid sslmode must fail"),
    };
    let message = error.to_string();
    assert!(message.contains("unusable PostgreSQL DSN"));
    assert!(!message.contains("unexpected-sensitive-option"));
}

// ── database exclusivity ────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn the_process_lock_is_exclusive_and_drop_releases_it() {
    let Some(dsn) = test_dsn() else {
        return;
    };
    let config = test_config(&dsn);

    let first = try_process_lock(&config, EXCLUSIVE_KEY)
        .await
        .expect("connect")
        .expect("the first session acquires the lock");
    let second = try_process_lock(&config, EXCLUSIVE_KEY)
        .await
        .expect("connect");
    assert!(
        second.is_none(),
        "a second session must not acquire the same key"
    );

    drop(first);
    let mut reacquired = None;
    for _ in 0..100 {
        match try_process_lock(&config, EXCLUSIVE_KEY).await {
            Ok(Some(lock)) => {
                reacquired = Some(lock);
                break;
            }
            // The server releases the lock once it observes the closed socket.
            Ok(None) => peri_time::sleep(Duration::from_millis(20)).await,
            Err(error) => panic!("reacquire failed: {error}"),
        }
    }
    assert!(
        reacquired.is_some(),
        "dropping the connection must release the lock"
    );
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_lost_backend_fails_the_health_check() {
    let Some(dsn) = test_dsn() else {
        return;
    };
    let config = test_config(&dsn);
    let mut lock = try_process_lock(&config, LOST_BACKEND_KEY)
        .await
        .expect("connect")
        .expect("acquire");

    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut lock.connection)
        .await
        .expect("backend pid");
    let mut admin = PgConnection::connect(&dsn).await.expect("admin connection");
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(&mut admin)
        .await
        .expect("terminate the lock backend");
    assert!(terminated, "the lock backend must be terminated");
    admin.close().await.expect("close the admin connection");

    let error = lock
        .check()
        .await
        .expect_err("a terminated session must fail the check");
    assert!(
        error.to_string().contains(&config.locator.target()),
        "the failure must name the redacted target: {error}"
    );
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_live_backend_without_its_lock_fails_the_health_check() {
    let dsn = test_dsn().expect("set PERI_TEST_POSTGRES_URL");
    let mut lock = try_process_lock(&test_config(&dsn), RESET_KEY)
        .await
        .expect("connect")
        .expect("acquire");
    lock.check().await.expect("we own the lock");
    // A liveness query would still succeed on this PostgreSQL connection.
    let unlocked: bool = sqlx::query_scalar("SELECT pg_catalog.pg_advisory_unlock($1)")
        .bind(RESET_KEY)
        .fetch_one(&mut lock.connection)
        .await
        .expect("unlock");
    assert!(unlocked);
    let error = lock.check().await.expect_err("ownership has been lost");
    assert!(error.to_string().contains("no longer owns"));
}

// ── monitor ─────────────────────────────────────────────────────────────────

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn the_monitor_releases_the_lock_on_shutdown() {
    let Some(dsn) = test_dsn() else {
        return;
    };
    let config = test_config(&dsn);
    let lock = try_process_lock(&config, MONITOR_CANCEL_KEY)
        .await
        .expect("connect")
        .expect("acquire");
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(monitor_with_interval(
        lock,
        shutdown.clone(),
        Duration::from_millis(10),
    ));
    shutdown.cancel();
    let outcome = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the monitor stops on cancellation")
        .expect("the monitor task joins");
    assert!(
        outcome.is_ok(),
        "cancellation is not a failure: {outcome:?}"
    );

    let reacquired = try_process_lock(&config, MONITOR_CANCEL_KEY)
        .await
        .expect("connect");
    assert!(
        reacquired.is_some(),
        "cancellation must close the lock session"
    );
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn the_monitor_exits_when_the_lock_session_is_lost() {
    let Some(dsn) = test_dsn() else {
        return;
    };
    let config = test_config(&dsn);
    let mut lock = try_process_lock(&config, MONITOR_LOSS_KEY)
        .await
        .expect("connect")
        .expect("acquire");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut lock.connection)
        .await
        .expect("backend pid");
    let mut admin = PgConnection::connect(&dsn).await.expect("admin connection");
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .fetch_one(&mut admin)
        .await
        .expect("terminate the lock backend");
    assert!(terminated, "the lock backend must be terminated");
    admin.close().await.expect("close the admin connection");

    let task = tokio::spawn(monitor_with_interval(
        lock,
        CancellationToken::new(),
        Duration::from_millis(10),
    ));
    let outcome = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("the monitor exits after a lost session")
        .expect("the monitor task joins");
    let reason = outcome.expect_err("a lost session is a failure");
    assert!(
        reason.contains(&config.locator.target()),
        "the failure must name the redacted target: {reason}"
    );
}

// ── two processes ───────────────────────────────────────────────────────────

/// Holds the production lock until stdin closes. Spawned by the driver below;
/// exits immediately when run as part of a normal `--ignored` filter.
#[test]
#[ignore = "child helper; requires PERI_TEST_POSTGRES_URL and PERI_LOCK_HELPER=1"]
fn process_lock_holder_helper() {
    if std::env::var(HELPER_ENV).as_deref() != Ok("1") {
        return;
    }
    let Some(dsn) = test_dsn() else {
        return;
    };
    let config = test_config(&dsn);
    let acquired = runtime().block_on(try_process_lock(&config, PROCESS_LOCK_KEY));
    match acquired {
        Ok(Some(lock)) => {
            println!("{HELPER_LOCKED}");
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            drop(lock);
        }
        Ok(None) => {
            eprintln!("the holder could not acquire the lock");
            std::process::exit(3);
        }
        Err(error) => {
            eprintln!("the holder failed: {error}");
            std::process::exit(4);
        }
    }
}

/// The production guard across two OS processes: a second direct acquire and
/// the full Mini entry are refused; the holder's exit releases the lock.
#[test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
fn a_second_process_is_refused_until_the_holder_exits() {
    let Some(dsn) = test_dsn() else {
        return;
    };
    let config = test_config(&dsn);
    let runtime = runtime();

    let mut holder = Holder::spawn(&dsn);
    holder.wait_for(HELPER_LOCKED);

    let duplicate = runtime
        .block_on(try_process_lock(&config, PROCESS_LOCK_KEY))
        .expect("connect");
    assert!(
        duplicate.is_none(),
        "the second process must be refused while the holder is alive"
    );
    drop(duplicate);

    let mini = mini_config(&dsn);
    let target = mini.state_store_locator.target();
    let error = runtime
        .block_on(crate::bootstrap::run_mini(mini))
        .expect_err("the Mini entry must be refused while the holder is alive");
    match error {
        BootstrapError::DuplicateInstance { target: reported } => {
            assert_eq!(reported, target, "the error names the redacted target");
        }
        other => panic!("expected DuplicateInstance, got {other:?}"),
    }

    holder.stop();

    let reacquired = runtime.block_on(async {
        for _ in 0..100 {
            match try_process_lock(&config, PROCESS_LOCK_KEY).await {
                Ok(Some(lock)) => return Some(lock),
                Ok(None) => peri_time::sleep(Duration::from_millis(20)).await,
                Err(error) => panic!("reacquire failed: {error}"),
            }
        }
        None
    });
    assert!(
        reacquired.is_some(),
        "the holder's exit must release the lock"
    );
}

/// A Mini config that never reaches a real session database: the lock check
/// runs before `Stores::open`. Both DSNs must parse and name different
/// databases; only the state one is reachable.
fn mini_config(state_dsn: &str) -> crate::bootstrap::BootstrapConfig {
    // The virtual root needs only a platform-absolute identity.
    let root = std::env::temp_dir().join(format!("peri-swarm-lock-{}", std::process::id()));
    let env = HashMap::from([
        (
            crate::config::API_KEY_ENV,
            "process-lock-test-key".to_owned(),
        ),
        (crate::config::BIND_ENV, "127.0.0.1:0".to_owned()),
        (
            crate::config::WORKSPACE_ROOT_ENV,
            root.to_string_lossy().into_owned(),
        ),
        (
            crate::bootstrap::SESSION_STORE_ENV,
            "postgresql://peri:unused@127.0.0.1:1/peri_session".to_owned(),
        ),
        (crate::bootstrap::STATE_STORE_ENV, state_dsn.to_owned()),
        (
            crate::bootstrap::MACHINE_ID_ENV,
            "0192f0c4-0000-7000-8000-0000000000bb".to_owned(),
        ),
    ]);
    crate::bootstrap::BootstrapConfig::from_env_map(|name| env.get(name).cloned())
        .expect("the Mini test configuration parses")
}

struct Holder {
    child: Child,
    lines: Receiver<String>,
    stdin: Option<std::process::ChildStdin>,
    finished: bool,
}

impl Holder {
    fn spawn(dsn: &str) -> Self {
        let exe = std::env::current_exe().expect("the test binary path");
        let mut child = Command::new(exe)
            .args(["--ignored", "process_lock_holder_helper", "--nocapture"])
            .env(HELPER_ENV, "1")
            .env(TEST_POSTGRES_ENV, dsn)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn the lock holder");
        let stdout = child.stdout.take().expect("piped stdout");
        let stdin = child.stdin.take();
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines,
            stdin,
            finished: false,
        }
    }

    fn wait_for(&self, marker: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(remaining) {
                Ok(line) if line.contains(marker) => return,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {
                    panic!("the holder did not print {marker} within 30s")
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("the holder exited before printing {marker}")
                }
            }
        }
    }

    fn stop(&mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().expect("wait for the holder");
        self.finished = true;
        assert!(status.success(), "the holder exited with {status}");
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn alias_targeting_the_same_database_is_rejected() {
    let dsn = test_dsn().expect("set PERI_TEST_POSTGRES_URL");
    let mut alias = url::Url::parse(&dsn).expect("postgres URL");
    let database = alias.path().trim_start_matches('/').to_owned();
    assert!(!database.is_empty());
    alias.set_path("/different_name");
    alias.query_pairs_mut().append_pair("dbname", &database);
    let first = test_config(&dsn).locator;
    let second = test_config(alias.as_str()).locator;
    assert!(
        !first.same_database(&second),
        "the text targets are distinct"
    );
    assert!(!distinct_databases(&first, &second)
        .await
        .expect("probe completed"));
}

#[tokio::test]
#[ignore = "requires PERI_SWARM_SESSION_STORE and PERI_SWARM_STATE_STORE"]
async fn distinct_databases_accept_the_same_lock_in_parallel() {
    let session = test_config(&std::env::var("PERI_SWARM_SESSION_STORE").unwrap()).locator;
    let state = test_config(&std::env::var("PERI_SWARM_STATE_STORE").unwrap()).locator;
    for result in
        futures::future::join_all((0..4).map(|_| distinct_databases(&session, &state))).await
    {
        assert!(result.expect("probe completed"));
    }
}
