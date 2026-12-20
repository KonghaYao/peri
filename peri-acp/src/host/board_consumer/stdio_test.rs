//! Real ACP assembly, vb child process, agent executor and loopback model.
use super::coordinator_harness;
use serde_json::{json, Value};
use std::time::Duration;

#[tokio::test]
#[serial_test::serial]
#[ignore = "requires PERI_BOARD_BIN pointing to an MCP-capable vb binary"]
async fn board_stdio_runs_one_worker_and_reports_its_result() {
    let workspace = tempfile::tempdir().unwrap();
    let _home = crate::host::requests::tests::HomeDirGuard::set(workspace.path());
    let harness = coordinator_harness(&workspace).await;
    let id = &harness.thread_id;
    let env = harness.sessions.lock().await[id]
        .environment
        .clone()
        .unwrap();
    let pool = env.cfg.mcp_pool.as_ref().unwrap().clone();
    let mode = harness
        .cfg
        .session_manager
        .coordinator_mode_for(id)
        .unwrap();
    let raw = pool
        .call_board_tool(
            "task_create",
            json!({"channel":"work","text":"Test the loopback model","assignee":"peri"}),
        )
        .await
        .unwrap();
    let task = serde_json::from_str::<Value>(&raw).unwrap();
    let task_id = task["task"]["id"].as_str().unwrap();
    mode.track_board_task(task_id, task["task"]["version"].as_u64().unwrap());
    tokio::time::timeout(Duration::from_secs(25), async {
        while mode.has_board_task(task_id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("missing Board completion notification");
    let raw = pool
        .call_board_tool("read", json!({"id":task_id,"limit":1}))
        .await
        .unwrap();
    let thread = serde_json::from_str::<Value>(&raw).unwrap();
    assert_eq!(thread["message"]["task"]["state"], "completed", "{thread}");
    assert_eq!(thread["message"]["task"]["result"], "recovered");
    assert!(!raw.contains("proof"));
    harness._mock.assert_async().await;

    let mut states = harness.sessions.lock().await;
    crate::host::requests::session_lifecycle::handle_close(
        &json!({"sessionId":id}),
        &harness.cfg,
        &mut states,
    )
    .await
    .unwrap();
    assert!(!env.board_consumer_ready());
}
