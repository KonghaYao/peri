//! Lifecycle helpers for the shared runner; no database or engine is touched.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{spawn_allocator_trim, stop_hosts, task_end, wait_any, BootstrapError, LaunchEnv};
use crate::actor::ChildShutdown;
use crate::bootstrap::modes::{NamedTask, SessionHostStop};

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

#[tokio::test]
async fn wait_any_reports_the_finished_task_and_its_failure_channel() {
    let mut tasks = vec![
        NamedTask::new(
            "slow",
            BootstrapError::Gateway,
            tokio::spawn(async { std::future::pending::<Result<(), String>>().await }),
        ),
        NamedTask::new(
            "fast",
            BootstrapError::Registry,
            tokio::spawn(async { Err::<(), String>("boom".to_owned()) }),
        ),
    ];

    let exit = wait_any(&mut tasks).await;
    assert_eq!(exit.index, 1);
    assert_eq!(exit.component, "fast");
    match (exit.failure)(task_end(exit.component, exit.result)) {
        BootstrapError::Registry(reason) => assert_eq!(reason, "boom"),
        other => panic!("expected the Registry channel, got {other:?}"),
    }
    tasks[0].handle.abort();
}

#[tokio::test]
async fn no_mode_tasks_leaves_the_signal_branch_as_the_only_exit() {
    let mut tasks: Vec<NamedTask> = Vec::new();
    let waited = tokio::time::timeout(Duration::from_millis(20), wait_any(&mut tasks)).await;
    assert!(waited.is_err(), "an empty task list must stay pending");
}

#[tokio::test]
async fn the_allocator_trim_task_stops_on_cancellation() {
    let shutdown = CancellationToken::new();
    let mut task = spawn_allocator_trim(shutdown.clone());
    shutdown.cancel();

    let stopped = tokio::time::timeout(Duration::from_secs(1), &mut task).await;
    match stopped {
        Ok(Ok(Ok(()))) => {}
        other => panic!("allocator trim did not stop cleanly: {other:?}"),
    }
}

#[cfg(feature = "full")]
#[test]
fn the_plain_env_carries_no_telemetry() {
    assert!(LaunchEnv::plain().telemetry.is_none());
}
