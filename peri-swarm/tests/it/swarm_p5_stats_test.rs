//! Swarm 65 P5 S3：Mini/Cluster 生命周期计数与快照基线。
//!
//! 这里用真实的进程内 ACP 宿主和模型 stub，装配与 `assemble_mini` 等价的按键
//! 目录（一个共享计数器集合）以及与 Cluster `per_activation` 等价的单键执行者。
//! 断言只读计数与目录 gauge：不打开 PostgreSQL，也不启动 Rivet engine。
//!
//! ```sh
//! ulimit -n 4096
//! ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_p5_stats
//! ```

use std::time::Duration;

use tokio_util::sync::CancellationToken;

#[cfg(feature = "rivet")]
use peri_swarm::actor::service::AcpSwarmService;
use peri_swarm::actor::service::{LocalOptions, LocalSessionDirectory, SessionFactory};
#[cfg(feature = "rivet")]
use peri_swarm::bootstrap::ClusterStatsSource;
use peri_swarm::bootstrap::MiniStatsSource;
use peri_swarm::domain::{EventCursor, GapReason, ItemOrder, LogicalId, SessionState, TurnsWindow};
use peri_swarm::observability::{gap_index, LifecycleCounters, Mode, StatsSource};
use peri_swarm::service::SessionCommands;

use super::*;

struct MiniHarness {
    directory: Arc<LocalSessionDirectory>,
    counters: LifecycleCounters,
    stub: Arc<StubModel>,
    shutdown: CancellationToken,
    idle_task: Option<tokio::task::JoinHandle<()>>,
    workspace: tempfile::TempDir,
}

async fn mini_harness(idle_after: Option<Duration>) -> MiniHarness {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let counters = LifecycleCounters::new();
    let factory = SessionFactory::per_activation_counted(
        Arc::clone(&store),
        service_config(&base_url, &workspace),
        None,
        counters.clone(),
    );
    let directory = match idle_after {
        Some(idle) => LocalSessionDirectory::with_idle(
            factory,
            Arc::clone(&store),
            LocalOptions {
                idle_after: Some(idle),
                idle_retry: Duration::from_millis(100),
                retire_grace: Duration::from_secs(5),
                ..LocalOptions::default()
            },
        ),
        None => Arc::new(LocalSessionDirectory::new(factory, Arc::clone(&store))),
    };
    let shutdown = CancellationToken::new();
    let idle_task = idle_after.map(|_| {
        let directory = Arc::clone(&directory);
        let token = shutdown.clone();
        tokio::spawn(async move {
            directory
                .run_idle_sessions(token)
                .await
                .expect("idle scheduler");
        })
    });
    MiniHarness {
        directory,
        counters,
        stub,
        shutdown,
        idle_task,
        workspace,
    }
}

impl MiniHarness {
    fn cwd(&self) -> std::path::PathBuf {
        self.workspace.path().to_path_buf()
    }

    async fn stop(self) {
        self.shutdown.cancel();
        if let Some(task) = self.idle_task {
            let _ = task.await;
        }
        self.directory
            .shutdown_all_and_settle(Duration::from_secs(5))
            .await;
    }
}

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

async fn wait_for<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if check().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_turn_completed(directory: &LocalSessionDirectory, logical: &LogicalId) {
    wait_for("the turn terminal", || async {
        directory
            .list_turns(
                logical,
                TurnsWindow {
                    order: ItemOrder::Desc,
                    after: None,
                    limit: 10,
                },
            )
            .await
            .map(|turns| turns.data.iter().any(|turn| turn.status == "completed"))
            .unwrap_or(false)
    })
    .await;
}

async fn wait_session_idle(directory: &LocalSessionDirectory, logical: &LogicalId) {
    wait_for("the session to become idle", || async {
        directory
            .get_session(logical)
            .await
            .is_ok_and(|view| view.state == SessionState::Idle)
    })
    .await;
}

fn baseline(counters: &LifecycleCounters) -> bool {
    let snapshot = counters.snapshot();
    snapshot.live_hosts == 0
        && snapshot.active_turns == 0
        && snapshot.subscribers == 0
        && snapshot.waiting_init == 0
        && snapshot.managed_tasks == 0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mini_create_read_delete_returns_every_gauge_to_baseline() {
    let harness = mini_harness(None).await;
    let logical = id("agent-p5-stats-mini");
    assert!(baseline(&harness.counters), "the process starts at zero");
    assert_eq!(harness.directory.stats().entries, 0);

    let created = harness
        .directory
        .create_session(create_command(&logical, &harness.cwd(), Some("hello")))
        .await
        .expect("create");
    assert!(created.created);
    assert_eq!(harness.directory.stats().entries, 1, "one resident key");
    assert_eq!(harness.counters.snapshot().live_hosts, 1, "one live host");
    assert!(harness.counters.snapshot().turns_started_total >= 1);
    assert_eq!(harness.stub.main_calls(), 1);

    harness
        .directory
        .get_session(&logical)
        .await
        .expect("a read keeps the generation");

    let subscription = harness
        .directory
        .subscribe(&logical, EventCursor::START)
        .await
        .expect("subscribe");
    assert_eq!(harness.counters.snapshot().subscribers, 1);
    drop(subscription);
    assert_eq!(
        harness.counters.snapshot().subscribers,
        0,
        "dropping the stream releases the subscriber lease"
    );

    wait_turn_completed(&harness.directory, &logical).await;
    wait_session_idle(&harness.directory, &logical).await;
    harness
        .directory
        .delete_session(&logical)
        .await
        .expect("delete");

    wait_for("a zero baseline", || async {
        baseline(&harness.counters) && harness.directory.stats().entries == 0
    })
    .await;
    let stats = harness.directory.stats();
    assert_eq!(stats.entries, 0);
    assert_eq!(stats.live, 0);
    assert_eq!(stats.armed_deadlines, 0);
    let counters = harness.counters.snapshot();
    assert_eq!(
        counters.turns_started_total, counters.turns_finished_total,
        "every started turn finished"
    );
    assert_eq!(
        counters.gaps_by_reason[gap_index(GapReason::Deleted)],
        1,
        "delete ends the generation with one gap"
    );
    assert_eq!(counters.anomalies, 0);

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mini_idle_retirement_returns_the_directory_to_baseline() {
    let harness = mini_harness(Some(Duration::from_secs(1))).await;
    let logical = id("agent-p5-stats-idle");
    harness
        .directory
        .create_session(create_command(&logical, &harness.cwd(), None))
        .await
        .expect("create");
    assert_eq!(harness.directory.stats().entries, 1);
    assert!(
        harness.directory.stats().armed_deadlines >= 1,
        "the entry arms at least one idle deadline"
    );
    assert_eq!(harness.counters.snapshot().live_hosts, 1);

    wait_for("the idle retirement", || async {
        let stats = harness.directory.stats();
        stats.entries == 0
            && stats.armed_deadlines == 0
            && harness.counters.snapshot().live_hosts == 0
    })
    .await;
    let counters = harness.counters.snapshot();
    assert_eq!(counters.idle_retired_total(), 1, "{counters:?}");
    assert_eq!(counters.stop_unconfirmed_total(), 0);
    assert_eq!(counters.active_turns, 0);
    assert_eq!(counters.subscribers, 0);

    harness.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mini_stats_source_reports_directory_gauges() {
    let harness = mini_harness(None).await;
    let source = MiniStatsSource::new(Arc::clone(&harness.directory), harness.counters.clone());
    assert_eq!(source.mode(), Mode::Mini);
    let directory = source.directory().expect("Mini reports a directory");
    assert_eq!(directory.resident_keys, 0);
    assert_eq!(directory.generations, 0);

    harness.stop().await;
}

#[cfg(feature = "rivet")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cluster_style_executor_counts_return_to_zero() {
    let (base_url, _stub) = start_stub().await;
    clear_telemetry_env();
    let workspace = tempfile::tempdir().expect("workspace");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let counters = LifecycleCounters::new();
    let factory = SessionFactory::per_activation_counted(
        Arc::clone(&store),
        service_config(&base_url, &workspace),
        None,
        counters.clone(),
    );
    let logical = id("agent-p5-stats-cluster");
    let service = Arc::new(factory.executor(logical.clone()));

    let created = service
        .create_session(create_command(&logical, workspace.path(), Some("hello")))
        .await
        .expect("create");
    assert!(created.created);
    assert_eq!(counters.snapshot().live_hosts, 1);

    wait_service_turn_completed(&service, &logical).await;
    wait_service_idle(&service, &logical).await;
    wait_for("the slot to clear", || async {
        counters.snapshot().active_turns == 0
    })
    .await;
    service.delete_session(&logical).await.expect("delete");

    wait_for("zeroed cluster counters", || async { baseline(&counters) }).await;
    let snapshot = counters.snapshot();
    assert_eq!(snapshot.live_hosts, 0);
    assert_eq!(snapshot.active_turns, 0);
    assert_eq!(snapshot.subscribers, 0);
    assert_eq!(snapshot.waiting_init, 0);
    assert_eq!(snapshot.managed_tasks, 0);
    assert_eq!(snapshot.anomalies, 0);
    assert_eq!(snapshot.gaps_by_reason[gap_index(GapReason::Deleted)], 1);

    let source = ClusterStatsSource::new(counters.clone());
    assert_eq!(source.mode(), Mode::Cluster);
    assert!(source.directory().is_none(), "Cluster has no directory");
}

#[cfg(feature = "rivet")]
async fn wait_service_idle(service: &AcpSwarmService, logical: &LogicalId) {
    wait_for("the session to become idle", || async {
        service
            .get_session(logical)
            .await
            .is_ok_and(|view| view.state == SessionState::Idle)
    })
    .await;
}

#[cfg(feature = "rivet")]
async fn wait_service_turn_completed(service: &AcpSwarmService, logical: &LogicalId) {
    wait_for("the turn terminal", || async {
        service
            .list_turns(
                logical,
                TurnsWindow {
                    order: ItemOrder::Desc,
                    after: None,
                    limit: 10,
                },
            )
            .await
            .map(|turns| turns.data.iter().any(|turn| turn.status == "completed"))
            .unwrap_or(false)
    })
    .await;
}

/// Engine-backed sleep/destroy accounting belongs to P6; this slice never
/// starts an engine.
#[cfg(feature = "rivet")]
#[tokio::test]
#[ignore = "requires a running Rivet engine; P6 owns the multi-replica matrix"]
async fn cluster_engine_stop_counters_are_ignored_here() {}
