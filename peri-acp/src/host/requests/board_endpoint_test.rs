//! Validate Board admission and the actual session MCP projection.
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use serial_test::serial;

use crate::host::requests::tests::{start_session_server_loop, HomeDirGuard, MockTransport};
use crate::host::AcpServerConfig;
use crate::host::SessionState;
use crate::transport::AcpTransport;

type Transport = Arc<dyn crate::transport::AcpTransport>;

fn write_settings(target: &Path, board_enabled: bool) {
    let betas = if board_enabled {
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
    board_enabled: bool,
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
    write_settings(&target, board_enabled);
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

#[tokio::test]
#[serial]
async fn board_tasks_flag_off_returns_board_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, sessions, id, _) = session_fixture(&tmp, false).await;
    let (client, task) = start_session_server_loop(cfg, sessions).await;
    for method in ["board/tasks", "board/activity", "board/history"] {
        let error = client
            .send_request(method, json!({"sessionId": id}))
            .await
            .expect_err("flag off must not expose the board");
        assert_eq!(error.code, -32601);
        assert_eq!(error.message, "board_disabled");
    }
    client.close();
    task.await.unwrap();
}

#[tokio::test]
#[serial]
async fn board_tasks_missing_session_is_rejected() {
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
        "board/tasks",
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
#[ignore = "requires the external rs-board binary at PERI_BOARD_BIN"]
async fn board_tasks_uses_session_pool_and_checks_closing() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, mut sessions, id, transport) = session_fixture(&tmp, true).await;
    let params = json!({"sessionId":id});
    sessions.get_mut(&id).unwrap().close_in_flight = 1;
    let error = crate::host::requests::handle_request(
        "board/reply",
        &params,
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("reject new requests while close waits for a turn");
    assert_eq!(error.message, "session is closing");
    sessions.get_mut(&id).unwrap().close_in_flight = 0;
    // Assign to a different profile so the background consumer cannot race
    // this read/reply/control scenario into a model turn.
    let pool = sessions[&id]
        .environment
        .as_ref()
        .unwrap()
        .cfg
        .mcp_pool
        .clone()
        .unwrap();
    let (client, task) = start_session_server_loop(cfg, sessions).await;
    let result = client
        .send_request("board/tasks", params)
        .await
        .expect("verified coordinator session reads native tasks over stdio MCP");
    assert_eq!(result["tasks"], json!([]));
    let created = pool
        .call_board_tool(
            "task_create",
            json!({
                "channel":"work","text":"Inspect the release","assignee":"inspector"
            }),
        )
        .await
        .unwrap();
    let created: serde_json::Value = serde_json::from_str(&created).unwrap();
    let root = created["task"]["id"].as_str().unwrap();
    pool.call_board_tool(
        "task_update",
        json!({"id":root,"action":"block","reason":"waiting"}),
    )
    .await
    .unwrap();

    let tasks = client
        .send_request("board/tasks", json!({"sessionId":id,"state":"open"}))
        .await
        .unwrap();
    assert_eq!(tasks["tasks"][0]["id"], root);
    assert_eq!(tasks["tasks"][0]["reason"], "waiting");
    assert!(tasks["tasks"][0].get("proof").is_none());
    let thread_params = json!({"sessionId":id,"taskId":root});
    let activity = client
        .send_request("board/activity", thread_params.clone())
        .await;
    if tasks["overview"].is_object() {
        let filtered = client
            .send_request("board/tasks", json!({"sessionId":id,"state":"completed"}))
            .await
            .unwrap();
        assert_eq!(filtered["tasks"], json!([]));
        assert_eq!(filtered["overview"]["counts"]["blocked"], 1);
        assert_eq!(filtered["overview"]["attention"][0]["id"], root);
        let activity = activity.unwrap();
        assert_eq!(activity["events"][0]["taskId"], root);
        assert_eq!(activity["events"][0]["kind"], "task.blocked");
        assert_eq!(activity["events"][0]["text"], "waiting");
    } else {
        assert_eq!(activity.unwrap_err().message, "board_upgrade_required");
    }
    let absent = client
        .send_request("board/history", thread_params.clone())
        .await
        .expect_err("viewing a task must not initialize a worker session");
    assert_eq!(absent.message, "board_not_found");
    let write =
        json!({"sessionId":id,"taskId":root,"text":"Review complete","requestId":"human-1"});
    for _ in 0..2 {
        let reply = client
            .send_request("board/reply", write.clone())
            .await
            .unwrap();
        assert_eq!(reply, json!({"accepted":true}));
    }
    let thread = client
        .send_request("board/thread", thread_params.clone())
        .await
        .unwrap();
    assert_eq!(thread["messages"][0]["id"], root);
    assert_eq!(thread["task"]["id"], root);
    assert_eq!(thread["task"]["reason"], "waiting");
    assert_eq!(
        thread["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["text"] == "Review complete")
            .count(),
        1
    );
    let ack = client
        .send_request("board/unblock", thread_params)
        .await
        .unwrap();
    assert_eq!(ack, json!({"accepted":true}));
    client.close();
    task.await.unwrap();
}

#[tokio::test]
#[serial]
#[ignore = "requires the external rs-board binary at PERI_BOARD_BIN"]
async fn board_history_pages_a_cold_sqlite_child_and_rechecks_ownership() {
    use peri_acp_types::messages::BaseMessage;
    use peri_acp_types::session_resources::ChildSnapshot;
    use peri_acp_types::store::{InheritedContext, PersistedPayload};

    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeDirGuard::set(tmp.path());
    let (cfg, sessions, id, _) = session_fixture(&tmp, true).await;
    let env = Arc::clone(sessions[&id].environment.as_ref().unwrap());
    let created = env
        .cfg
        .mcp_pool
        .as_ref()
        .unwrap()
        .call_board_tool(
            "task_create",
            json!({"channel":"work","text":"Check result","assignee":"inspector"}),
        )
        .await
        .unwrap();
    let created: serde_json::Value = serde_json::from_str(&created).unwrap();
    let root = created["task"]["id"].as_str().unwrap();
    let directory = env.board_input().unwrap().dir.join("workers");
    let child = super::new_session_id();
    let resources = &env.cfg.session_resources;
    let workspace = resources
        .resolve_workspace(&tmp.path().join("target"))
        .await
        .unwrap();
    let frozen = super::frozen_snapshot_bytes(&env.cfg, &id).await.unwrap();
    let mut target = super::bound_input(&child, &workspace, frozen);
    target.meta.parent_thread_id = Some(id.clone());
    target.meta.hidden = true;
    target.meta.title = Some(format!("workflow:board:task:{root}"));
    resources
        .save_child(&ChildSnapshot {
            target,
            parent_id: id.clone(),
            root_id: id.clone(),
            inherited: InheritedContext::default(),
        })
        .await
        .unwrap();
    resources
        .append_history(
            &child,
            &[
                PersistedPayload::Message(BaseMessage::human("first")),
                PersistedPayload::Message(BaseMessage::ai("second")),
                PersistedPayload::Message(BaseMessage::tool_result("tool", "private result")),
                PersistedPayload::Message(BaseMessage::ai("latest")),
            ],
        )
        .await
        .unwrap();
    std::fs::create_dir_all(&directory).unwrap();
    let bind = |owner: &str| {
        let binding = json!({
            "thread_id":child, "task_id":root, "epoch":1, "initialized":true,
            "parent_id":owner, "created_at":created["task"]["createdAt"],
            "started_at":"2026-12-20T01:02:03Z","finished_at":"2026-12-20T01:02:04Z"
        });
        std::fs::write(directory.join(format!("{root}.json")), binding.to_string()).unwrap();
    };
    bind(&id);
    assert!(!sessions.contains_key(&child));
    let (client, task) = start_session_server_loop(cfg, sessions).await;
    let mut request = json!({"sessionId":id,"taskId":root,"limit":2});
    let opened = client
        .send_request("board/history", request.clone())
        .await
        .unwrap();
    assert_eq!(opened["messages"].as_array().unwrap().len(), 1);
    assert_eq!(opened["messages"][0]["text"], "latest");
    assert!(!opened.to_string().contains("private result"));
    request["cursor"] = opened["cursor"].clone();
    assert!(request["cursor"].is_string());
    super::append_human_message(&env.cfg, &child, "after open").await;
    let page = client
        .send_request("board/history", request.clone())
        .await
        .unwrap();
    assert_eq!(page["messages"][0]["text"], "first");
    assert_eq!(page["messages"][1]["text"], "second");
    assert!(page["cursor"].is_null());
    bind("foreign");
    let denied = client
        .send_request("board/history", request)
        .await
        .unwrap_err();
    assert_eq!(denied.message, "board_forbidden");
    client.close();
    task.await.unwrap();
}
