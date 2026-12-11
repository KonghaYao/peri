//! `KanbanMcpServer` 真实 duplex 链路：`_meta` 归属透传与资源读取。

use rmcp::model::{MetaObject, RequestMetaObject};
use serde_json::{json, Value};

use super::server_test_support::{call, call_with_meta, connect, first_text, read_json};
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

async fn create_goal(
    peer: &rmcp::service::Peer<rmcp::RoleClient>,
    title: &str,
    meta: Option<RequestMetaObject>,
) -> String {
    let arguments = json!({"action": "create_goal", "title": title});
    let params = match meta {
        Some(meta) => call_with_meta("Kanban", arguments, meta),
        None => call("Kanban", arguments),
    };
    let result = peer.call_tool(params).await.unwrap();
    assert_ne!(result.is_error, Some(true), "create_goal 必须成功");
    let text = first_text(&result).expect("create_goal 必须返回文本");
    let body: Value = serde_json::from_str(&text).unwrap();
    body["goal"]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn invocation_meta_session_owns_created_goals() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_path_buf();
    let pair = connect(KanbanMcpServer::new(&root)).await;
    let peer = pair.peer();
    let store = KanbanStore::new(&root);

    let owned = create_goal(
        &peer,
        "Owned goal",
        Some(invocation_meta(Some("session-wire-1"))),
    )
    .await;
    let goal = store.load_goal(&owned).unwrap();
    assert_eq!(goal.owner_session.as_deref(), Some("session-wire-1"));

    // 普通 MCP 客户端不传 `_meta`：归属留空，不 panic。
    let anonymous = create_goal(&peer, "Anonymous goal", None).await;
    let goal = store.load_goal(&anonymous).unwrap();
    assert_eq!(goal.owner_session, None);

    // 资源读取经同一连接可见两块 goal。
    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], true);
    assert_eq!(snapshot["snapshot"]["goals"].as_array().unwrap().len(), 2);

    pair.shutdown().await;
}
