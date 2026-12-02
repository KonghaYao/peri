use serde_json::json;

use super::*;

const RESOURCE_KEYS: [&str; 11] = [
    "id",
    "name",
    "model",
    "reasoning",
    "text",
    "service_tier",
    "instructions",
    "tools",
    "multi_agent",
    "compaction",
    "experimental",
];

fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().expect("object").keys().cloned().collect();
    keys.sort();
    keys
}

#[test]
fn root_agent_resource_projects_every_official_key_and_default() {
    let resource = SessionAgentResource::root(None, None);
    let value = serde_json::to_value(&resource).expect("serialize");

    let mut expected = RESOURCE_KEYS.map(str::to_owned).to_vec();
    expected.sort();
    assert_eq!(keys(&value), expected);
    assert_eq!(value["id"], json!("root"));
    assert_eq!(value["name"], Value::Null);
    assert_eq!(value["model"], json!(""));
    assert_eq!(value["reasoning"], json!({"effort": null, "summary": null}));
    assert_eq!(
        value["text"],
        json!({"format": {"type": "text"}, "verbosity": "medium"})
    );
    assert_eq!(value["service_tier"], json!("auto"));
    assert_eq!(value["instructions"], Value::Null);
    assert_eq!(value["tools"], json!([]));
    assert_eq!(
        value["multi_agent"],
        json!({"enabled": false, "max_concurrent_subagents": null})
    );
    assert_eq!(value["compaction"], json!({"async": false}));
    assert_eq!(value["experimental"], json!({"time_awareness": false}));

    // An empty instruction string stays distinct from "not configured".
    let resource = SessionAgentResource::root(Some("model-a".to_owned()), Some(String::new()));
    let value = serde_json::to_value(&resource).expect("serialize");
    assert_eq!(value["model"], json!("model-a"));
    assert_eq!(value["instructions"], json!(""));
}

#[test]
fn mcp_resources_never_project_runtime_headers_or_internal_fields() {
    let mut tool = McpToolSpec::new(
        "deepwiki",
        "https://user:secret@mcp.example.test:8443/v1/mcp?token=secret#fragment",
    );
    tool.headers = vec![super::super::mcp::McpHeader {
        name: "Authorization".to_owned(),
        value: "Bearer secret".to_owned(),
    }];
    tool.require_approval = Some(json!("always"));
    tool.allowed_tools = Some(json!(["search", "read"]));
    tool.extra
        .insert("connection_origin".to_owned(), json!("environment"));

    let resource = SessionAgentResource::from_snapshot(
        "root",
        &SessionAgentAttributes::default(),
        Some("model-a".to_owned()),
        std::slice::from_ref(&tool),
        Some("be concise".to_owned()),
    );
    let value = serde_json::to_value(&resource).expect("serialize");
    let rendered = value.to_string();
    assert!(!rendered.contains("secret"), "{rendered}");
    assert!(!rendered.contains("Authorization"), "{rendered}");
    assert!(!rendered.contains("require_approval"), "{rendered}");
    assert!(!rendered.contains("extra"), "{rendered}");

    let tool_value = &value["tools"][0];
    let mut tool_keys = keys(tool_value);
    tool_keys.sort();
    assert_eq!(
        tool_keys,
        [
            "allowed_tools",
            "connection_origin",
            "credential_id",
            "request_metadata",
            "required",
            "server_label",
            "transport",
            "type",
        ]
    );
    assert_eq!(tool_value["type"], json!("mcp"));
    assert_eq!(tool_value["server_label"], json!("deepwiki"));
    assert_eq!(tool_value["credential_id"], Value::Null);
    assert_eq!(
        tool_value["transport"],
        json!({"type": "http", "server_url": "https://mcp.example.test:8443/v1/mcp"})
    );
    assert_eq!(tool_value["request_metadata"], json!({}));
    assert_eq!(tool_value["allowed_tools"], json!(["search", "read"]));
    assert_eq!(tool_value["required"], json!(false));
    assert_eq!(tool_value["connection_origin"], json!("service"));
}

#[test]
fn historical_filter_objects_and_invalid_urls_project_as_empty() {
    let mut tool = McpToolSpec::new("legacy", "stdio://not-a-public-url");
    tool.allowed_tools = Some(json!({"mode": "filter", "tools": ["a"]}));
    let resource = SessionAgentToolResource::from_declaration(&tool);
    let value = serde_json::to_value(&resource).expect("serialize");
    assert_eq!(value["allowed_tools"], Value::Null);
    assert_eq!(value["transport"]["server_url"], json!(""));

    let mut non_string = McpToolSpec::new("mixed", "https://mcp.example.test/mcp");
    non_string.allowed_tools = Some(json!(["ok", 1]));
    let value = serde_json::to_value(SessionAgentToolResource::from_declaration(&non_string))
        .expect("serialize");
    assert_eq!(value["allowed_tools"], Value::Null);
}

#[test]
fn persisted_attributes_require_every_key() {
    let attributes = SessionAgentAttributes::default();
    let value = serde_json::to_value(&attributes).expect("serialize");
    let mut expected = [
        "compaction",
        "experimental",
        "multi_agent",
        "name",
        "reasoning",
        "service_tier",
        "text",
    ]
    .map(str::to_owned)
    .to_vec();
    expected.sort();
    assert_eq!(keys(&value), expected);
    assert_eq!(
        serde_json::from_value::<SessionAgentAttributes>(value).expect("round trip"),
        attributes
    );

    let missing = json!({"name": null});
    assert!(serde_json::from_value::<SessionAgentAttributes>(missing).is_err());
}
