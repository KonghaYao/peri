//! `kanban/snapshot` endpoint：beta 门、会话准入、双层任务与派生字段。
//!
//! 夹具走生产 `session/new`：`coordinator-v1` 从会话目录 `.peri/settings.json` 投影并
//! 冻结，端点的冻结门与命令/中间件共用同一权威判定。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use peri_mcp_kanban::types::{
    new_item_id, new_task_id, Item, ItemStatus, Priority, Task, TaskStatus,
};
use peri_mcp_kanban::KanbanStore;
use serde_json::{json, Value};
use serial_test::serial;

use crate::host::requests::tests::{HomeDirGuard, MockTransport};
use crate::host::AcpServerConfig;
use crate::host::SessionState;

const TS: &str = "2026-12-10T02:30:00Z";

type Transport = Arc<dyn crate::transport::AcpTransport>;

fn write_settings(target: &Path, kanban_enabled: bool) {
    let betas = if kanban_enabled {
        r#""coordinator-v1":true"#
    } else {
        ""
    };
    std::fs::create_dir_all(target.join(".peri")).unwrap();
    std::fs::write(
        target.join(".peri/settings.json"),
        format!(
            r#"{{"config":{{"active_alias":"sonnet","providers":[{{"id":"test","type":"openai","apiKey":"key","models":{{"sonnet":"model"}}}}],"betas":{{{betas}}}}}}}"#
        ),
    )
    .unwrap();
}

fn write_settings_with_meta(target: &Path, kanban_enabled: bool, meta_harness: &str) {
    let betas = if kanban_enabled {
        r#""coordinator-v1":true"#
    } else {
        ""
    };
    std::fs::create_dir_all(target.join(".peri")).unwrap();
    std::fs::write(
        target.join(".peri/settings.json"),
        format!(
            r#"{{"config":{{"active_alias":"sonnet","providers":[{{"id":"test","type":"openai","apiKey":"key","models":{{"sonnet":"model"}}}}],"betas":{{{betas}}},"meta_harness":{meta_harness}}}}}"#
        ),
    )
    .unwrap();
}

fn write_settings_with_legacy_key(target: &Path) {
    std::fs::create_dir_all(target.join(".peri")).unwrap();
    std::fs::write(
        target.join(".peri/settings.json"),
        r#"{"config":{"active_alias":"sonnet","providers":[{"id":"test","type":"openai","apiKey":"key","models":{"sonnet":"model"}}],"betas":{"kanban-v1":true}}}"#,
    )
    .unwrap();
}

async fn server_config(tmp: &tempfile::TempDir, startup: String) -> AcpServerConfig {
    let config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config("test", "openai", "key", "model"),
    );
    let provider = crate::provider::LlmProvider::from_config(&config).unwrap();
    let mut cfg = crate::host::requests::tests::make_server_config(config, provider, tmp).await;
    cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: startup,
        bare: false,
        drive_cron_tick: false,
        mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
        capabilities: Default::default(),
    });
    cfg
}

/// 建生产会话并返回 `(cfg, sessions, sessionId, transport)`。
async fn session_fixture(
    tmp: &tempfile::TempDir,
    kanban_enabled: bool,
) -> (
    AcpServerConfig,
    HashMap<String, SessionState>,
    String,
    Transport,
) {
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    write_settings(&target, kanban_enabled);
    let cfg = server_config(tmp, startup.to_string_lossy().into_owned()).await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();
    (cfg, sessions, id, transport)
}

fn sample_tasks() -> (Task, Task) {
    let first = new_task_id();
    let second = new_task_id();
    let waiting_id = second.clone();
    let running = Task {
        id: first.clone(),
        title: "Running task".to_string(),
        status: TaskStatus::Running,
        priority: Priority::P0,
        created: TS.to_string(),
        updated: TS.to_string(),
        owner_session: None,
        assignee: Some("coder".to_string()),
        depends_on: Vec::new(),
        attempts: 2,
        executor_task_id: None,
        child_thread_id: None,
        verifier_task_id: None,
        result: None,
        reason: None,
        description: Some("task description".to_string()),
        notes: None,
        items: vec![Item {
            id: new_item_id(),
            text: "acceptance one".to_string(),
            status: ItemStatus::Done,
        }],
    };
    let waiting = Task {
        id: waiting_id,
        title: "Waiting task".to_string(),
        status: TaskStatus::Pending,
        priority: Priority::P2,
        created: TS.to_string(),
        updated: TS.to_string(),
        owner_session: None,
        assignee: None,
        depends_on: vec![first],
        attempts: 0,
        executor_task_id: None,
        child_thread_id: None,
        verifier_task_id: None,
        result: None,
        reason: None,
        description: None,
        notes: None,
        items: vec![Item {
            id: new_item_id(),
            text: "acceptance two".to_string(),
            status: ItemStatus::Pending,
        }],
    };
    (running, waiting)
}

async fn workspace_root(cfg: &AcpServerConfig, session_id: &str) -> std::path::PathBuf {
    crate::host::workspace::validate_expected(cfg, session_id, None)
        .await
        .unwrap()
        .root
}

fn init_git_repo(path: &Path) {
    let run_git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run_git(&["init", "--quiet"]);
    run_git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "--allow-empty",
        "-m",
        "initial",
        "--quiet",
    ]);
}

/// 等待会话 MCP 池把 `peri` 单出口连接到可读状态；首次快照在池 pending 时返回
/// `-32603`，面板按 2s 轮询恢复，端测用更短间隔等待。
async fn wait_for_snapshot(
    cfg: &AcpServerConfig,
    sessions: &mut HashMap<String, SessionState>,
    session_id: &str,
    transport: &Transport,
) -> Value {
    for _ in 0..600 {
        match crate::host::requests::handle_request(
            "kanban/snapshot",
            &json!({"sessionId": session_id}),
            cfg,
            sessions,
            transport,
        )
        .await
        {
            Ok(value) => return value,
            Err(error) if error.code == -32603 => {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(error) => panic!("kanban/snapshot 意外失败: {error:?}"),
        }
    }
    panic!("会话 MCP 池未在期限内就绪");
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_returns_task_list_when_flag_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;
    let root = workspace_root(&cfg, &id).await;
    let (running, waiting) = sample_tasks();
    let running_id = running.id.clone();
    let waiting_id = waiting.id.clone();
    let board = vec![running, waiting];
    let store = KanbanStore::new(&root);
    for task in &board {
        store.save_task(&board, task).unwrap();
    }

    let value = wait_for_snapshot(&cfg, &mut sessions, &id, &transport).await;
    assert!(value["revision"].as_u64().unwrap() > 0);
    assert!(value.get("goals").is_none());
    let tasks = value["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["id"], running_id, "P0 任务排在前面");
    assert_eq!(tasks[0]["status"], "running");
    assert_eq!(tasks[0]["priority"], "P0");
    assert_eq!(tasks[0]["updated"], TS);
    assert_eq!(tasks[0]["staleDispatch"], true);
    assert_eq!(tasks[0]["items"][0]["status"], "done");
    assert_eq!(tasks[1]["id"], waiting_id);
    assert_eq!(
        tasks[1]["blockedBy"][0], running_id,
        "pending task blocked by unfinished dependency"
    );

    // 同一内容必须得到稳定 revision。
    let again = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(again["revision"], value["revision"]);
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_rejects_goal_id_with_invalid_params() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;
    wait_for_snapshot(&cfg, &mut sessions, &id, &transport).await;

    for params in [
        json!({"sessionId": id, "goalId": format!("goal-{}", uuid::Uuid::now_v7())}),
        json!({"sessionId": id, "goalId": "not-a-goal"}),
        json!({"sessionId": id, "goalId": null}),
    ] {
        let error = crate::host::requests::handle_request(
            "kanban/snapshot",
            &params,
            &cfg,
            &mut sessions,
            &transport,
        )
        .await
        .expect_err("goalId must be rejected");
        assert_eq!(error.code, -32602);
        assert_eq!(error.message, "goalId is no longer supported");
    }
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_flag_off_returns_kanban_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, false).await;

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("flag off must not expose the board");
    assert_eq!(error.code, -32601);
    assert_eq!(error.message, "kanban_disabled");
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_missing_session_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let cfg = server_config(
        &tmp,
        tmp.path().join("startup").to_string_lossy().into_owned(),
    )
    .await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": "missing-session"}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("unknown session must be rejected");
    assert_eq!(error.code, -32602);
    assert_eq!(error.message, "session not found");
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_empty_board_has_zero_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;

    let value = wait_for_snapshot(&cfg, &mut sessions, &id, &transport).await;
    assert_eq!(value["revision"], 0);
    assert_eq!(value["tasks"], json!([]));
    assert!(value.get("goals").is_none());
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_ignores_legacy_goal_files() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;
    wait_for_snapshot(&cfg, &mut sessions, &id, &transport).await;
    let root = workspace_root(&cfg, &id).await;
    let directory = root.join(".peri/kanban");
    std::fs::create_dir_all(&directory).unwrap();
    let legacy_name = format!("goal-{}.md", uuid::Uuid::now_v7());
    std::fs::write(
        directory.join(&legacy_name),
        "# Goal: legacy\n\n- version: 1\n",
    )
    .unwrap();

    let value = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("旧 goal 文件应被静默忽略");
    assert_eq!(value["revision"], 0);
    assert_eq!(value["tasks"], json!([]));
    assert!(directory.join(&legacy_name).exists());
}

/// cwd 子目录会话：看板写入宿主解析的 workspace root，而不是会话 cwd。
#[tokio::test]
#[serial]
async fn kanban_tool_writes_workspace_root_for_subdirectory_session() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let root = tmp.path().join("repo");
    let nested = root.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    write_settings(&root, true);
    write_settings(&nested, true);
    init_git_repo(&root);
    let cfg = server_config(
        &tmp,
        tmp.path().join("startup").to_string_lossy().into_owned(),
    )
    .await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": nested.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("subdirectory session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();
    wait_for_snapshot(&cfg, &mut sessions, &id, &transport).await;

    let environment = sessions[&id]
        .environment
        .as_ref()
        .expect("session environment");
    environment
        .cfg
        .mcp_pool
        .as_ref()
        .expect("session MCP pool")
        .call_instance_tool(
            "kanban",
            "Kanban",
            json!({"action": "create_task", "title": "Root board"}),
            None,
        )
        .await
        .expect("kanban tool must succeed");

    assert!(
        root.join(".peri/kanban").exists(),
        "看板必须写 workspace root"
    );
    assert!(
        !nested.join(".peri/kanban").exists(),
        "子目录会话不得创建独立看板"
    );
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_explicit_capability_close_returns_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    write_settings_with_meta(&target, true, r#"{"kanban":false}"#);
    let cfg = server_config(&tmp, startup.to_string_lossy().into_owned()).await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("explicit kanban close must disable the endpoint");
    assert_eq!(error.code, -32601);
    assert_eq!(error.message, "kanban_disabled");
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_workspace_close_disables_dependent_capability() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    write_settings_with_meta(&target, true, r#"{"workspace":false}"#);
    let cfg = server_config(&tmp, startup.to_string_lossy().into_owned()).await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("workspace close must transitively disable kanban");
    assert_eq!(error.code, -32601);
    assert_eq!(error.message, "kanban_disabled");
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_malformed_task_keeps_structured_error_and_redacts() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;
    wait_for_snapshot(&cfg, &mut sessions, &id, &transport).await;
    let root = workspace_root(&cfg, &id).await;
    let task_id = new_task_id();
    let file_name = format!("{task_id}.md");
    let contents = format!(
        "# Task: redaction\n\n- id: {task_id}\n- status: pending\n- created: {TS}\n- updated: {TS}\n\
         # PRIVATE-NOTE-TEXT\n"
    );
    let directory = root.join(".peri/kanban");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join(&file_name), contents).unwrap();

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("malformed board must fail");
    assert_eq!(error.code, -32603);
    assert_eq!(error.message, "kanban task file is malformed");
    let data = error.data.expect("结构化错误必须保留 path/line/kind");
    assert_eq!(data["kind"], "parse_error");
    assert!(data["path"].as_str().unwrap().ends_with(&file_name));
    assert!(data["line"].as_u64().is_some());
    assert!(!error.message.contains("PRIVATE-NOTE-TEXT"));
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_bare_session_returns_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    write_settings(&target, true);
    let mut cfg = server_config(&tmp, startup.to_string_lossy().into_owned()).await;
    cfg.workspace_assembly.as_mut().unwrap().bare = true;
    assert!(cfg.workspace_assembly.as_ref().unwrap().bare);
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("bare session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();
    assert!(
        sessions[&id]
            .frozen
            .as_ref()
            .unwrap()
            .meta_harness()
            .disabled_middlewares
            .contains("kanban"),
        "bare 冻结必须关闭 kanban: {:?}",
        sessions[&id]
            .frozen
            .as_ref()
            .unwrap()
            .meta_harness()
            .disabled_middlewares
    );

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("bare session must disable kanban");
    assert_eq!(error.code, -32601);
    assert_eq!(error.message, "kanban_disabled");
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_mcp_closed_returns_disabled_and_keeps_todo() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    write_settings_with_meta(&target, true, r#"{"McpMiddleware":false}"#);
    let cfg = server_config(&tmp, startup.to_string_lossy().into_owned()).await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();

    let frozen = sessions[&id].frozen.as_ref().expect("frozen");
    let disabled = &frozen.meta_harness().disabled_middlewares;
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(
        !disabled.contains("TodoMiddleware"),
        "MCP 关闭时 Todo 必须保留: {disabled:?}"
    );
    assert!(!crate::session::coordinator_beta_enabled(frozen));

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("McpMiddleware=false must disable kanban endpoint");
    assert_eq!(error.code, -32601);
    assert_eq!(error.message, "kanban_disabled");
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_builtin_mcp_closed_returns_disabled_and_keeps_todo() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    write_settings(&target, true);
    let mut cfg = server_config(&tmp, startup.to_string_lossy().into_owned()).await;
    cfg.workspace_assembly
        .as_mut()
        .unwrap()
        .capabilities
        .builtin_mcp = false;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();

    let frozen = sessions[&id].frozen.as_ref().expect("frozen");
    let disabled = &frozen.meta_harness().disabled_middlewares;
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(
        !disabled.contains("TodoMiddleware"),
        "builtin_mcp 关闭时 Todo 必须保留: {disabled:?}"
    );
    assert!(!crate::session::coordinator_beta_enabled(frozen));

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("builtin_mcp=false must disable kanban endpoint");
    assert_eq!(error.code, -32601);
    assert_eq!(error.message, "kanban_disabled");
}

#[tokio::test]
#[serial]
async fn legacy_kanban_v1_fixture_enables_snapshot_and_coordinator() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    write_settings_with_legacy_key(&target);
    let cfg = server_config(&tmp, startup.to_string_lossy().into_owned()).await;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("legacy flag session/new must succeed");
    let id = created["sessionId"].as_str().unwrap().to_string();

    let frozen = sessions[&id].frozen.as_ref().expect("frozen");
    assert!(
        frozen
            .v2_frozen()
            .beta_flags
            .is_enabled(peri_acp_types::beta_flags::COORDINATOR_V1),
        "旧键必须在冻结快照中归一化为新键"
    );
    assert!(crate::session::coordinator_beta_enabled(frozen));

    let value = wait_for_snapshot(&cfg, &mut sessions, &id, &transport).await;
    assert_eq!(value["revision"], 0);
    assert_eq!(value["tasks"], json!([]));
}
