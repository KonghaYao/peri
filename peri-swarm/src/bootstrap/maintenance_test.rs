//! 维护任务的定时、取消与“不补跑”语义；不打开数据库。

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::*;
use crate::observability::{DirectorySnapshot, LimitsSnapshot, Mode, StatsSource};

struct FakeStats {
    directory: Option<DirectorySnapshot>,
}

impl StatsSource for FakeStats {
    fn directory(&self) -> Option<DirectorySnapshot> {
        self.directory
    }

    fn mode(&self) -> Mode {
        Mode::Mini
    }
}

fn options(stats_interval: Option<Duration>) -> MaintenanceOptions {
    MaintenanceOptions {
        stats_interval,
        trim_interval: ALLOCATOR_TRIM_INTERVAL,
        limits: LimitsSnapshot {
            max_initializing: Some(32),
            max_init_waiters: Some(128),
            channel_capacity: 256,
            max_subscriptions: 32,
            maintenance_trim_secs: ALLOCATOR_TRIM_INTERVAL.as_secs(),
            stats_interval_secs: stats_interval.map(|interval| interval.as_secs()),
        },
    }
}

fn maintenance(stats_interval: Option<Duration>) -> Arc<Maintenance> {
    Arc::new(Maintenance::new(
        Arc::new(FakeStats {
            directory: Some(DirectorySnapshot::default()),
        }),
        LifecycleCounters::new(),
        None,
        #[cfg(feature = "telemetry")]
        None,
        options(stats_interval),
    ))
}

fn snapshots(maintenance: &Maintenance) -> u64 {
    maintenance.snapshots.load(Ordering::Relaxed)
}

fn trims(maintenance: &Maintenance) -> u64 {
    maintenance.trims.load(Ordering::Relaxed)
}

/// The trim itself runs on the blocking pool; poll until it has been observed.
async fn wait_for_trims(maintenance: &Maintenance, expected: u64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while trims(maintenance) < expected {
        assert!(
            std::time::Instant::now() < deadline,
            "trim {expected} did not run"
        );
        std::thread::sleep(Duration::from_millis(1));
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn periodic_snapshots_follow_the_interval() {
    let maintenance = maintenance(Some(Duration::from_secs(60)));
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let maintenance = Arc::clone(&maintenance);
        let shutdown = shutdown.clone();
        async move { maintenance.run(shutdown).await }
    });
    // Let the task arm its deadlines before the clock moves.
    tokio::task::yield_now().await;

    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    assert_eq!(snapshots(&maintenance), 1);

    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    assert_eq!(snapshots(&maintenance), 2);

    shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(1), task).await;
    assert!(
        matches!(stopped, Ok(Ok(Ok(())))),
        "maintenance did not stop"
    );
}

#[tokio::test]
async fn cancellation_stops_without_waiting_for_the_next_tick() {
    let maintenance = maintenance(Some(Duration::from_secs(3_600)));
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let maintenance = Arc::clone(&maintenance);
        let shutdown = shutdown.clone();
        async move { maintenance.run(shutdown).await }
    });
    shutdown.cancel();

    let stopped = tokio::time::timeout(Duration::from_secs(1), task).await;
    assert!(
        matches!(stopped, Ok(Ok(Ok(())))),
        "cancellation must end the maintenance loop: {stopped:?}"
    );
    assert_eq!(snapshots(&maintenance), 0, "no snapshot is owed on cancel");
}

#[tokio::test(start_paused = true)]
async fn a_missed_trim_tick_is_not_replayed() {
    let maintenance = maintenance(None);
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let maintenance = Arc::clone(&maintenance);
        let shutdown = shutdown.clone();
        async move { maintenance.run(shutdown).await }
    });
    tokio::task::yield_now().await;

    // Three trim periods pass while the task was not polled: only one trim
    // runs, the two missed ticks are dropped.
    tokio::time::advance(ALLOCATOR_TRIM_INTERVAL * 3).await;
    wait_for_trims(&maintenance, 1).await;

    tokio::time::advance(ALLOCATOR_TRIM_INTERVAL).await;
    wait_for_trims(&maintenance, 2).await;

    shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(1), task).await;
    assert!(
        matches!(stopped, Ok(Ok(Ok(())))),
        "maintenance did not stop"
    );
}

#[tokio::test]
async fn the_shutdown_snapshot_is_written_once_by_the_caller() {
    let maintenance = maintenance(Some(Duration::from_secs(3_600)));
    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let maintenance = Arc::clone(&maintenance);
        let shutdown = shutdown.clone();
        async move { maintenance.run(shutdown).await }
    });
    shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
    assert_eq!(snapshots(&maintenance), 0, "the loop never logs on exit");

    maintenance.log_snapshot("shutdown");
    assert_eq!(snapshots(&maintenance), 1);
}

#[test]
fn a_snapshot_reads_directory_gauges_and_limits() {
    let maintenance = maintenance(None);
    let snapshot = maintenance.snapshot();
    assert_eq!(snapshot.mode, Mode::Mini);
    assert_eq!(snapshot.scheduling.resident_keys, Some(0));
    assert_eq!(snapshot.limits.max_initializing, Some(32));
    assert_eq!(snapshot.limits.maintenance_trim_secs, 600);
    assert_eq!(snapshot.limits.stats_interval_secs, None);
    assert_eq!(
        snapshot.pools.state_store, None,
        "no state pool in this test"
    );
}
