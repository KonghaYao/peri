//! 共享宿主索引下的会话工具目录隔离。

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::RwLock;
use peri_agent::middleware::r#trait::Middleware;
use peri_agent::tools::BaseTool;

use crate::tool_search::{ToolSearchIndex, ToolSearchMiddleware};

use super::{LocalToolsState, MockTool, TOOL_INVOKE_NAME, TOOL_SEARCH_NAME};

fn session_tools(name: &'static str) -> peri_agent::agent::stages::SharedToolMap {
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
        (name, Arc::new(MockTool::new(name, "session tool"))),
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

#[tokio::test]
async fn each_session_resolves_against_its_own_catalog() {
    let shared = Arc::new(ToolSearchIndex::new());
    let first = session_tools("FirstTool");
    let second = session_tools("SecondTool");
    for catalog in [&first, &second] {
        let middleware = ToolSearchMiddleware::new(Arc::clone(&shared), Arc::clone(catalog));
        middleware
            .before_reason_catalog(&mut LocalToolsState::new(Arc::clone(catalog)))
            .await
            .unwrap();
    }
    for (catalog, own, other) in [
        (&first, "FirstTool", "SecondTool"),
        (&second, "SecondTool", "FirstTool"),
    ] {
        let search = Arc::clone(&catalog.read()[TOOL_SEARCH_NAME]);
        assert_eq!(
            search_result_count(&search, &format!("select:{own}")).await,
            1
        );
        assert_eq!(
            search_result_count(&search, &format!("select:{other}")).await,
            0
        );
        let invoke = Arc::clone(&catalog.read()[TOOL_INVOKE_NAME]);
        assert!(invoke
            .invoke(
                serde_json::json!({"name":other,"arguments":{}}),
                peri_agent::tools::ToolContext::new(&[], "/tmp")
            )
            .await
            .is_err());
    }
}
