//! Request parsing for saved-agent session create/update and list filters.

use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Value};

use super::{
    resolve_create_agent, resolve_sessions_window, resolve_update, CreateSessionBody,
    UpdateSessionBody,
};
use crate::domain::{ErrorCode, ErrorKind, SessionAgentOverrides, UpdateField};

fn body(value: Value) -> CreateSessionBody {
    serde_json::from_value(value).expect("create body")
}

fn update_body(value: Value) -> UpdateSessionBody {
    serde_json::from_value(value).expect("update body")
}

fn field(error: &crate::domain::SwarmError) -> String {
    error.details()["field"]
        .as_str()
        .expect("field path")
        .to_owned()
}

#[test]
fn agent_id_is_validated_and_kept_verbatim() {
    for invalid in [
        Value::Null,
        json!(7),
        json!(""),
        json!("a".repeat(65)),
        json!("agent\u{0000}id"),
    ] {
        let error = resolve_create_agent(&body(json!({ "agent_id": invalid })))
            .expect_err("invalid selector");
        assert_eq!(error.kind(), ErrorKind::BadRequest, "{invalid}");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{invalid}");
        assert_eq!(field(&error), "agent_id", "{invalid}");
    }

    let resolved = resolve_create_agent(&body(json!({ "agent_id": "Agent_Saved" })))
        .expect("case-sensitive selector");
    let selection = resolved.selection.expect("selector");
    assert_eq!(selection.id, "Agent_Saved");
    assert_eq!(selection.overrides, SessionAgentOverrides::default());

    // `root` is a valid string here; the registry lookup decides it is unknown.
    let resolved = resolve_create_agent(&body(json!({ "agent_id": "root" })))
        .expect("root is a value, not an inline alias");
    assert_eq!(resolved.selection.expect("selector").id, "root");
}

#[test]
fn legacy_top_level_fields_next_to_agent_id_are_rejected_even_when_null() {
    for field in ["model", "instructions", "tools"] {
        for value in [Value::Null, json!("x")] {
            let error =
                resolve_create_agent(&body(json!({ "agent_id": "agent_saved", (field): value })))
                    .expect_err("legacy alias");
            assert_eq!(error.kind(), ErrorKind::Unprocessable, "{field}");
            assert_eq!(error.code(), ErrorCode::UnsupportedContract, "{field}");
            assert_eq!(error.details()["param"], json!(field));
            assert_eq!(
                error.details()["reason"],
                json!("legacy_agent_alias_with_agent_id")
            );
        }
    }
}

#[test]
fn nested_selector_aliases_are_unknown_fields_with_their_path() {
    for (key, path) in [
        ("agent_id", "agent.agent_id"),
        ("id", "agent.id"),
        ("name", "agent.name"),
    ] {
        let error = resolve_create_agent(&body(json!({
            "agent": { key: "agent_saved" }
        })))
        .expect_err("unknown nested field");
        assert_eq!(error.code(), ErrorCode::UnknownField, "{key}");
        assert_eq!(field(&error), path, "{key}");
    }
}

#[test]
fn saved_overrides_preserve_keep_clear_and_set() {
    let resolved = resolve_create_agent(&body(json!({
        "agent_id": "agent_saved",
        "agent": {
            "model": "session-model",
            "instructions": null,
            "tools": [],
            "reasoning": null,
            "text": {"verbosity": "medium"},
            "service_tier": null,
            "multi_agent": null,
            "compaction": {},
            "experimental": {"time_awareness": false}
        }
    })))
    .expect("saved overrides");
    let overrides = resolved.selection.expect("selector").overrides;
    assert_eq!(
        overrides.model,
        UpdateField::Set("session-model".to_owned())
    );
    assert_eq!(overrides.instructions, UpdateField::Clear);
    assert_eq!(overrides.tools, UpdateField::Clear);
    assert_eq!(overrides.reasoning, UpdateField::Clear);
    assert_eq!(overrides.service_tier, UpdateField::Clear);
    assert_eq!(overrides.multi_agent, UpdateField::Clear);
    assert_eq!(overrides.compaction, UpdateField::Clear);
    assert!(matches!(
        overrides.text,
        UpdateField::Set(crate::domain::AgentText { .. })
    ));
    assert_eq!(overrides.experimental.time_awareness, Some(false));
    // Omitted stays inherited.
    assert!(overrides.model != UpdateField::Keep);
    let inherited = resolve_create_agent(&body(json!({"agent_id": "agent_saved"})))
        .expect("no overrides")
        .selection
        .expect("selector")
        .overrides;
    assert!(inherited.model.is_keep());
    assert!(inherited.tools.is_keep());
}

#[test]
fn saved_experimental_null_and_model_null_are_rejected() {
    for (field, value) in [("model", Value::Null), ("experimental", Value::Null)] {
        let error = resolve_create_agent(&body(json!({
            "agent_id": "agent_saved",
            "agent": { field: value }
        })))
        .expect_err("illegal null");
        assert_eq!(error.kind(), ErrorKind::BadRequest, "{field}");
        assert_eq!(
            field_of(&error),
            if field == "model" {
                "agent.model"
            } else {
                "agent.experimental"
            }
        );
    }
}

fn field_of(error: &crate::domain::SwarmError) -> &str {
    error.details()["field"].as_str().unwrap_or_default()
}

#[test]
fn the_no_selector_path_keeps_the_legacy_merge_and_conflicts() {
    let resolved = resolve_create_agent(&body(json!({
        "model": "flat",
        "agent": {"model": "flat", "instructions": "be brief"}
    })))
    .expect("agreeing aliases");
    assert!(resolved.selection.is_none());
    assert_eq!(resolved.model.as_deref(), Some("flat"));
    assert_eq!(resolved.instructions.as_deref(), Some("be brief"));

    let error = resolve_create_agent(&body(json!({
        "model": "flat",
        "agent": {"model": "nested"}
    })))
    .expect_err("disagreeing aliases");
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert_eq!(field(&error), "model");

    let error = resolve_create_agent(&body(json!({
        "tools": [{"type": "mcp", "server_label": "a", "server_url": "https://a.example.test"}],
        "agent": {"tools": [{"type": "mcp", "server_label": "b", "server_url": "https://b.example.test"}]}
    })))
    .expect_err("disagreeing tool lists");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "tools");

    // `agent: null` and a nested `instructions: null` keep the old readings.
    let resolved = resolve_create_agent(&body(json!({
        "agent": null,
        "instructions": null
    })))
    .expect("null is omission on the legacy path");
    assert!(resolved.instructions.is_none());
    assert!(resolved.selection.is_none());
}

#[test]
fn inline_config_defaults_pass_and_non_defaults_name_the_agent_path() {
    let resolved = resolve_create_agent(&body(json!({
        "agent": {
            "reasoning": {},
            "text": {"format": {"type": "text"}, "verbosity": "medium"},
            "service_tier": "auto",
            "multi_agent": {"enabled": false},
            "compaction": {},
            "experimental": {}
        }
    })))
    .expect("defaults are executable");
    assert!(resolved.selection.is_none());

    for (field, value, param) in [
        ("reasoning", json!({"effort": "high"}), "agent.reasoning"),
        ("service_tier", json!("flex"), "agent.service_tier"),
        (
            "multi_agent",
            json!({"enabled": true}),
            "agent.multi_agent.enabled",
        ),
        (
            "compaction",
            json!({"async": true}),
            "agent.compaction.async",
        ),
        (
            "experimental",
            json!({"time_awareness": true}),
            "agent.experimental.time_awareness",
        ),
    ] {
        let error = resolve_create_agent(&body(json!({ "agent": { (field): value } })))
            .expect_err("non-default inline config");
        assert_eq!(error.kind(), ErrorKind::Unprocessable, "{field}");
        assert_eq!(error.details()["param"], json!(param), "{field}");
    }
}

#[test]
fn allowed_tools_are_forwarded_on_create_and_update() {
    let resolved = resolve_create_agent(&body(json!({
        "agent": {
            "tools": [{
                "type": "mcp",
                "server_label": "deepwiki",
                "server_url": "https://mcp.example.test/mcp",
                "allowed_tools": ["read"]
            }]
        }
    })))
    .expect("allowlist is not a rejection");
    assert_eq!(resolved.mcp_tools.len(), 1);
    assert_eq!(resolved.mcp_tools[0].allowed_tools, Some(json!(["read"])));

    let command = resolve_update(update_body(json!({
        "agent": {"tools": [{
            "type": "mcp",
            "server_label": "deepwiki",
            "server_url": "https://mcp.example.test/mcp",
            "allowed_tools": {"tool_names": ["read"], "read_only": false}
        }]}
    })))
    .expect("update forwards the supported object declaration");
    let tools = command.mcp_tools.expect("replacement");
    assert_eq!(
        tools[0].allowed_tools,
        Some(json!({"tool_names": ["read"], "read_only": false}))
    );
}

#[test]
fn update_rejects_rebinding_and_each_unsupported_update_shape() {
    for (body, path) in [
        (json!({"agent_id": "agent_saved"}), "agent_id"),
        (json!({"agent_id": null}), "agent_id"),
        (
            json!({"agent": {"agent_id": "agent_saved"}}),
            "agent.agent_id",
        ),
        (json!({"agent": {"id": "agent_saved"}}), "agent.id"),
        (json!({"agent": {"name": "renamed"}}), "agent.name"),
    ] {
        let error = resolve_update(update_body(body.clone())).expect_err("unknown field");
        assert_eq!(error.code(), ErrorCode::UnknownField, "{body}");
        assert_eq!(field(&error), path, "{body}");
    }

    for (body, param, reason) in [
        (
            json!({"agent": {"reasoning": {"effort": "low"}}}),
            "agent.reasoning",
            "reasoning_policy_unavailable",
        ),
        (
            json!({"agent": {"reasoning": null}}),
            "agent.reasoning",
            "reasoning_policy_unavailable",
        ),
        (
            json!({"agent": {"service_tier": "flex"}}),
            "agent.service_tier",
            "service_tier_unavailable",
        ),
        (
            json!({"agent": {"service_tier": null}}),
            "agent.service_tier",
            "service_tier_unavailable",
        ),
    ] {
        let error = resolve_update(update_body(body)).expect_err("no runtime policy");
        assert_eq!(error.kind(), ErrorKind::Unprocessable);
        assert_eq!(error.details()["param"], json!(param));
        assert_eq!(error.details()["reason"], json!(reason));
    }

    let error = resolve_update(update_body(json!({
        "agent": {"service_tier": "turbo"}
    })))
    .expect_err("malformed enum stays a 400");
    assert_eq!(error.kind(), ErrorKind::BadRequest);
    assert_eq!(field(&error), "agent.service_tier");

    let error = resolve_update(update_body(json!({"agent": {"model": null}})))
        .expect_err("model cannot be null");
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert_eq!(field(&error), "agent.model");

    // `text` (and the other official-but-unsupported update fields) keep the
    // serde unknown-field envelope at the body boundary.
    let error = serde_json::from_value::<UpdateSessionBody>(json!({"agent": {"text": {}}}))
        .expect_err("text updates are unknown fields");
    assert!(error.to_string().contains("unknown field"), "{error}");
}

#[test]
fn session_list_filters_reject_control_characters_and_keep_empty_values() {
    let window = resolve_sessions_window(&HashMap::from([(
        "agent_id".to_owned(),
        "agent_saved".to_owned(),
    )]))
    .expect("exact id");
    assert_eq!(window.agent_id.as_deref(), Some("agent_saved"));

    let empty = resolve_sessions_window(&HashMap::from([("agent_id".to_owned(), String::new())]))
        .expect("empty is a value, not omission");
    assert_eq!(empty.agent_id.as_deref(), Some(""));

    let error = resolve_sessions_window(&HashMap::from([(
        "agent_id".to_owned(),
        "agent\u{0000}id".to_owned(),
    )]))
    .expect_err("NUL cannot be bound");
    assert_eq!(error.code(), ErrorCode::InvalidQuery);
    assert_eq!(field(&error), "agent_id");

    let omitted = resolve_sessions_window(&HashMap::new()).expect("no filter");
    assert!(omitted.agent_id.is_none());
    assert_eq!(omitted.metadata, BTreeMap::new());
}

#[test]
fn update_tools_use_the_shared_mcp_applicability_matrix() {
    for (field, value, param) in [
        (
            "credential_id",
            json!("cred_1"),
            "agent.tools[0].credential_id",
        ),
        (
            "connection_origin",
            json!("environment"),
            "agent.tools[0].connection_origin",
        ),
        (
            "request_metadata",
            json!({"trace": "1"}),
            "agent.tools[0].request_metadata",
        ),
        ("required", json!(true), "agent.tools[0].required"),
    ] {
        let error = resolve_update(update_body(json!({
            "agent": {"tools": [{
                "type": "mcp",
                "server_label": "deepwiki",
                "server_url": "https://mcp.example.test/mcp",
                (field): value
            }]}
        })))
        .expect_err("unsupported MCP field");
        assert_eq!(error.kind(), ErrorKind::Unprocessable, "{field}");
        assert_eq!(error.details()["param"], json!(param), "{field}");
    }

    let error = resolve_update(update_body(json!({
        "agent": {"tools": [{
            "type": "mcp",
            "server_label": "deepwiki",
            "server_url": "https://mcp.example.test/mcp",
            "credential_id": 7
        }]}
    })))
    .expect_err("malformed capability field");
    assert_eq!(error.kind(), ErrorKind::BadRequest);
    assert_eq!(field(&error), "agent.tools[0].credential_id");
}
