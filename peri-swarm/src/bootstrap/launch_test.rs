//! Lifecycle helpers for the shared runner; no database or engine is touched.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{allocator_trim, stop_hosts, LaunchEnv};
use crate::actor::ChildShutdown;
use crate::bootstrap::modes::SessionHostStop;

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
async fn the_allocator_trim_task_stops_on_cancellation() {
    let shutdown = CancellationToken::new();
    shutdown.cancel();

    let stopped = tokio::time::timeout(Duration::from_secs(1), allocator_trim(shutdown)).await;
    assert!(
        matches!(stopped, Ok(Ok(()))),
        "allocator trim did not stop cleanly: {stopped:?}"
    );
}

#[cfg(feature = "full")]
#[test]
fn the_plain_env_carries_no_telemetry() {
    assert!(LaunchEnv::plain().telemetry.is_none());
}
