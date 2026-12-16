//! Contract tests for the generated OpenAPI 3.2 document.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::spec;

fn spec_value() -> Value {
    serde_json::to_value(spec()).expect("OpenAPI document serializes to JSON")
}

fn yaml_text() -> String {
    let mut yaml = serde_norway::to_string(&spec()).expect("OpenAPI document serializes to YAML");
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }
    yaml
}

fn normalize_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn spec_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("docs")
        .join("reference")
        .join("peri-swarm.openapi.yaml")
}

/// (method, path, operationId) for every real implemented operation.
const EXPECTED_OPERATIONS: &[(&str, &str, &str)] = &[
    ("get", "/healthz", "health"),
    ("post", "/v1/agents/sessions", "createSession"),
    ("get", "/v1/agents/sessions", "listSessions"),
    ("get", "/v1/agents/sessions/{logical_id}", "getSession"),
    ("post", "/v1/agents/sessions/{logical_id}", "updateSession"),
    (
        "delete",
        "/v1/agents/sessions/{logical_id}",
        "deleteSession",
    ),
    (
        "post",
        "/v1/agents/sessions/{logical_id}/events",
        "submitSessionEvent",
    ),
    (
        "get",
        "/v1/agents/sessions/{logical_id}/events",
        "streamSessionEvents",
    ),
    (
        "get",
        "/v1/agents/sessions/{logical_id}/items",
        "listSessionItems",
    ),
    (
        "get",
        "/v1/agents/sessions/{logical_id}/turns",
        "listSessionTurns",
    ),
    (
        "get",
        "/v1/agents/sessions/{logical_id}/turns/{turn_id}",
        "getSessionTurn",
    ),
    (
        "get",
        "/v1/agents/sessions/{logical_id}/subagents",
        "listSessionSubagents",
    ),
    (
        "get",
        "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}",
        "getSessionSubagent",
    ),
    ("get", "/v1/agents/metrics", "getAgentMetrics"),
    ("post", "/v1/agents/environments", "createEnvironment"),
    ("get", "/v1/agents/environments", "listEnvironments"),
    (
        "get",
        "/v1/agents/environments/{environment_id}",
        "getEnvironment",
    ),
    (
        "delete",
        "/v1/agents/environments/{environment_id}",
        "deleteEnvironment",
    ),
    (
        "post",
        "/v1/agents/environments/{environment_id}/files",
        "createEnvironmentFile",
    ),
    (
        "get",
        "/v1/agents/environments/{environment_id}/files",
        "listEnvironmentFiles",
    ),
    ("get", "/v1/models", "listModels"),
    ("post", "/v1/chat/completions", "createChatCompletion"),
    ("post", "/v1/agents", "createAgent"),
    ("get", "/v1/agents", "listAgents"),
    ("get", "/v1/agents/{agent_id}", "getAgent"),
    ("post", "/v1/agents/{agent_id}", "updateAgent"),
    ("delete", "/v1/agents/{agent_id}", "deleteAgent"),
    (
        "post",
        "/v1/agents/environments/templates",
        "createTemplate",
    ),
    ("get", "/v1/agents/environments/templates", "listTemplates"),
    (
        "get",
        "/v1/agents/environments/templates/{environment_template_id}",
        "getTemplate",
    ),
    (
        "post",
        "/v1/agents/environments/templates/{environment_template_id}",
        "updateTemplate",
    ),
    (
        "delete",
        "/v1/agents/environments/templates/{environment_template_id}",
        "deleteTemplate",
    ),
    ("post", "/v1/agents/automations", "createAutomation"),
    ("get", "/v1/agents/automations", "listAutomations"),
    (
        "get",
        "/v1/agents/automations/{automation_id}",
        "getAutomation",
    ),
    (
        "post",
        "/v1/agents/automations/{automation_id}",
        "updateAutomation",
    ),
    (
        "delete",
        "/v1/agents/automations/{automation_id}",
        "deleteAutomation",
    ),
    (
        "post",
        "/v1/agents/automations/{automation_id}/pause",
        "pauseAutomation",
    ),
    (
        "post",
        "/v1/agents/automations/{automation_id}/resume",
        "resumeAutomation",
    ),
    (
        "post",
        "/v1/agents/automations/{automation_id}/invocations",
        "triggerAutomationInvocation",
    ),
    (
        "get",
        "/v1/agents/automations/{automation_id}/invocations",
        "listAutomationInvocations",
    ),
    (
        "get",
        "/v1/agents/automations/{automation_id}/invocations/{invocation_id}",
        "getAutomationInvocation",
    ),
    ("post", "/v1/vaults", "createVault"),
    ("get", "/v1/vaults", "listVaults"),
    ("get", "/v1/vaults/{vault_id}", "getVault"),
    ("post", "/v1/vaults/{vault_id}", "updateVault"),
    ("delete", "/v1/vaults/{vault_id}", "deleteVault"),
    (
        "post",
        "/v1/vaults/{vault_id}/credentials",
        "createCredential",
    ),
    (
        "get",
        "/v1/vaults/{vault_id}/credentials",
        "listCredentials",
    ),
    (
        "get",
        "/v1/vaults/{vault_id}/credentials/{credential_id}",
        "getCredential",
    ),
    (
        "post",
        "/v1/vaults/{vault_id}/credentials/{credential_id}",
        "updateCredential",
    ),
    (
        "delete",
        "/v1/vaults/{vault_id}/credentials/{credential_id}",
        "deleteCredential",
    ),
];

fn collect_operations(spec: &Value) -> Vec<(String, String, String)> {
    let mut operations = Vec::new();
    for (path, item) in spec["paths"].as_object().expect("paths object") {
        for (method, operation) in item.as_object().expect("path item object") {
            if !matches!(
                method.as_str(),
                "get" | "put" | "post" | "delete" | "options" | "head" | "patch" | "trace"
            ) {
                continue;
            }
            operations.push((
                method.clone(),
                path.clone(),
                operation["operationId"]
                    .as_str()
                    .expect("operationId")
                    .to_owned(),
            ));
        }
    }
    operations
}

fn resolve_pointer<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    let mut current = root;
    for token in pointer
        .trim_start_matches('#')
        .trim_start_matches('/')
        .split('/')
    {
        let token = token.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Object(map) => map.get(&token)?,
            Value::Array(items) => items.get(token.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn collect_refs<'a>(value: &'a Value, refs: &mut Vec<&'a str>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get("$ref") {
                refs.push(reference);
            }
            for child in map.values() {
                collect_refs(child, refs);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_refs(item, refs);
            }
        }
        _ => {}
    }
}

#[test]
fn openapi_is_3_2_and_covers_every_real_operation() {
    let spec = spec_value();
    assert_eq!(spec["openapi"], "3.2.0");
    assert!(spec["components"]["securitySchemes"]["bearerAuth"].is_object());
    assert_eq!(spec["security"], serde_json::json!([{ "bearerAuth": [] }]));
    assert_eq!(
        spec["paths"]["/healthz"]["get"]["security"],
        serde_json::json!([])
    );
    assert!(spec["paths"]["/healthz"]["get"]["responses"]["405"].is_object());

    let operations = collect_operations(&spec);
    let actual: BTreeSet<(String, String, String)> = operations.iter().cloned().collect();
    let expected: BTreeSet<(String, String, String)> = EXPECTED_OPERATIONS
        .iter()
        .map(|(method, path, id)| (method.to_string(), path.to_string(), id.to_string()))
        .collect();
    assert_eq!(
        actual.len(),
        operations.len(),
        "duplicate operations or operationIds"
    );
    assert_eq!(actual.len(), 52, "expected 52 real operations");
    assert_eq!(actual, expected);

    let mut ids = BTreeSet::new();
    for (_, _, id) in &operations {
        assert!(ids.insert(id.clone()), "duplicate operationId: {id}");
    }

    // The 9 placeholder paths carry 12 unsupported_resource operations at runtime.
    for placeholder in [
        "/v1/agents/sessions/{logical_id}/traces",
        "/v1/agents/sessions/{logical_id}/artifacts",
        "/v1/agents/sessions/{logical_id}/artifacts/{artifact_id}",
        "/v1/agents/sessions/{logical_id}/artifacts/{artifact_id}/content",
        "/v1/agents/sessions/{logical_id}/turns/{turn_id}/items",
        "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}/items",
        "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}/turns",
        "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}/turns/{turn_id}",
        "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}/turns/{turn_id}/items",
    ] {
        assert!(
            !spec["paths"]
                .as_object()
                .expect("paths")
                .contains_key(placeholder),
            "unsupported placeholder leaked into spec: {placeholder}"
        );
    }
}

#[test]
fn every_ref_resolves_to_a_component() {
    let spec = spec_value();
    let mut refs = Vec::new();
    collect_refs(&spec, &mut refs);
    assert!(!refs.is_empty());
    for reference in refs {
        assert!(
            reference.starts_with("#/"),
            "unexpected external ref: {reference}"
        );
        assert!(
            resolve_pointer(&spec, reference).is_some(),
            "dangling ref: {reference}"
        );
    }
}

#[test]
fn sse_responses_use_item_schema_with_full_payloads() {
    let spec = spec_value();
    let schemas = &spec["components"]["schemas"];

    let create_stream = &spec["paths"]["/v1/agents/sessions"]["post"]["responses"]["200"]
        ["content"]["text/event-stream"];
    assert_eq!(
        create_stream["itemSchema"],
        serde_json::json!({ "$ref": "#/components/schemas/SseFrame" })
    );
    let events_stream = &spec["paths"]["/v1/agents/sessions/{logical_id}/events"]["get"]
        ["responses"]["200"]["content"]["text/event-stream"];
    assert_eq!(
        events_stream["itemSchema"],
        serde_json::json!({ "$ref": "#/components/schemas/SseFrame" })
    );

    assert!(schemas["SseFrame"].get("oneOf").is_none());
    let frame_variants: BTreeSet<&str> = schemas["SseFrame"]["anyOf"]
        .as_array()
        .expect("SseFrame anyOf")
        .iter()
        .map(|item| item["$ref"].as_str().expect("frame ref"))
        .collect();
    for expected in [
        "#/components/schemas/SseItemFrame",
        "#/components/schemas/SseTurnFrame",
        "#/components/schemas/SseGapFrame",
        "#/components/schemas/SseHeartbeatFrame",
        "#/components/schemas/SseSessionFrame",
        "#/components/schemas/SseOfficialFrame",
        "#/components/schemas/SseRawFrame",
    ] {
        assert!(frame_variants.contains(expected), "missing {expected}");
    }

    // Same event name `item` carries either a persisted ItemView or a live ItemDelta.
    let item_data = &schemas["SseItemFrame"]["properties"]["data"];
    assert_eq!(item_data["contentMediaType"], "application/json");
    let item_payloads: BTreeSet<&str> = item_data["contentSchema"]["oneOf"]
        .as_array()
        .expect("item contentSchema oneOf")
        .iter()
        .map(|item| item["$ref"].as_str().expect("payload ref"))
        .collect();
    assert_eq!(
        item_payloads,
        BTreeSet::from([
            "#/components/schemas/ItemView",
            "#/components/schemas/ItemDelta"
        ])
    );
    assert!(schemas["SseItemFrame"]["properties"]["id"].is_object());

    let official = &schemas["SseOfficialFrame"];
    let event_names: BTreeSet<&str> = official["properties"]["event"]["enum"]
        .as_array()
        .expect("official event enum")
        .iter()
        .map(|value| value.as_str().expect("event name"))
        .collect();
    assert_eq!(event_names.len(), 16);
    assert!(event_names.contains("error"));
    assert!(event_names.contains("agent.session.turn.output_text.delta"));
    assert_eq!(
        official["properties"]["data"]["contentSchema"]["$ref"],
        "#/components/schemas/OfficialEvent"
    );
    assert_eq!(
        schemas["SseOfficialFrame"]["properties"]["event"]["enum"]
            .as_array()
            .expect("enum")
            .len(),
        16
    );
    // All 16 official payload variants are modeled and match the event names.
    let payload_types: BTreeSet<&str> = schemas["OfficialEvent"]["oneOf"]
        .as_array()
        .expect("OfficialEvent oneOf")
        .iter()
        .map(|variant| {
            variant["properties"]["type"]["enum"][0]
                .as_str()
                .expect("discriminator type")
        })
        .collect();
    assert_eq!(payload_types, event_names);

    // Raw is the open fallback branch: any event name (including a known one).
    let raw_event = &schemas["SseRawFrame"]["properties"]["event"];
    assert_eq!(raw_event["type"], "string");
    assert!(raw_event.get("not").is_none());
    assert!(raw_event.get("enum").is_none());
    let raw_description = schemas["SseRawFrame"]["description"]
        .as_str()
        .expect("raw frame description");
    assert!(raw_description.contains("Fallback"));
    let frame_description = schemas["SseFrame"]["description"]
        .as_str()
        .expect("SseFrame description");
    assert!(frame_description.contains("anyOf") || frame_description.contains("open union"));
    assert!(frame_description.contains("fall back to `SseRawFrame`"));

    // ItemView and ItemDelta have disjoint field sets and must be strict objects.
    for payload in ["ItemView", "ItemDelta"] {
        assert_eq!(
            schemas[payload]["additionalProperties"],
            serde_json::json!(false),
            "{payload} must reject fields outside its wire shape"
        );
    }
    let item_description = schemas["SseItemFrame"]["properties"]["data"]["description"]
        .as_str()
        .expect("item data description");
    assert!(item_description.contains("same payload `id`"));
    assert!(item_description.contains("no `seq`/`truncated`"));
    let raw_id_description = schemas["SseRawFrame"]["properties"]["id"]["description"]
        .as_str()
        .expect("raw id description");
    assert!(raw_id_description.contains("numeric id"));
    assert!(raw_id_description.contains("known event name"));
    let stream_description = spec["paths"]["/v1/agents/sessions/{logical_id}/events"]["get"]
        ["description"]
        .as_str()
        .expect("stream description");
    assert!(stream_description.contains("raw passthrough frames may also preserve"));
    assert!(!stream_description.contains("Only persisted `item` frames carry"));
}

#[test]
fn openai_passthrough_statuses_match_implementation() {
    let spec = spec_value();
    let operation = &spec["paths"]["/v1/chat/completions"]["post"];
    let responses = operation["responses"].as_object().expect("responses");
    assert!(!responses.contains_key("415"));
    assert!(responses.contains_key("422"));
    assert!(responses["422"]["description"]
        .as_str()
        .expect("422 description")
        .contains("invalid_input"));
    let bad_request = responses["400"]["description"]
        .as_str()
        .expect("400 description");
    assert!(!bad_request.contains("invalid_content_type"));
    assert!(operation["requestBody"]["description"]
        .as_str()
        .expect("request body description")
        .contains("Content-Type"));
}

#[test]
fn session_resume_required_is_documented_on_session_mutations() {
    let spec = spec_value();
    for (method, path) in [
        ("post", "/v1/agents/sessions/{logical_id}"),
        ("delete", "/v1/agents/sessions/{logical_id}"),
    ] {
        let description = spec["paths"][path][method]["responses"]["502"]["description"]
            .as_str()
            .expect("502 description");
        assert!(
            description.contains("session_resume_required"),
            "{method} {path}: {description}"
        );
    }
    let submit = spec["paths"]["/v1/agents/sessions/{logical_id}/events"]["post"]["responses"]
        ["502"]["description"]
        .as_str()
        .expect("submit 502 description");
    assert!(submit.contains("session_resume_required"));
    assert!(submit.contains("cancel"));
    assert!(submit.contains("upstream_unavailable"));
}

#[test]
fn generated_yaml_matches_committed_reference() {
    let yaml = yaml_text();
    let path = spec_path();
    if std::env::var_os("UPDATE_OPENAPI").is_some() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create reference directory");
        }
        std::fs::write(&path, &yaml).expect("write OpenAPI YAML");
        return;
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "missing generated spec {} ({error}); run UPDATE_OPENAPI=1 cargo test -p peri-swarm --lib openapi",
            path.display()
        )
    });
    assert_eq!(
        normalize_line_endings(&committed),
        normalize_line_endings(&yaml),
        "docs/reference/peri-swarm.openapi.yaml is stale; regenerate with UPDATE_OPENAPI=1 cargo test -p peri-swarm --lib openapi"
    );
}

#[test]
fn yaml_comparison_normalizes_crlf_checkout() {
    let yaml = yaml_text();
    let crlf = yaml.replace('\n', "\r\n");
    assert_ne!(crlf, yaml);
    assert_eq!(normalize_line_endings(&crlf), normalize_line_endings(&yaml));
}

#[path = "sse_contract_test.rs"]
mod sse_contract_tests;
