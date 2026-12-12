//! Lifecycle helpers for the shared runner; no database or engine is touched.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

#[cfg(feature = "telemetry")]
use super::LaunchEnv;
use super::{check_before_serving, stop_hosts};
use crate::actor::ChildShutdown;
use crate::bootstrap::modes::SessionHostStop;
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

    fn remaining_generations(&self) -> usize {
        0
    }
}

#[tokio::test]
async fn host_stop_reaches_the_mode_port_once() {
    let host = FakeHostStop {
        calls: AtomicUsize::new(0),
    };
    assert!(matches!(
        stop_hosts(&host).await,
        Err(BootstrapError::Shutdown(_))
    ));
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_startup_settlement_is_a_stale_turn_error() {
    let startup = Box::pin(async {
        Err(BootstrapError::StaleTurnSettlement(
            "store unavailable".to_owned(),
        ))
    });
    let lost = CancellationToken::new();
    let error = check_before_serving(startup, &lost)
        .await
        .expect_err("a failed settlement must stop the process");
    match error {
        BootstrapError::StaleTurnSettlement(reason) => assert_eq!(reason, "store unavailable"),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn a_lost_lock_aborts_startup_settlement() {
    let lock_failed = CancellationToken::new();
    lock_failed.cancel();
    let error = tokio::time::timeout(
        Duration::from_secs(1),
        check_before_serving(Box::pin(std::future::pending()), &lock_failed),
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
    let lock_failed = CancellationToken::new();
    assert!(
        check_before_serving(Box::pin(async { Ok(()) }), &lock_failed)
            .await
            .is_ok()
    );
}

#[cfg(feature = "telemetry")]
#[test]
fn the_plain_env_carries_no_telemetry() {
    assert!(LaunchEnv::plain().telemetry.is_none());
}

#[tokio::test]
async fn lock_loss_takes_priority_over_a_ready_settlement() {
    let lost = CancellationToken::new();
    lost.cancel();
    assert!(matches!(
        check_before_serving(Box::pin(async { Ok(()) }), &lost).await,
        Err(BootstrapError::ProcessLock(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn wedged_host_stop_cannot_keep_the_process_lock_forever() {
    struct Wedged;
    #[async_trait]
    impl SessionHostStop for Wedged {
        async fn stop_all(&self) -> Vec<ChildShutdown> {
            std::future::pending().await
        }

        fn remaining_generations(&self) -> usize {
            panic!("stop has not returned")
        }
    }
    let start = tokio::time::Instant::now();
    assert!(matches!(
        stop_hosts(&Wedged).await,
        Err(BootstrapError::Shutdown(_))
    ));
    assert_eq!(tokio::time::Instant::now() - start, super::HOST_STOP_BUDGET);
}

#[tokio::test]
async fn a_missing_stop_report_is_not_success_if_the_generation_remains() {
    struct Retained;
    #[async_trait]
    impl SessionHostStop for Retained {
        async fn stop_all(&self) -> Vec<ChildShutdown> {
            Vec::new()
        }
        fn remaining_generations(&self) -> usize {
            1
        }
    }
    let error = stop_hosts(&Retained)
        .await
        .expect_err("a retained generation is not closed");
    assert!(error.to_string().contains("1 resident"));
}
