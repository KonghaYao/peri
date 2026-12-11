//! ToolInvoke 描述与参数 schema 的两态测试。

use peri_agent::tools::BaseTool;
use serde_json::json;

use crate::tool_search::ExecuteExtraTool;

use super::build_test_registry;

const PLAIN_NAME_EXAMPLE: &str = "Exact name, case variant, or declared alias of a registered tool in the current session catalog (for example mcp__peri__cron_list)";
const NEUTRAL_NAME_EXAMPLE: &str = "Exact name, case variant, or declared alias of a registered tool in the current session catalog (for example the name returned by ToolSearch)";

#[test]
fn test_description_preserves_target_permissions_and_real_examples() {
    let tool = ExecuteExtraTool::new(build_test_registry());
    let description = tool.description().to_lowercase();
    assert!(!description.contains("runs locally with full permissions"));
    assert!(!description.contains("not a remote or external tool"));
    assert!(description.contains("delegates execution"));
    assert!(description.contains("local tool or a remote mcp tool"));
    assert!(description.contains("same permission and approval rules"));
    assert!(description.contains("toolsearch"));
    assert!(!description.contains("searchextratools"));
    assert!(!description.contains("executeextratool"));
    let params = tool.parameters();
    assert_eq!(
        params["properties"]["name"]["description"],
        json!(PLAIN_NAME_EXAMPLE)
    );
}

#[test]
fn test_coordinator_face_uses_neutral_target_example() {
    let tool =
        ExecuteExtraTool::with_direct_tools_face(build_test_registry(), std::iter::empty(), true);
    let params = tool.parameters();
    assert_eq!(
        params["properties"]["name"]["description"],
        json!(NEUTRAL_NAME_EXAMPLE)
    );
    let example = params["properties"]["name"]["description"]
        .as_str()
        .unwrap();
    assert!(!example.contains("cron"));
    assert!(!example.contains("CronCreate"));
    assert!(!example.contains("Snip"));
}

#[test]
fn test_parameters_schema() {
    let registry = build_test_registry();
    let tool = ExecuteExtraTool::new(registry);
    let params = tool.parameters();
    assert_eq!(params["type"], "object");
    assert!(params["properties"]["name"].is_object());
    assert!(params["properties"]["arguments"].is_object());
    assert!(params["properties"].get("tool_name").is_none());
    assert!(params["properties"].get("params").is_none());
    assert!(params.get("additionalProperties").is_none());
    let required = params["required"].as_array().unwrap();
    assert!(required.contains(&json!("name")));
    assert!(required.contains(&json!("arguments")));
}
