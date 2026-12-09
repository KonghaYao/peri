//! Lifecycle helpers for the shared runner; no database or engine is touched.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

#[cfg(feature = "telemetry")]
use super::LaunchEnv;
use super::{allocator_trim, settle_before_serving, settle_startup, stop_hosts};
use crate::actor::ChildShutdown;
use crate::bootstrap::modes::{SessionHostStartup, SessionHostStop};
use crate::bootstrap::BootstrapError;

struct FakeHostStop {
    calls: AtomicUsize,
}

#[async_trait]
impl SessionHostStop for FakeHostStop {
    async fn stop_all(&self) -> Vec<ChildShutdown> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        vec![
            ChildShutdown {
                session_id: "stopped".to_owned(),
                complete: true,
                report: "complete",
            },
            ChildShutdown {
                session_id: "open".to_owned(),
                complete: false,
                report: "incomplete",
            },
        ]
    }
}

#[tokio::test]
async fn host_stop_reaches_the_mode_port_once() {
    let host = FakeHostStop {
        calls: AtomicUsize::new(0),
    };
    stop_hosts(&host).await;
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
}

struct FakeStartup(Result<(), &'static str>);

#[async_trait]
impl SessionHostStartup for FakeStartup {
    async fn settle_previous_host(&self) -> Result<(), String> {
        self.0.map_err(str::to_owned)
    }
}

#[tokio::test]
async fn a_failed_startup_settlement_is_a_stale_turn_error() {
    let startup = FakeStartup(Err("store unavailable"));
    let error = settle_startup(Some(&startup))
        .await
        .expect_err("a failed settlement must stop the process");
    match error {
        BootstrapError::StaleTurnSettlement(reason) => assert_eq!(reason, "store unavailable"),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn a_mode_without_startup_settlement_proceeds() {
    assert!(settle_startup(None).await.is_ok());
}

struct BlockingStartup;

#[async_trait]
impl SessionHostStartup for BlockingStartup {
    async fn settle_previous_host(&self) -> Result<(), String> {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok(())
    }
}

#[tokio::test]
async fn a_lost_lock_aborts_startup_settlement() {
    let startup = BlockingStartup;
    let lock_failed = CancellationToken::new();
    lock_failed.cancel();

    let error = tokio::time::timeout(
        Duration::from_secs(1),
        settle_before_serving(Some(&startup), &lock_failed),
    )
    .await
    .expect("a lost lock must abort settlement promptly")
    .expect_err("a lost lock must stop settlement");
    match error {
        BootstrapError::ProcessLock(reason) => assert!(reason.contains("lost"), "{reason}"),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn startup_settlement_runs_while_the_lock_holds() {
    let startup = FakeStartup(Ok(()));
    let lock_failed = CancellationToken::new();
    assert!(settle_before_serving(Some(&startup), &lock_failed)
        .await
        .is_ok());
}

#[tokio::test]
async fn the_allocator_trim_task_stops_on_cancellation() {
    let shutdown = CancellationToken::new();
    shutdown.cancel();

    let stopped = tokio::time::timeout(Duration::from_secs(1), allocator_trim(shutdown)).await;
    assert!(
        matches!(stopped, Ok(Ok(()))),
        "allocator trim did not stop cleanly: {stopped:?}"
    );
}

#[cfg(feature = "telemetry")]
#[test]
fn the_plain_env_carries_no_telemetry() {
    assert!(LaunchEnv::plain().telemetry.is_none());
}
