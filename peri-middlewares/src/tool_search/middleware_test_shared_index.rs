//! Host 级 ToolSearchIndex 共享缓存的跨 face 隔离测试。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::RwLock;
use peri_agent::middleware::r#trait::Middleware;
use peri_agent::tools::BaseTool;

use crate::tool_search::{ToolSearchIndex, ToolSearchMiddleware};

use super::{LocalToolsState, MockTool, TOOL_INVOKE_NAME, TOOL_SEARCH_NAME};

fn full_face_tools() -> peri_agent::agent::stages::SharedToolMap {
    let mut tools = BTreeMap::new();
    for (name, tool) in [
        (
            TOOL_SEARCH_NAME,
            Arc::new(
                MockTool::new("ToolSearch", "meta search")
                    .with_direct()
                    .with_namespace("meta"),
            ) as Arc<dyn BaseTool>,
        ),
        (
            TOOL_INVOKE_NAME,
            Arc::new(
                MockTool::new("ToolInvoke", "meta invoke")
                    .with_direct()
                    .with_namespace("meta"),
            ),
        ),
        (
            "Kanban",
            Arc::new(MockTool::new("Kanban", "workspace board").with_direct()),
        ),
        (
            "Read",
            Arc::new(
                MockTool::new("Read", "read file")
                    .with_direct()
                    .with_prompt_declaration("READ-DECLARATION {{name}}"),
            ),
        ),
        (
            "mcp__peri__monitor_start",
            Arc::new(
                MockTool::new("mcp__peri__monitor_start", "start a monitor").with_mcp_identity(
                    "peri",
                    "monitor_start",
                    Some("peri"),
                ),
            ),
        ),
        (
            "mcp__peri__cron_list",
            Arc::new(
                MockTool::new("mcp__peri__cron_list", "list cron tasks").with_mcp_identity(
                    "peri",
                    "cron_list",
                    Some("peri"),
                ),
            ),
        ),
        ("goal", Arc::new(MockTool::new("goal", "session goal"))),
    ] {
        tools.insert(name.to_string(), tool);
    }
    Arc::new(RwLock::new(tools))
}

async fn search_result_count(tool: &Arc<dyn BaseTool>, query: &str) -> usize {
    let output = tool
        .invoke(
            serde_json::json!({"query": query}),
            peri_agent::tools::ToolContext::new(&[], "/tmp"),
        )
        .await
        .expect("ToolSearch query must execute");
    let value: serde_json::Value = serde_json::from_str(&output).expect("search result JSON");
    value["results"].as_array().expect("results array").len()
}

/// Host 级 `ToolSearchIndex` 是共享缓存，但模型面必须按当前会话的
/// per-turn request index 回答：先建未过滤索引，再请求 Coordinator face，
/// 普通会话之后的请求仍只能看到自己的完整面。
#[tokio::test]
async fn shared_host_index_does_not_leak_across_faces() {
    let host_index = Arc::new(ToolSearchIndex::new());
    let normal_a = ToolSearchMiddleware::new(
        Arc::clone(&host_index),
        Arc::new(RwLock::new(BTreeMap::new())),
    );

    // 普通会话先建未过滤索引（host 缓存此时含 cron）。
    let local_a1 = full_face_tools();
    normal_a
        .before_agent(&mut LocalToolsState::new(Arc::clone(&local_a1)))
        .await
        .unwrap();
    assert_eq!(
        host_index.search("select:mcp__peri__cron_list", 10).len(),
        1
    );
    let search_a1 = local_a1.read()[TOOL_SEARCH_NAME].description().to_string();
    assert!(
        search_a1.contains("capabilities like MCP tools, cron scheduling, etc."),
        "普通会话 ToolSearch 必须保持 main 文案: {search_a1}"
    );

    // Coordinator face 使用同一个 host index，但模型面只拿允许项。
    let active = Arc::new(AtomicBool::new(true));
    let coordinator = {
        let flag = Arc::clone(&active);
        ToolSearchMiddleware::new(
            Arc::clone(&host_index),
            Arc::new(RwLock::new(BTreeMap::new())),
        )
        .with_face(
            Arc::new(move || flag.load(Ordering::SeqCst)),
            Arc::new(crate::coordinator::coordinator_tool_allowed),
        )
    };
    let local_b = full_face_tools();
    coordinator
        .before_agent(&mut LocalToolsState::new(Arc::clone(&local_b)))
        .await
        .unwrap();
    assert!(
        host_index
            .search("select:mcp__peri__cron_list", 10)
            .is_empty(),
        "共享缓存被 face 重建为过滤视图"
    );
    let search_b = local_b.read()[TOOL_SEARCH_NAME].clone();
    assert!(
        search_b
            .description()
            .contains("deferred capabilities managed by the session"),
        "Coordinator face 必须使用中性文案: {}",
        search_b.description()
    );
    assert!(!search_b.description().contains("cron"));
    assert_eq!(
        search_result_count(&search_b, "select:mcp__peri__monitor_start").await,
        1
    );
    assert_eq!(
        search_result_count(&search_b, "select:mcp__peri__cron_list").await,
        0,
        "Coordinator 模型面不得看到未授权项"
    );
    let invoke_b = local_b.read()[TOOL_INVOKE_NAME].clone();
    invoke_b
        .invoke(
            serde_json::json!({"name": "mcp__peri__cron_list", "arguments": {}}),
            peri_agent::tools::ToolContext::new(&[], "/tmp"),
        )
        .await
        .expect_err("Coordinator ToolInvoke 不得解析 cron");

    // 普通会话第二次请求：指纹未变，host 缓存不会重建，但模型面仍是完整面。
    let local_a2 = full_face_tools();
    normal_a
        .before_agent(&mut LocalToolsState::new(Arc::clone(&local_a2)))
        .await
        .unwrap();
    assert!(
        host_index
            .search("select:mcp__peri__cron_list", 10)
            .is_empty(),
        "普通会话的指纹未变，host 缓存保留过滤视图（已知边界）"
    );
    let search_a2 = local_a2.read()[TOOL_SEARCH_NAME].clone();
    assert!(
        search_a2
            .description()
            .contains("capabilities like MCP tools, cron scheduling, etc."),
        "普通会话第二次请求必须恢复 main 文案: {}",
        search_a2.description()
    );
    assert_eq!(
        search_result_count(&search_a2, "select:mcp__peri__cron_list").await,
        1,
        "普通会话模型面必须恢复完整 deferred 面"
    );
}
