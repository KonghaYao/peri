//! direct launcher 的真实进程冒烟：同一二进制 + 隐藏 `mcp-start`，完成
//! `initialize` / `tools/list`，不依赖网络端口、SRT 或数据库。

use std::path::PathBuf;
use std::time::Duration;

use peri_sandbox::lifecycle::worker::{LaunchFailureCode, ProcessLauncher, WorkerSpec};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_peri-sandbox"))
}

fn spec(workspace: &std::path::Path) -> WorkerSpec {
    WorkerSpec {
        sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
        run_id: "run_0123456789abcdef01234567".to_owned(),
        workspace_path: workspace.to_path_buf(),
    }
}

#[tokio::test]
async fn direct_launcher_completes_initialize_and_tools_list() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let launcher = ProcessLauncher::direct_with_executable(
        binary(),
        Duration::from_secs(30),
        Duration::from_secs(5),
    );
    let launched = launcher.start_with_report(spec(&workspace)).await.unwrap();
    assert_eq!(launched.server.name, "peri");
    assert!(
        launched.tools.iter().any(|tool| tool == "Read"),
        "workspace tools should be advertised: {:?}",
        launched.tools
    );
    launched.worker.stop().await.unwrap();
}

#[tokio::test]
async fn direct_launcher_reports_a_worker_that_exits_early() {
    let false_path = PathBuf::from("/usr/bin/false");
    if !false_path.exists() {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let launcher = ProcessLauncher::direct_with_executable(
        false_path,
        Duration::from_secs(5),
        Duration::from_secs(2),
    );
    let error = launcher
        .start_with_report(spec(&workspace))
        .await
        .unwrap_err();
    assert_eq!(error.code(), LaunchFailureCode::BackendExited);
    assert!(error.message().contains("worker"));
}
