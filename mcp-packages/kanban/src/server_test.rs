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
        "create_task",
        "add_item",
        "update_task",
        "update_item",
        "get_task",
        "query",
    ] {
        assert!(actions.iter().any(|value| value.as_str() == Some(action)));
    }
    assert_eq!(actions.len(), 6);
    assert!(tools[0].input_schema["properties"].get("goal_id").is_none());

    let result = peer
        .call_tool(call(
            "Kanban",
            json!({"action": "create_task", "title": "Wire task", "priority": "P1"}),
        ))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "create_task 必须成功");
    let text = first_text(&result).expect("工具结果必须带文本");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert!(body["task"]["id"].as_str().unwrap().starts_with("task-"));

    pair.shutdown().await;
}

#[tokio::test]
async fn cancelled_request_does_not_start_a_board_write() {
    use rmcp::model::{CallToolRequestParams, CallToolResponse, ServerConfig};
    use rmcp::service::{RequestContext, RoleServer};
    use rmcp::{ErrorData, ServerHandler};

    struct Cancelled(KanbanMcpServer);

    impl ServerHandler for Cancelled {
        fn get_info(&self) -> ServerConfig {
            self.0.get_info()
        }

        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            context.ct.cancel();
            self.0.call_tool(request, context).await
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let pair = connect(Cancelled(KanbanMcpServer::new(directory.path()))).await;
    let result = pair
        .peer()
        .call_tool(call(
            "Kanban",
            json!({"action": "create_task", "title": "Cancelled"}),
        ))
        .await;
    assert!(matches!(
        result,
        Err(rmcp::ServiceError::McpError(error)) if error.message.contains("kanban request cancelled")
    ));
    pair.shutdown().await;
    assert!(!directory.path().join(".peri").exists());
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
