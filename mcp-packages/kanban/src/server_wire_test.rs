//! `KanbanMcpServer` 真实 duplex 链路：`_meta` 归属透传与资源读取。

use rmcp::model::{MetaObject, RequestMetaObject};
use serde_json::{json, Value};

use super::server_test_support::{call, call_json, call_with_meta, connect, first_text, read_json};
use crate::server::{KanbanMcpServer, KANBAN_SNAPSHOT_URI};
use crate::store::KanbanStore;

fn invocation_meta(session_id: Option<&str>) -> RequestMetaObject {
    let mut invocation = serde_json::Map::new();
    if let Some(session_id) = session_id {
        invocation.insert(
            "initiatorSessionId".to_string(),
            Value::String(session_id.to_string()),
        );
    }
    let mut fields = serde_json::Map::new();
    fields.insert("peri.invocation".to_string(), Value::Object(invocation));
    RequestMetaObject(MetaObject(fields))
}

async fn create_task(
    peer: &rmcp::service::Peer<rmcp::RoleClient>,
    title: &str,
    meta: Option<RequestMetaObject>,
) -> String {
    let arguments = json!({"action": "create_task", "title": title});
    let params = match meta {
        Some(meta) => call_with_meta("Kanban", arguments, meta),
        None => call("Kanban", arguments),
    };
    let result = peer.call_tool(params).await.unwrap();
    assert_ne!(result.is_error, Some(true), "create_task 必须成功");
    let text = first_text(&result).expect("create_task 必须返回文本");
    let body: Value = serde_json::from_str(&text).unwrap();
    body["task"]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn workspace_connections_exchange_task_progress_through_the_kanban_tool() {
    let directory = tempfile::tempdir().unwrap();
    let first = connect(KanbanMcpServer::new(directory.path())).await;
    let second = connect(KanbanMcpServer::new(directory.path())).await;
    let created = call_json(
        &first.peer(),
        "Kanban",
        json!({
            "action": "create_task",
            "title": "Help text",
            "notes": "docs/brief.md",
            "acceptance": ["Help lists new flag"],
        }),
    )
    .await;
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let view = json!({"action": "get_task", "view": "full", "task_id": task_id});
    let task = call_json(&second.peer(), "Kanban", view.clone()).await;
    assert_eq!(task["task"]["notes"], "docs/brief.md");
    assert_eq!(task["task"]["items"][0]["text"], "Help lists new flag");
    call_json(
        &second.peer(),
        "Kanban",
        json!({
            "action": "update_task", "task_id": task_id,
            "result": "See reports/cli.txt"
        }),
    )
    .await;
    let updated = call_json(&first.peer(), "Kanban", view).await;
    assert_eq!(updated["task"]["result"], "See reports/cli.txt");

    let separate = tempfile::tempdir().unwrap();
    let other = connect(KanbanMcpServer::new(separate.path())).await;
    let isolated = call_json(&other.peer(), "Kanban", json!({"action": "query"})).await;
    assert_eq!(isolated["total"], 0);
    other.shutdown().await;
    second.shutdown().await;
    first.shutdown().await;
}

#[tokio::test]
async fn invocation_meta_session_owns_created_tasks() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_path_buf();
    let pair = connect(KanbanMcpServer::new(&root)).await;
    let peer = pair.peer();
    let store = KanbanStore::new(&root);

    let owned = create_task(
        &peer,
        "Owned task",
        Some(invocation_meta(Some("session-wire-1"))),
    )
    .await;
    let task = store.load_task(&owned).unwrap();
    assert_eq!(task.owner_session.as_deref(), Some("session-wire-1"));

    // 普通 MCP 客户端不传 `_meta`：归属留空，不 panic。
    let anonymous = create_task(&peer, "Anonymous task", None).await;
    let task = store.load_task(&anonymous).unwrap();
    assert_eq!(task.owner_session, None);

    // 资源读取经同一连接可见两张 task。
    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], true);
    assert_eq!(snapshot["snapshot"]["tasks"].as_array().unwrap().len(), 2);

    pair.shutdown().await;
}

#[tokio::test]
async fn late_acceptance_over_mcp_cannot_change_another_connections_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let owner = connect(KanbanMcpServer::new(directory.path())).await;
    let reviewer = connect(KanbanMcpServer::new(directory.path())).await;
    let peer = owner.peer();
    let created = call_json(
        &peer,
        "Kanban",
        json!({
            "action":"create_task", "title":"Proof", "acceptance":["Check assumptions"]
        }),
    )
    .await;
    let id = &created["task"]["id"];
    let mut launch = json!({"action":"update_task", "task_id":id, "status":"ready"});
    call_json(&peer, "Kanban", launch.clone()).await;
    launch["status"] = json!("running");
    launch["executor_task_id"] = json!("bg-a");
    launch["child_thread_id"] = json!("child-a");
    launch["expected_attempts"] = json!(0);
    call_json(&peer, "Kanban", launch).await;
    let before = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    let item = &before["snapshot"]["tasks"][0]["items"][0]["id"];
    let stale = reviewer
        .peer()
        .call_tool(call(
            "Kanban",
            json!({
                "action":"update_item", "task_id":id, "item_id":item,
                "status":"done", "expected_attempts":0
            }),
        ))
        .await
        .unwrap();
    assert_eq!(stale.is_error, Some(true));
    assert!(first_text(&stale).unwrap().contains("expected_attempts"));
    assert_eq!(read_json(&peer, KANBAN_SNAPSHOT_URI).await, before);
    reviewer.shutdown().await;
    owner.shutdown().await;
}
