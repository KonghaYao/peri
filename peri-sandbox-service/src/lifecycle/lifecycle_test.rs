use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::*;
use crate::bindings::{derive_sandbox_id, workspace_path, BindingsStore};
use crate::lifecycle::worker::LaunchFailureCode;
use crate::test_support::{FakeLauncher, StartBehaviour, StopBehaviour};

const IDLE_MS: u64 = 1_000;

struct TestClock {
    millis: AtomicI64,
}

impl TestClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            millis: AtomicI64::new(0),
        })
    }

    fn now(&self) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(self.millis.load(Ordering::SeqCst))
            .expect("test timestamp is valid")
    }

    fn advance(&self, millis: i64) {
        self.millis.fetch_add(millis, Ordering::SeqCst);
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    bindings: Arc<BindingsStore>,
    manager: Manager,
    clock: Arc<TestClock>,
}

impl Fixture {
    fn with_launcher(launcher: Arc<FakeLauncher>, idle_ms: u64) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        Self::at_root(directory, root, launcher, idle_ms)
    }

    fn at_root(
        directory: tempfile::TempDir,
        root: PathBuf,
        launcher: Arc<FakeLauncher>,
        idle_ms: u64,
    ) -> Self {
        let bindings = Arc::new(BindingsStore::load(&root).unwrap());
        let clock = TestClock::new();
        let manager = Manager::new_with_clock(
            ManagerConfig {
                root: root.clone(),
                bindings: Arc::clone(&bindings),
                idle_ms,
                launcher: launcher as Arc<dyn WorkerLauncher>,
            },
            {
                let clock = Arc::clone(&clock);
                move || clock.now()
            },
        )
        .unwrap();
        Self {
            _directory: directory,
            root,
            bindings,
            manager,
            clock,
        }
    }

    fn workspace(&self, sandbox_id: &str) -> PathBuf {
        self.root.join(sandbox_id).join("workspace")
    }
}

async fn ready_env(fixture: &Fixture, logical_env_id: &str) -> SandboxDescription {
    fixture.manager.reserve(logical_env_id).await.unwrap();
    fixture.manager.ensure(logical_env_id).await.unwrap()
}

#[tokio::test]
async fn concurrent_ensure_starts_the_worker_once() {
    let launcher = Arc::new(FakeLauncher::new().with_start_delay(Duration::from_millis(50)));
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    fixture.manager.reserve("env-a").await.unwrap();

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let manager = fixture.manager.clone();
        tasks.push(tokio::spawn(async move { manager.ensure("env-a").await }));
    }
    let mut run_ids = std::collections::HashSet::new();
    for task in tasks {
        let description = task.await.unwrap().unwrap();
        assert_eq!(description.state, SandboxState::Ready);
        run_ids.insert(description.run_id.expect("ready has a run id"));
    }
    assert_eq!(launcher.starts(), 1);
    assert_eq!(run_ids.len(), 1);
    let binding = fixture.bindings.get("env-a").await.unwrap();
    assert_eq!(
        binding.last_run_id.as_deref(),
        run_ids.iter().next().map(String::as_str)
    );
}

#[tokio::test]
async fn start_failure_cleans_up_and_records_failed() {
    let launcher = Arc::new(FakeLauncher::new());
    launcher.set_start(StartBehaviour::Fail(LaunchFailureCode::BackendExited));
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), IDLE_MS);
    fixture.manager.reserve("env-a").await.unwrap();

    let error = fixture.manager.ensure("env-a").await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::BackendExited);
    assert_eq!(error.code().status(), axum::http::StatusCode::BAD_GATEWAY);
    let description = fixture.manager.describe("env-a").await.unwrap();
    assert_eq!(description.state, SandboxState::Failed);
    assert!(description.run_id.is_none());
    let failure = description.last_error.unwrap();
    assert_eq!(failure.code, "backend_exited");
    assert!(failure.message.contains("fake backend exited"));
    // 失败不写 runId，但预留仍在，因此可以重试。
    assert!(fixture
        .bindings
        .get("env-a")
        .await
        .unwrap()
        .last_run_id
        .is_none());
    assert!(fixture.manager.can_start("env-a").await);
    assert_eq!(launcher.starts(), 1);
    assert_eq!(launcher.active(), 0);
}

#[tokio::test]
async fn idle_reclaim_keeps_data_and_requires_a_new_reservation() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), IDLE_MS);
    let ready = ready_env(&fixture, "env-a").await;
    let workspace = fixture.workspace(&ready.sandbox_id);
    assert!(workspace.is_dir());

    fixture.clock.advance(999);
    assert_eq!(
        fixture.manager.sweep_idle().await,
        SwarmIdleSweepResult::default()
    );

    fixture.clock.advance(1);
    let sweep = fixture.manager.sweep_idle().await;
    assert_eq!(sweep.reclaimed, vec!["env-a".to_owned()]);
    assert!(sweep.in_flight.is_empty());
    assert_eq!(launcher.stops(), 1);

    let stopped = fixture.manager.describe("env-a").await.unwrap();
    assert_eq!(stopped.state, SandboxState::Stopped);
    assert_eq!(stopped.run_id, ready.run_id);
    assert!(workspace.is_dir(), "idle reclaim keeps workspace data");
    let binding = fixture.bindings.get("env-a").await.unwrap();
    assert_eq!(binding.last_run_id, ready.run_id);

    // stopped + 无预留：MCP 路由按 404 处理（`ensure_for_request` 返回 None）。
    assert!(!fixture.manager.can_start("env-a").await);
    assert!(fixture
        .manager
        .ensure_for_request("env-a")
        .await
        .unwrap()
        .is_none());

    let reserved = fixture.manager.reserve("env-a").await.unwrap();
    assert_eq!(reserved.state, SandboxState::Reserved);
    assert!(reserved.run_id.is_none());
    assert!(fixture.manager.can_start("env-a").await);
    let woken = fixture
        .manager
        .ensure_for_request("env-a")
        .await
        .unwrap()
        .expect("a fresh reservation can start");
    assert_eq!(woken.state, SandboxState::Ready);
    assert_eq!(launcher.starts(), 2);
}

#[tokio::test]
async fn in_flight_request_and_tasks_prevent_reclaim() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), IDLE_MS);
    ready_env(&fixture, "env-a").await;

    let guard = fixture.manager.begin_request("env-a");
    fixture.clock.advance(5_000);
    let sweep = fixture.manager.sweep_idle().await;
    assert!(sweep.reclaimed.is_empty());
    assert_eq!(sweep.in_flight, vec!["env-a".to_owned()]);
    assert_eq!(
        fixture.manager.describe("env-a").await.unwrap().state,
        SandboxState::Ready
    );
    drop(guard);

    fixture.manager.set_tasks_busy("env-a", true);
    fixture.clock.advance(IDLE_MS as i64);
    let sweep = fixture.manager.sweep_idle().await;
    assert!(sweep.reclaimed.is_empty());
    assert_eq!(sweep.in_flight, vec!["env-a".to_owned()]);

    fixture.manager.set_tasks_busy("env-a", false);
    fixture.clock.advance(IDLE_MS as i64);
    let sweep = fixture.manager.sweep_idle().await;
    assert_eq!(sweep.reclaimed, vec!["env-a".to_owned()]);
}

#[tokio::test]
async fn restart_keeps_stopped_until_reserved_again() {
    let launcher = Arc::new(FakeLauncher::new());
    let first = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let ready = ready_env(&first, "env-a").await;

    // 新进程：同一根目录与绑定文件，但内存状态为空（first 仍持有临时目录）。
    let bindings = Arc::new(BindingsStore::load(&first.root).unwrap());
    let clock = TestClock::new();
    let second = Manager::new_with_clock(
        ManagerConfig {
            root: first.root.clone(),
            bindings: Arc::clone(&bindings),
            idle_ms: 30 * 60_000,
            launcher: Arc::clone(&launcher) as Arc<dyn WorkerLauncher>,
        },
        {
            let clock = Arc::clone(&clock);
            move || clock.now()
        },
    )
    .unwrap();
    let stopped = second.describe("env-a").await.unwrap();
    assert_eq!(stopped.state, SandboxState::Stopped);
    assert_eq!(stopped.run_id, ready.run_id);
    assert!(!second.can_start("env-a").await);
    assert!(second.ensure_for_request("env-a").await.unwrap().is_none());

    let reserved = second.reserve("env-a").await.unwrap();
    assert_eq!(reserved.state, SandboxState::Reserved);
    assert!(reserved.run_id.is_none());
    assert_eq!(reserved.sandbox_id, ready.sandbox_id);
    assert_eq!(reserved.workspace_path, ready.workspace_path);
    let woken = second
        .ensure_for_request("env-a")
        .await
        .unwrap()
        .expect("re-reserved environment restarts");
    assert_eq!(woken.state, SandboxState::Ready);
}

/// DELETE ?deleteData=true 与「已创建但尚未拿到 bindings 表锁」的 start commit
/// 并发：删除必须排在在途提交之后，不能在 forget 成功后又被写回旧绑定。
///
/// 交错固定为：提交停在拿表锁之前（内存已登记 Ready、磁盘还没有绑定）→ 取消发起
/// 启动的请求 → 并发删除 → 删除必须等提交结算后才落 forget。
#[tokio::test]
async fn delete_waits_for_a_start_commit_that_has_not_persisted_yet() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let sandbox_id = derive_sandbox_id("env-a");
    let workspace = fixture.workspace(&sandbox_id);
    fixture.manager.reserve("env-a").await.unwrap();

    let gate = fixture.bindings.commit_gate();
    gate.arm_before_lock();
    let manager = fixture.manager.clone();
    let starting = tokio::spawn(async move { manager.ensure("env-a").await });
    gate.entered().await;
    starting.abort();
    assert!(starting.await.unwrap_err().is_cancelled());
    assert!(
        fixture.bindings.get("env-a").await.is_some(),
        "the cancelled start has not persisted its binding yet"
    );

    let manager = fixture.manager.clone();
    let closing = tokio::spawn(async move { manager.close("env-a", true).await });
    // 只让出调度、不靠延时：close 若不等在途提交，会在这几个调度轮次里跑完。
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert!(
        !closing.is_finished(),
        "close must not return before the in-flight start commit settles"
    );

    gate.release();
    let outcome = closing.await.unwrap().unwrap();
    assert_eq!(
        outcome,
        CloseOutcome {
            found: true,
            closed: true,
            deleted_data: true,
        }
    );

    // 让被取消的提交有机会把它的绑定写回；修复后它在 close 返回前已结算，
    // 这里观察不到任何东西。只让出调度，不靠延时。
    let mut resurrected = None;
    for _ in 0..5_000 {
        if let Some(binding) = fixture.bindings.get("env-a").await {
            resurrected = Some(binding);
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        resurrected.is_none(),
        "a cancelled start must not write its binding back after DELETE: {resurrected:?}"
    );
    let disk = BindingsStore::load(&fixture.root).unwrap();
    assert!(disk.get("env-a").await.is_none());
    assert!(fixture.manager.describe("env-a").await.is_none());
    assert!(!workspace.exists());

    // 同一 root 上重启：旧身份不复活。
    let restarted = Manager::new(ManagerConfig {
        root: fixture.root.clone(),
        bindings: Arc::new(disk),
        idle_ms: 30 * 60_000,
        launcher: Arc::clone(&launcher) as Arc<dyn WorkerLauncher>,
    })
    .unwrap();
    assert!(restarted.describe("env-a").await.is_none());
}

#[tokio::test]
async fn a_cancelled_ensure_commits_the_binding_it_announced() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    fixture.manager.reserve("env-a").await.unwrap();

    // 精确停在「提交进行中」，再取消外层请求；不靠延时撞窗口。
    let gate = fixture.bindings.commit_gate();
    gate.arm();
    let manager = fixture.manager.clone();
    let starting = tokio::spawn(async move { manager.ensure("env-a").await });
    gate.entered().await;
    starting.abort();
    assert!(starting.await.unwrap_err().is_cancelled());
    gate.release();

    // 取消不打断提交：内存里已宣布的 Ready 状态必须同时落到磁盘。
    let ready = fixture
        .manager
        .describe("env-a")
        .await
        .expect("the started instance stays described");
    assert_eq!(ready.state, SandboxState::Ready);
    let run_id = ready.run_id.clone().expect("ready has a run id");
    let binding = fixture
        .bindings
        .get("env-a")
        .await
        .expect("the cancelled ensure still commits its binding");
    assert_eq!(
        binding.last_run_id,
        Some(run_id.clone()),
        "the announced Ready state must be persisted, not only kept in memory"
    );
    assert_eq!(binding.sandbox_id, derive_sandbox_id("env-a"));
    let disk = BindingsStore::load(&fixture.root).unwrap();
    assert_eq!(disk.get("env-a").await.as_ref(), Some(&binding));

    // 下一次普通请求不再依赖任何未提交的内存状态。
    let reserved = fixture.manager.reserve("env-a").await.unwrap();
    assert_eq!(reserved.state, SandboxState::Ready);
    assert_eq!(reserved.run_id, Some(run_id));

    // 同一 root 上重启后从磁盘读回同一身份。
    let bindings = Arc::new(BindingsStore::load(&fixture.root).unwrap());
    let restarted = Manager::new(ManagerConfig {
        root: fixture.root.clone(),
        bindings,
        idle_ms: 30 * 60_000,
        launcher: Arc::clone(&launcher) as Arc<dyn WorkerLauncher>,
    })
    .unwrap();
    let described = restarted.describe("env-a").await.unwrap();
    assert_eq!(described.sandbox_id, reserved.sandbox_id);
    assert_eq!(described.workspace_path, reserved.workspace_path);
    assert_eq!(described.run_id, reserved.run_id);
}

#[tokio::test]
async fn reserve_repairs_a_live_identity_missing_its_binding() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let ready = ready_env(&fixture, "env-a").await;
    // 制造「内存 Ready、磁盘无绑定」：提交任务未能完成时的残留状态。
    fixture.bindings.forget("env-a").await.unwrap();
    let disk = BindingsStore::load(&fixture.root).unwrap();
    assert!(disk.get("env-a").await.is_none());

    let repaired = fixture.manager.reserve("env-a").await.unwrap();
    assert_eq!(repaired.state, SandboxState::Ready);
    let disk = BindingsStore::load(&fixture.root).unwrap();
    let persisted = disk
        .get("env-a")
        .await
        .expect("reserve confirms the announced identity is persisted");
    assert_eq!(persisted.sandbox_id, ready.sandbox_id);
    assert_eq!(persisted.workspace_path, ready.workspace_path);
    assert_eq!(persisted.last_run_id, ready.run_id);
}

#[tokio::test]
async fn delete_data_controls_directory_and_binding_removal() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let ready = ready_env(&fixture, "env-a").await;
    let workspace = fixture.workspace(&ready.sandbox_id);

    let closed = fixture.manager.close("env-a", false).await.unwrap();
    assert_eq!(
        closed,
        CloseOutcome {
            found: true,
            closed: true,
            deleted_data: false,
        }
    );
    assert!(workspace.is_dir());
    let stopped = fixture.manager.describe("env-a").await.unwrap();
    assert_eq!(stopped.state, SandboxState::Stopped);
    assert_eq!(stopped.run_id, ready.run_id);

    ready_env(&fixture, "env-a").await;
    let deleted = fixture.manager.close("env-a", true).await.unwrap();
    assert_eq!(
        deleted,
        CloseOutcome {
            found: true,
            closed: true,
            deleted_data: true,
        }
    );
    assert!(!workspace.exists());
    assert!(fixture.bindings.get("env-a").await.is_none());
    assert!(fixture.manager.describe("env-a").await.is_none());

    let unknown = fixture.manager.close("env-missing", false).await.unwrap();
    assert!(!unknown.found);
    assert!(!unknown.closed);
}

#[tokio::test]
async fn unconfirmed_stop_blocks_restart_until_reserved_again() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let ready = ready_env(&fixture, "env-a").await;
    launcher.set_stop(StopBehaviour::Unconfirmed);

    let error = fixture.manager.close("env-a", false).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::StopIncomplete);
    let failed = fixture.manager.describe("env-a").await.unwrap();
    assert_eq!(failed.state, SandboxState::Failed);
    assert_eq!(failed.run_id, ready.run_id);
    let failure = failed.last_error.unwrap();
    assert_eq!(failure.code, "stop_incomplete");
    assert!(failure.message.contains("not confirmed"));

    // 不自动重启：既不能 ensure，也不会再 spawn。
    assert!(!fixture.manager.can_start("env-a").await);
    let error = fixture.manager.ensure("env-a").await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::StopIncomplete);
    assert_eq!(launcher.starts(), 1);
    assert_eq!(launcher.stops(), 1);

    launcher.set_stop(StopBehaviour::Clean);
    let reserved = fixture.manager.reserve("env-a").await.unwrap();
    assert_eq!(reserved.state, SandboxState::Reserved);
    assert!(reserved.run_id.is_none());
    assert_eq!(
        fixture.manager.ensure("env-a").await.unwrap().state,
        SandboxState::Ready
    );
    assert_eq!(launcher.starts(), 2);
}

#[tokio::test]
async fn delete_waits_for_the_workspace_write_lease() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let ready = ready_env(&fixture, "env-a").await;
    let workspace = fixture.workspace(&ready.sandbox_id);

    let lease = fixture.manager.acquire_workspace_write("env-a").await;
    let manager = fixture.manager.clone();
    let closing = tokio::spawn(async move { manager.close("env-a", true).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !closing.is_finished(),
        "close must wait for the write lease"
    );
    assert!(workspace.is_dir());
    assert_eq!(
        fixture.manager.describe("env-a").await.unwrap().state,
        SandboxState::Ready
    );

    drop(lease);
    let outcome = tokio::time::timeout(Duration::from_secs(5), closing)
        .await
        .expect("close resumes after the lease is released")
        .unwrap()
        .unwrap();
    assert!(outcome.deleted_data);
    assert!(!workspace.exists());
    assert!(fixture.bindings.get("env-a").await.is_none());
}

#[tokio::test]
async fn close_all_stops_workers_without_deleting_data() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let ready = ready_env(&fixture, "env-a").await;
    let workspace = fixture.workspace(&ready.sandbox_id);

    assert!(fixture.manager.close_all().await.is_empty());
    assert_eq!(launcher.active(), 0);
    assert!(workspace.is_dir());
    let stopped = fixture.manager.describe("env-a").await.unwrap();
    assert_eq!(stopped.state, SandboxState::Stopped);
}

#[tokio::test]
async fn reserve_does_not_create_the_workspace_or_start_a_worker() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let reserved = fixture.manager.reserve("env-a").await.unwrap();
    assert_eq!(reserved.state, SandboxState::Reserved);
    assert!(!fixture.root.join(&reserved.sandbox_id).exists());
    assert_eq!(launcher.starts(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn a_bun_shaped_binding_starts_under_the_canonical_root() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let real_root = directory.path().join("real").join("sandboxes");
    std::fs::create_dir_all(&real_root).unwrap();
    let link = directory.path().join("link");
    symlink(&real_root, &link).unwrap();
    let canonical_root = std::fs::canonicalize(&link).unwrap();
    let sandbox_id = crate::bindings::derive_sandbox_id("env-migrate");
    let bun_path = link
        .join(&sandbox_id)
        .join("workspace")
        .display()
        .to_string();
    let bindings = Arc::new(BindingsStore::load(&canonical_root).unwrap());
    bindings
        .record(
            "env-migrate",
            Binding {
                sandbox_id: sandbox_id.clone(),
                workspace_path: bun_path.clone(),
                last_run_id: Some("run_0123456789abcdef01234567".to_owned()),
                last_used_at: "2026-12-02T00:00:00.000Z".to_owned(),
            },
        )
        .await
        .unwrap();
    let launcher = Arc::new(FakeLauncher::new());
    let manager = Manager::new(ManagerConfig {
        root: canonical_root.clone(),
        bindings: Arc::clone(&bindings),
        idle_ms: 30 * 60_000,
        launcher: Arc::clone(&launcher) as Arc<dyn WorkerLauncher>,
    })
    .unwrap();

    let described = manager.describe("env-migrate").await.unwrap();
    assert_eq!(
        described.workspace_path, bun_path,
        "describe before reserve/start returns the stored Bun string"
    );

    let ready = manager.ensure("env-migrate").await.unwrap();
    assert_eq!(ready.state, SandboxState::Ready);
    assert_eq!(
        ready.workspace_path,
        canonical_root
            .join(&sandbox_id)
            .join("workspace")
            .display()
            .to_string(),
        "the worker always starts from root + sandboxId"
    );
    let stored = bindings.get("env-migrate").await.unwrap();
    assert_eq!(
        stored.workspace_path, ready.workspace_path,
        "reserve/start writes the canonical workspace path back to the binding"
    );
    assert_eq!(launcher.starts(), 1);
}

#[tokio::test]
async fn a_tampered_binding_workspace_is_rejected_before_creating_directories() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let sandbox_id = crate::bindings::derive_sandbox_id("env-tampered");
    let outside = fixture._directory.path().join("outside").join("workspace");
    fixture
        .bindings
        .record(
            "env-tampered",
            Binding {
                sandbox_id: sandbox_id.clone(),
                workspace_path: outside.display().to_string(),
                last_run_id: None,
                last_used_at: "2026-12-02T00:00:00.000Z".to_owned(),
            },
        )
        .await
        .unwrap();

    let error = fixture.manager.ensure("env-tampered").await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::BindingsInvalid);
    assert!(error.message().contains("not the managed workspace"));
    assert!(
        !outside.exists(),
        "a tampered binding must not create directories"
    );
    assert_eq!(launcher.starts(), 0);
}

/// 首写失败不能留下内存预留：重试必须真正再次写盘，恢复后才成功。
#[tokio::test]
async fn reserve_succeeds_only_after_the_binding_is_persisted() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    // 让原子替换失败：同名目录占住 bindings.json（此时文件尚不存在，即首写）。
    let path = fixture.root.join("bindings.json");
    std::fs::create_dir(&path).unwrap();

    let error = fixture.manager.reserve("env-a").await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::BindingsInvalid);
    assert!(
        fixture.manager.describe("env-a").await.is_none(),
        "a failed reserve must not project a reservation"
    );
    assert!(
        fixture.bindings.get("env-a").await.is_none(),
        "a failed reserve must not leak into the memory table"
    );

    // 重试仍走写盘路径并失败，而不是直接返回已有预留。
    let error = fixture.manager.reserve("env-a").await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::BindingsInvalid);
    assert!(fixture.manager.describe("env-a").await.is_none());
    // 失败的原子写不留下临时文件：目录仍是唯一占位者。
    let names: Vec<String> = std::fs::read_dir(&fixture.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec![crate::bindings::BINDINGS_FILE.to_owned()]);

    // 恢复后重试成功，绑定确实落盘。
    std::fs::remove_dir(&path).unwrap();
    let reserved = fixture.manager.reserve("env-a").await.unwrap();
    assert_eq!(reserved.state, SandboxState::Reserved);
    assert!(reserved.run_id.is_none());
    assert_eq!(reserved.sandbox_id, derive_sandbox_id("env-a"));
    assert_eq!(
        reserved.workspace_path,
        workspace_path(&fixture.root, &reserved.sandbox_id).unwrap()
    );
    assert_eq!(launcher.starts(), 0);
    assert!(
        !fixture.root.join(&reserved.sandbox_id).exists(),
        "reserve must not create directories"
    );
    let reloaded = BindingsStore::load(&fixture.root).unwrap();
    let stored = reloaded
        .get("env-a")
        .await
        .expect("a successful reserve persists the binding");
    assert_eq!(stored.sandbox_id, reserved.sandbox_id);
    assert_eq!(stored.workspace_path, reserved.workspace_path);
    assert!(stored.last_run_id.is_none());
}

/// 成功预留的身份来自 bindings.json：新进程读回同一 sandboxId/workspacePath。
#[tokio::test]
async fn reserved_binding_is_visible_after_a_restart() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let reserved = fixture.manager.reserve("env-a").await.unwrap();

    let bindings = Arc::new(BindingsStore::load(&fixture.root).unwrap());
    let restarted = Manager::new_with_clock(
        ManagerConfig {
            root: fixture.root.clone(),
            bindings,
            idle_ms: 30 * 60_000,
            launcher: launcher as Arc<dyn WorkerLauncher>,
        },
        Utc::now,
    )
    .unwrap();
    let read_back = restarted
        .describe("env-a")
        .await
        .expect("a reservation survives a restart");
    assert_eq!(read_back.state, SandboxState::Reserved);
    assert!(read_back.run_id.is_none());
    assert_eq!(read_back.sandbox_id, reserved.sandbox_id);
    assert_eq!(read_back.workspace_path, reserved.workspace_path);
    assert_eq!(read_back.last_used_at, reserved.last_used_at);
}

/// 在指定 runtime 的上下文中 poll 一次，但不驱动该 runtime 的调度器。
///
/// 用于固定「请求 future 已派生出 owned 提交任务，但任务尚未被调度」这一取消点：
/// 不依赖 sleep，也不给任务任何先跑的机会。
fn poll_without_driving<F: std::future::Future>(
    runtime: &tokio::runtime::Runtime,
    future: &mut std::pin::Pin<Box<F>>,
) -> std::task::Poll<F::Output> {
    let _entered = runtime.enter();
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    future.as_mut().poll(&mut context)
}

/// 在 tokio 测试的当前 runtime 上 poll 一次；任务只入队，不在这里执行。
async fn poll_pending_once<F: std::future::Future>(future: &mut std::pin::Pin<Box<F>>) -> bool {
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    matches!(future.as_mut().poll(&mut context), std::task::Poll::Pending)
}

fn current_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// 只让出调度，不靠延时；上限用于证明有界，不用于掩盖竞态。
async fn drive_queued_tasks() {
    for _ in 0..1_000 {
        tokio::task::yield_now().await;
    }
}

fn restart_manager(root: &Path, launcher: Arc<FakeLauncher>) -> (Manager, Arc<BindingsStore>) {
    let bindings = Arc::new(BindingsStore::load(root).unwrap());
    let manager = Manager::new(ManagerConfig {
        root: root.to_path_buf(),
        bindings: Arc::clone(&bindings),
        idle_ms: 30 * 60_000,
        launcher: launcher as Arc<dyn WorkerLauncher>,
    })
    .unwrap();
    (manager, bindings)
}

/// A：取消一次 reserve（其补写任务已派生但未运行）后并发 DELETE。
///
/// DELETE 成功后不得被迟到的写入复活：同进程 describe、磁盘与重启后 describe 都
/// 必须为空。旧实现把 record 交给 detached 任务，只按 bindings 表锁排序，因此
/// forget 可以先完成，record 再把旧绑定写回。
#[test]
fn a_cancelled_reserve_cannot_resurrect_the_binding_after_delete() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let first = current_thread_runtime();
    let second = current_thread_runtime();
    first.block_on(async {
        fixture.manager.reserve("env-a").await.unwrap();
    });
    // 保留内存 Reservation、移除磁盘绑定：下一次 reserve 会走「按描述补写」。
    first.block_on(async {
        fixture.bindings.forget("env-a").await.unwrap();
    });
    assert!(first.block_on(fixture.bindings.get("env-a")).is_none());

    let manager = fixture.manager.clone();
    let mut reserve = Box::pin(manager.reserve("env-a"));
    assert!(poll_without_driving(&first, &mut reserve).is_pending());
    drop(reserve);

    let outcome = second
        .block_on(fixture.manager.close("env-a", true))
        .unwrap();
    assert_eq!(
        outcome,
        CloseOutcome {
            found: true,
            closed: false,
            deleted_data: true,
        }
    );

    // 让被取消请求留下的 owned 提交任务结算；它必须看到删除代际并放弃。
    first.block_on(drive_queued_tasks());

    assert!(
        second.block_on(fixture.bindings.get("env-a")).is_none(),
        "the cancelled reserve must not write its binding back into memory"
    );
    assert!(
        second.block_on(fixture.manager.describe("env-a")).is_none(),
        "DELETE must leave no projection for the environment"
    );
    let disk = second
        .block_on(async { BindingsStore::load(&fixture.root) })
        .unwrap();
    assert!(
        second.block_on(disk.get("env-a")).is_none(),
        "the cancelled reserve must not write its binding back to disk"
    );
    let (restarted, _) = restart_manager(&fixture.root, Arc::clone(&launcher));
    assert!(
        second.block_on(restarted.describe("env-a")).is_none(),
        "a restart must not restore the deleted binding"
    );
}

/// B：对已运行环境 ensure（运行路径只补写绑定）时取消，再并发 DELETE。
///
/// 旧实现的运行路径 `persist_binding` 不取提交锁，迟到的 record 在 forget 之后
/// 把旧 `runId` 写回；修复后它在删除代际前被丢弃。
#[test]
fn b_cancelled_running_ensure_cannot_resurrect_the_binding_after_delete() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    let first = current_thread_runtime();
    let second = current_thread_runtime();
    first.block_on(async {
        fixture.manager.reserve("env-a").await.unwrap();
        fixture.manager.ensure("env-a").await.unwrap();
    });
    let ready = first
        .block_on(fixture.bindings.get("env-a"))
        .expect("ready binding");
    assert!(ready.last_run_id.is_some());

    let manager = fixture.manager.clone();
    let mut ensure = Box::pin(manager.ensure("env-a"));
    assert!(poll_without_driving(&first, &mut ensure).is_pending());
    drop(ensure);

    let outcome = second
        .block_on(fixture.manager.close("env-a", true))
        .unwrap();
    assert_eq!(
        outcome,
        CloseOutcome {
            found: true,
            closed: true,
            deleted_data: true,
        }
    );

    first.block_on(drive_queued_tasks());

    assert!(
        second.block_on(fixture.bindings.get("env-a")).is_none(),
        "the cancelled ensure must not write the old run id back into memory"
    );
    assert!(
        second.block_on(fixture.manager.describe("env-a")).is_none(),
        "DELETE must leave no projection for the environment"
    );
    let disk = second
        .block_on(async { BindingsStore::load(&fixture.root) })
        .unwrap();
    assert!(
        second.block_on(disk.get("env-a")).is_none(),
        "the cancelled ensure must not write the old run id back to disk"
    );
    let (restarted, _) = restart_manager(&fixture.root, Arc::clone(&launcher));
    assert!(
        second.block_on(restarted.describe("env-a")).is_none(),
        "a restart must not restore the deleted binding"
    );
}

/// C：两次 ensure 的请求都在 owned 提交任务创建后立刻取消（任务尚未调度）。
///
/// 旧实现在 `commit_start` 里先启动 worker、再 await 提交锁：第二个请求会在拿到
/// 锁之前被取消，已启动的 worker 随 future 一起被丢弃（没有 stop/settle）。修复
/// 后 worker 只在该任务持有提交锁并通过代际校验后启动，取消只丢掉等待结果。
#[tokio::test]
async fn c_a_cancelled_start_never_abandons_a_worker() {
    let launcher = Arc::new(FakeLauncher::new());
    let fixture = Fixture::with_launcher(Arc::clone(&launcher), 30 * 60_000);
    fixture.manager.reserve("env-a").await.unwrap();

    let manager = fixture.manager.clone();
    let mut first = Box::pin(manager.ensure("env-a"));
    assert!(poll_pending_once(&mut first).await);
    drop(first);

    let manager = fixture.manager.clone();
    let mut second = Box::pin(manager.ensure("env-a"));
    assert!(poll_pending_once(&mut second).await);
    drop(second);

    // 两个请求都只留下 owned 提交任务；取消不会让任何已启动的 worker 失去所有者。
    let mut ready = None;
    for _ in 0..1_000 {
        if let Some(description) = fixture.manager.describe("env-a").await {
            if description.state == SandboxState::Ready {
                ready = Some(description);
                break;
            }
        }
        tokio::task::yield_now().await;
    }
    let ready = ready.expect("a cancelled ensure still commits the started instance");
    assert_eq!(launcher.starts(), 1, "only one worker may be started");
    assert_eq!(launcher.stops(), 0);
    assert_eq!(launcher.active(), 1);

    let outcome = fixture.manager.close("env-a", true).await.unwrap();
    assert!(outcome.deleted_data);
    assert_eq!(launcher.stops(), 1, "close stops the committed worker");
    assert_eq!(launcher.active(), 0);
    assert!(fixture.manager.describe("env-a").await.is_none());
    assert!(ready.run_id.is_some());
}
