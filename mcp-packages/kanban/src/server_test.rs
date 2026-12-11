//! `KanbanMcpServer` 工具面：声明顺序、tools/call 与未知工具错误。

use serde_json::{json, Value};

use super::server_test_support::{call, connect, first_text};
use crate::server::KanbanMcpServer;

#[tokio::test]
async fn kanban_server_lists_the_direct_tool_and_serves_it() {
    let directory = tempfile::tempdir().unwrap();
    let pair = connect(KanbanMcpServer::new(directory.path())).await;
    let peer = pair.peer();

    let tools = peer.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 1, "阶段 2 工具面只有 Kanban");
    assert_eq!(tools[0].name, "Kanban");
    let actions = tools[0].input_schema["properties"]["action"]["enum"]
        .as_array()
        .expect("action 枚举必须出现在 MCP schema");
    for action in [
        "create_goal",
        "add_task",
        "add_item",
        "update_goal",
        "update_task",
        "update_item",
        "get_goal",
        "list_goals",
        "query",
    ] {
        assert!(actions.iter().any(|value| value.as_str() == Some(action)));
    }

    let result = peer
        .call_tool(call(
            "Kanban",
            json!({"action": "create_goal", "title": "Wire goal", "priority": "P1"}),
        ))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "create_goal 必须成功");
    let text = first_text(&result).expect("工具结果必须带文本");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert!(body["goal"]["id"].as_str().unwrap().starts_with("goal-"));

    pair.shutdown().await;
}

#[tokio::test]
async fn kanban_server_rejects_unknown_tool_names_at_protocol_level() {
    let directory = tempfile::tempdir().unwrap();
    let pair = connect(KanbanMcpServer::new(directory.path())).await;
    let peer = pair.peer();

    match peer.call_tool(call("NotKanban", json!({}))).await {
        Err(rmcp::ServiceError::McpError(error)) => {
            assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            assert!(error.message.contains("unknown tool"));
        }
        Err(other) => panic!("期望 MCP 错误，实际：{other:?}"),
        Ok(_) => panic!("未知工具必须拒绝"),
    }

    pair.shutdown().await;
}
