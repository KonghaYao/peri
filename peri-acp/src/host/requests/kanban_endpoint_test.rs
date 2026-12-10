//! `kanban/snapshot` endpoint：beta 门、会话准入、goal 选择与派生字段。
//!
//! 夹具走生产 `session/new`：`kanban-v1` 从会话目录 `.peri/settings.json` 投影并
//! 冻结，端点的冻结门与命令/中间件共用同一权威判定。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use peri_middlewares::kanban::types::{
    new_goal_id, new_item_id, new_task_id, Goal, GoalStatus, Item, ItemStatus, Priority, Task,
    TaskStatus,
};
use peri_middlewares::kanban::KanbanStore;
use serde_json::json;
use serial_test::serial;

use crate::host::requests::tests::{HomeDirGuard, MockTransport};
use crate::host::AcpServerConfig;
use crate::host::SessionState;

const TS: &str = "2026-12-10T02:30:00Z";

type Transport = Arc<dyn crate::transport::AcpTransport>;

fn write_settings(target: &Path, kanban_enabled: bool) {
    let betas = if kanban_enabled {
        r#""kanban-v1":true"#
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

async fn server_config(tmp: &tempfile::TempDir, startup: String) -> AcpServerConfig {
    let config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config("test", "openai", "key", "model"),
    );
    let provider = crate::provider::LlmProvider::from_config(&config).unwrap();
    let mut cfg = crate::host::requests::tests::make_server_config(config, provider, tmp).await;
    cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: startup,
        bare: true,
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

fn sample_goal() -> (Goal, String, String) {
    let first = new_task_id();
    let second = new_task_id();
    let waiting_id = second.clone();
    let goal = Goal {
        version: 1,
        title: "Snapshot goal".to_string(),
        id: new_goal_id(),
        status: GoalStatus::Active,
        priority: Priority::P1,
        created: TS.to_string(),
        updated: TS.to_string(),
        owner_session: None,
        description: Some("board description".to_string()),
        tasks: vec![
            Task {
                id: first.clone(),
                title: "Running task".to_string(),
                status: TaskStatus::Running,
                priority: Priority::P0,
                assignee: Some("coder".to_string()),
                depends_on: Vec::new(),
                attempts: 2,
                executor_task_id: None,
                child_thread_id: None,
                verifier_task_id: None,
                result: None,
                reason: None,
                description: None,
                notes: None,
                items: vec![Item {
                    id: new_item_id(),
                    text: "acceptance one".to_string(),
                    status: ItemStatus::Done,
                }],
            },
            Task {
                id: second,
                title: "Waiting task".to_string(),
                status: TaskStatus::Pending,
                priority: Priority::P2,
                assignee: None,
                depends_on: vec![first.clone()],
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
            },
        ],
    };
    (goal, first, waiting_id)
}

async fn workspace_root(cfg: &AcpServerConfig, session_id: &str) -> std::path::PathBuf {
    crate::host::workspace::validate_expected(cfg, session_id, None)
        .await
        .unwrap()
        .root
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_returns_goal_tree_when_flag_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;
    let root = workspace_root(&cfg, &id).await;
    let (goal, running_id, waiting_id) = sample_goal();
    KanbanStore::new(&root).save_goal(&goal).unwrap();

    let value = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("kanban/snapshot must succeed");
    assert!(value["revision"].as_u64().unwrap() > 0);
    assert_eq!(value["goals"][0]["title"], "Snapshot goal");
    assert_eq!(value["goals"][0]["status"], "active");
    assert_eq!(value["goals"][0]["priority"], "P1");
    assert_eq!(value["goals"][0]["tasks"][0]["id"], running_id);
    assert_eq!(value["goals"][0]["tasks"][0]["staleDispatch"], true);
    assert_eq!(value["goals"][0]["tasks"][0]["items"][0]["status"], "done");
    assert_eq!(value["goals"][0]["tasks"][1]["id"], waiting_id);
    assert_eq!(
        value["goals"][0]["tasks"][1]["blockedBy"][0], running_id,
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

    let single = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id, "goalId": &goal.id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("goalId selects one goal");
    assert_eq!(single["goals"].as_array().unwrap().len(), 1);
    assert_eq!(single["goals"][0]["id"], goal.id);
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
async fn kanban_snapshot_invalid_goal_id_keeps_structured_error() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;

    let error = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id, "goalId": "not-a-goal"}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("malformed goal id must be rejected");
    assert_eq!(error.code, -32602);
    assert_eq!(error.data.as_ref().unwrap()["kind"], "invalid_argument");
}

#[tokio::test]
#[serial]
async fn kanban_snapshot_empty_board_has_zero_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;

    let value = crate::host::requests::handle_request(
        "kanban/snapshot",
        &json!({"sessionId": id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("empty board is not an error");
    assert_eq!(value["revision"], 0);
    assert_eq!(value["goals"], json!([]));
}
