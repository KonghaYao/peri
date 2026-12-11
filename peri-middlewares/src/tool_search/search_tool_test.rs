use super::{
    async_trait, json, Arc, BaseTool, SearchExtraTools, Value, SEARCH_EXTRA_TOOLS_NAME,
    TOOL_SEARCH_NAME,
};
use crate::tool_search::tool_index::ToolSearchIndex;

struct MockTool {
    name_str: String,
    desc_str: String,
}

impl MockTool {
    fn new(name: &str, desc: &str) -> Self {
        Self {
            name_str: name.to_string(),
            desc_str: desc.to_string(),
        }
    }
}

#[async_trait]
impl BaseTool for MockTool {
    fn name(&self) -> &str {
        &self.name_str
    }
    fn description(&self) -> &str {
        &self.desc_str
    }
    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }
    async fn invoke(
        &self,
        _input: Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok("mock".to_string())
    }
}

fn build_test_index() -> Arc<ToolSearchIndex> {
    let index = Arc::new(ToolSearchIndex::new());
    index.build(vec![
        Arc::new(MockTool::new(
            "mcp__slack__send_message",
            "Send a message to Slack channel",
        )),
        Arc::new(MockTool::new(
            "mcp__slack__get_channel",
            "Get Slack channel info",
        )),
        Arc::new(MockTool::new(
            "CronRegister",
            "Register a cron scheduled task",
        )),
    ]);
    index
}

/// 普通会话（无 face）必须逐字保留 main 的模型可见描述。
const PLAIN_DESCRIPTION: &str = r#"Search for deferred tools by name or keyword. LOW PRIORITY — only use this tool when no directly available tool can accomplish the task. No other tools are directly available in this session. Use directly available tools directly. This tool is for discovering additional capabilities like MCP tools, cron scheduling, etc.

Returns matching tools with their full JSON schemas as `{"results": [...], "total_available": N}`; `results` is an empty array when nothing matches.

IMPORTANT: ToolInvoke is available in your tool list. After this search returns tool names, you MUST call ToolInvoke with {"name": "<returned_name>", "arguments": {...}} to invoke the deferred tool. This is the ONLY way to execute deferred tools — do not read source code or analyze whether the tool is callable, just use ToolInvoke directly.

Query forms:
- "select:mcp__peri__cron_list,mcp__peri__cron_remove" — fetch these exact tools by name
- "slack send" — keyword search, best matches returned"#;

/// Coordinator face 激活时只替换示例，不点名未授权能力。
const COORDINATOR_DESCRIPTION: &str = r#"Search for deferred tools by name or keyword. LOW PRIORITY — only use this tool when no directly available tool can accomplish the task. No other tools are directly available in this session. Use directly available tools directly. This tool is for discovering additional deferred capabilities managed by the session.

Returns matching tools with their full JSON schemas as `{"results": [...], "total_available": N}`; `results` is an empty array when nothing matches.

IMPORTANT: ToolInvoke is available in your tool list. After this search returns tool names, you MUST call ToolInvoke with {"name": "<returned_name>", "arguments": {...}} to invoke the deferred tool. This is the ONLY way to execute deferred tools — do not read source code or analyze whether the tool is callable, just use ToolInvoke directly.

Query forms:
- "select:<tool_name>,<tool_name>" — fetch these exact tools by name
- "slack send" — keyword search, best matches returned"#;

#[test]
fn test_tool_name_is_tool_search_with_legacy_alias() {
    let index = build_test_index();
    let tool = SearchExtraTools::new(index);
    assert_eq!(tool.name(), TOOL_SEARCH_NAME);
    assert_eq!(tool.aliases(), &[SEARCH_EXTRA_TOOLS_NAME]);
}

#[test]
fn test_description_keeps_main_wording_without_face() {
    let tool = SearchExtraTools::new(build_test_index());
    assert_eq!(tool.description(), PLAIN_DESCRIPTION);
}

#[test]
fn test_description_uses_neutral_examples_in_coordinator_face() {
    let tool =
        SearchExtraTools::with_direct_tools_face(build_test_index(), std::iter::empty(), true);
    assert_eq!(tool.description(), COORDINATOR_DESCRIPTION);
    assert!(!tool.description().contains("cron"));
}

#[test]
fn test_parameters_schema() {
    let index = build_test_index();
    let tool = SearchExtraTools::new(index);
    let params = tool.parameters();
    assert_eq!(params["type"], "object");
    assert!(params["properties"]["query"].is_object());
    let required = params["required"].as_array().unwrap();
    assert!(required.contains(&json!("query")));
}

#[tokio::test]
async fn test_invoke_search_returns_results() {
    let index = build_test_index();
    let tool = SearchExtraTools::new(index);

    let result = tool
        .invoke(
            json!({"query": "slack message"}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(&result).unwrap();

    assert!(parsed["results"].is_array());
    assert!(parsed["total_available"].is_number());
    let results = parsed["results"].as_array().unwrap();
    assert!(!results.is_empty());
    assert!(results[0]["name"].as_str().unwrap().contains("slack"));
}

#[tokio::test]
async fn test_invoke_empty_results() {
    let index = build_test_index();
    let tool = SearchExtraTools::new(index);

    let result = tool
        .invoke(
            // 原查询 nonexistent_tool_xyz 会按既有子串规则命中描述中的 to。
            json!({"query": "zzznonexistent"}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(&result).unwrap();

    assert_eq!(parsed["results"], json!([]));
    assert_eq!(parsed["total_available"], 3);
}

#[tokio::test]
async fn test_invoke_missing_query() {
    let index = build_test_index();
    let tool = SearchExtraTools::new(index);

    let result = tool
        .invoke(json!({}), peri_agent::tools::ToolContext::new(&[], "."))
        .await;
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("ToolSearch: missing required 'query' parameter"));
}
