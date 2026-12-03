//! Workspace write admission, serialization, and deletion barrier tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::bindings::{derive_sandbox_id, Binding, BindingsStore};
use crate::errors::{ErrorCode, SwarmError};
use crate::files::FileBridge;
use crate::lifecycle::{Manager, ManagerConfig};
use crate::test_support::FakeLauncher;

use super::{write_workspace_bytes, WriteHooks, WriteOptions};

struct Harness {
    _directory: tempfile::TempDir,
    root: PathBuf,
    manager: Arc<Manager>,
    bridge: Arc<FileBridge>,
    bindings: Arc<BindingsStore>,
    launcher: Arc<FakeLauncher>,
}

impl Harness {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let bindings = Arc::new(BindingsStore::load(&root).unwrap());
        let launcher = Arc::new(FakeLauncher::new());
        let manager = Arc::new(
            Manager::new(ManagerConfig {
                root: root.clone(),
                bindings: bindings.clone(),
                idle_ms: 0,
                launcher: launcher.clone(),
            })
            .unwrap(),
        );
        Self {
            _directory: directory,
            root,
            manager,
            bridge: Arc::new(FileBridge::default()),
            bindings,
            launcher,
        }
    }

    async fn reserve(&self, id: &str) {
        self.manager.reserve(id).await.unwrap();
    }

    fn workspace(&self, id: &str) -> PathBuf {
        self.root.join(derive_sandbox_id(id)).join("workspace")
    }

    async fn write(&self, id: &str, path: &str, bytes: &[u8]) -> Result<u64, SwarmError> {
        write_workspace_bytes(
            &self.manager,
            &self.bridge,
            id,
            path,
            bytes.to_vec(),
            WriteOptions::default(),
            None,
        )
        .await
    }
}

/// 测试用的阻塞闸门：写钩子进入时置位，直到测试释放才返回。
#[derive(Default)]
struct Gate {
    entered: AtomicBool,
    released: Mutex<bool>,
    wake: Condvar,
}

impl Gate {
    fn enter(&self) {
        self.entered.store(true, Ordering::SeqCst);
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.wake.wait(released).unwrap();
        }
    }

    fn wait_entered(&self) -> bool {
        self.entered.load(Ordering::SeqCst)
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

async fn wait_until(mut predicate: impl FnMut() -> bool) {
    for _ in 0..500 {
        if predicate() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition was not reached");
}

fn no_temporary_files(directory: &Path) -> bool {
    std::fs::read_dir(directory).unwrap().all(|entry| {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        !(name.starts_with(".peri-") && name.ends_with(".tmp"))
    })
}

#[tokio::test]
async fn writes_work_for_reserved_sandboxes_and_never_trust_the_binding_path() {
    let harness = Harness::new();
    harness.reserve("env-a").await;
    let size = harness
        .write("env-a", "/workspace/deep/nested/a.txt", b"\x00")
        .await
        .unwrap();
    assert_eq!(size, 1);
    assert!(harness
        .workspace("env-a")
        .join("deep/nested/a.txt")
        .is_file());
    assert_eq!(
        harness.launcher.starts(),
        0,
        "writing must not start a worker"
    );

    let elsewhere = harness.root.join("elsewhere").to_str().unwrap().to_owned();
    harness
        .bindings
        .record(
            "env-b",
            Binding {
                sandbox_id: derive_sandbox_id("env-b"),
                workspace_path: elsewhere,
                last_run_id: None,
                last_used_at: "2026-12-02T00:00:00.000Z".to_owned(),
            },
        )
        .await
        .unwrap();
    let error = harness
        .write("env-b", "/workspace/a.txt", b"\x00")
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::FileConflict);
    assert!(!harness.workspace("env-b").exists());
}

#[tokio::test]
async fn same_target_writes_serialize_and_the_last_writer_wins() {
    let harness = Harness::new();
    harness.reserve("env-a").await;
    let manager = Arc::clone(&harness.manager);
    let bridge = Arc::clone(&harness.bridge);
    let key = format!("{}\u{0}/workspace/hot.txt", derive_sandbox_id("env-a"));

    let gate = Arc::new(Gate::default());
    let first = tokio::spawn({
        let manager = Arc::clone(&manager);
        let bridge = Arc::clone(&bridge);
        let hook_gate = Arc::clone(&gate);
        async move {
            write_workspace_bytes(
                &manager,
                &bridge,
                "env-a",
                "/workspace/hot.txt",
                b"first".to_vec(),
                WriteOptions {
                    timeout: Duration::from_secs(15),
                    hooks: WriteHooks {
                        before_commit: Some(Box::new(move || hook_gate.enter())),
                        ..WriteHooks::default()
                    },
                },
                None,
            )
            .await
        }
    });
    wait_until(|| gate.wait_entered()).await;

    let second = tokio::spawn({
        let manager = Arc::clone(&manager);
        let bridge = Arc::clone(&bridge);
        async move {
            write_workspace_bytes(
                &manager,
                &bridge,
                "env-a",
                "/workspace/hot.txt",
                b"second".to_vec(),
                WriteOptions::default(),
                None,
            )
            .await
        }
    });
    wait_until(|| bridge.target_pending(&key) == 2).await;

    // 第二个写必须等第一个结算；否则它会先提交，再被第一个覆盖。
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!second.is_finished(), "same-target writes must serialize");
    gate.release();

    let first = first.await.unwrap().unwrap();
    let second = second.await.unwrap().unwrap();
    assert_eq!(first, 5);
    assert_eq!(second, 6);
    assert_eq!(
        std::fs::read(harness.workspace("env-a").join("hot.txt")).unwrap(),
        b"second"
    );
    assert_eq!(bridge.target_pending(&key), 0);
}

#[tokio::test]
async fn a_write_that_wins_keeps_delete_waiting_and_times_out_unknown() {
    let harness = Harness::new();
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    let manager = Arc::clone(&harness.manager);
    let bridge = Arc::clone(&harness.bridge);

    let gate = Arc::new(Gate::default());
    let writing = tokio::spawn({
        let manager = Arc::clone(&manager);
        let bridge = Arc::clone(&bridge);
        let hook_gate = Arc::clone(&gate);
        async move {
            write_workspace_bytes(
                &manager,
                &bridge,
                "env-a",
                "/workspace/slow.txt",
                b"payload".to_vec(),
                WriteOptions {
                    timeout: Duration::from_millis(50),
                    hooks: WriteHooks {
                        before_commit: Some(Box::new(move || hook_gate.enter())),
                        ..WriteHooks::default()
                    },
                },
                None,
            )
            .await
        }
    });
    wait_until(|| gate.wait_entered()).await;

    let closing = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.close("env-a", true).await })
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !closing.is_finished(),
        "close must wait for the write lease"
    );
    assert!(workspace.is_dir(), "the write still holds its directory");

    gate.release();
    let error = writing.await.unwrap().err().unwrap();
    assert_eq!(error.code(), ErrorCode::WriteOutcomeUnknown);
    assert_eq!(
        error.message(),
        "confined workspace write timed out; the file may have been committed."
    );

    let outcome = tokio::time::timeout(Duration::from_secs(5), closing)
        .await
        .expect("close resumes after the timed-out write settles")
        .unwrap()
        .unwrap();
    assert!(outcome.deleted_data);
    assert!(!workspace.exists());
    // 只有写任务真正返回（I/O 已放弃）lease 才结算；删除之后目录不得被重建。
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!workspace.exists());
    assert_eq!(harness.launcher.starts(), 0);
}

#[tokio::test]
async fn timed_out_write_removes_its_temporary_file() {
    let harness = Harness::new();
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    let manager = Arc::clone(&harness.manager);
    let bridge = Arc::clone(&harness.bridge);

    let error = write_workspace_bytes(
        &manager,
        &bridge,
        "env-a",
        "/workspace/slow.txt",
        b"payload".to_vec(),
        WriteOptions {
            timeout: Duration::from_millis(20),
            hooks: WriteHooks {
                before_commit: Some(Box::new(|| {
                    std::thread::sleep(Duration::from_millis(80));
                })),
                ..WriteHooks::default()
            },
        },
        None,
    )
    .await
    .err()
    .unwrap();
    assert_eq!(error.code(), ErrorCode::WriteOutcomeUnknown);
    assert!(!workspace.join("slow.txt").exists());
    assert!(no_temporary_files(&workspace));
}

#[tokio::test]
async fn an_aborted_write_keeps_the_delete_barrier_and_admission() {
    let harness = Harness::new();
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    let manager = Arc::clone(&harness.manager);
    let bridge = Arc::clone(&harness.bridge);
    let gate = Arc::new(Gate::default());
    let admission = bridge.admit(None).unwrap();

    let request = tokio::spawn({
        let manager = Arc::clone(&manager);
        let bridge = Arc::clone(&bridge);
        let hook_gate = Arc::clone(&gate);
        async move {
            write_workspace_bytes(
                &manager,
                &bridge,
                "env-a",
                "/workspace/cancelled.txt",
                b"payload".to_vec(),
                WriteOptions {
                    timeout: Duration::from_secs(15),
                    hooks: WriteHooks {
                        before_commit: Some(Box::new(move || hook_gate.enter())),
                        ..WriteHooks::default()
                    },
                },
                Some(admission),
            )
            .await
        }
    });
    wait_until(|| gate.wait_entered()).await;

    // 模拟客户端 RST / 上层 abort：只剩 blocked 的阻塞写。
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(
        bridge.pending_requests(),
        1,
        "aborting the HTTP future must not release the admission slot"
    );

    let closing = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.close("env-a", true).await })
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !closing.is_finished(),
        "close must still wait for the detached blocking write"
    );
    assert!(workspace.is_dir(), "the write still owns its directory");
    assert_eq!(
        bridge.pending_requests(),
        1,
        "the detached write still occupies its admission slot"
    );

    gate.release();
    let outcome = tokio::time::timeout(Duration::from_secs(5), closing)
        .await
        .expect("close resumes after the detached write settles")
        .unwrap()
        .unwrap();
    assert!(outcome.deleted_data);
    assert_eq!(bridge.pending_requests(), 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !workspace.exists(),
        "a canceled request must not recreate the workspace after delete"
    );
}

#[tokio::test]
async fn a_delete_that_wins_makes_the_later_write_404_without_recreating() {
    let harness = Harness::new();
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("old.txt"), b"old").unwrap();

    let outcome = harness.manager.close("env-a", true).await.unwrap();
    assert!(outcome.deleted_data);
    assert!(!workspace.exists());

    let error = harness
        .write("env-a", "/workspace/late.txt", b"\x00")
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::SandboxNotFound);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !workspace.exists(),
        "a lost write must not recreate the workspace"
    );
}
