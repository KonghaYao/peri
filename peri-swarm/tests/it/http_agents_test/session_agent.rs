//! Interactive saved-agent sessions over HTTP and the in-memory service.
//!
//! Every test uses one `MemorySwarmStore` for both the Agents registry and the
//! session service, mirroring the production wiring: a saved definition is
//! resolved once at create and frozen into the session row.

use std::sync::Arc;
use std::time::Duration;

use peri_swarm::domain::{
    EventCursor, InputKind, InputMode, InputSubmission, LogicalId, OfficialEvent, StreamEvent,
};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use tempfile::TempDir;
use uuid::Uuid;

use super::*;

const SAVED_AGENT_KEYS: [&str; 11] = [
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

struct SessionHarness {
    workspace: TempDir,
    router: Router,
    store: Arc<MemorySwarmStore>,
    service: Arc<InMemorySwarmService>,
}

fn session_harness() -> SessionHarness {
    let workspace = tempfile::tempdir().expect("workspace");
    let store = Arc::new(MemorySwarmStore::new());
    let service: Arc<InMemorySwarmService> = Arc::new(InMemorySwarmService::new(
        store.clone(),
        ServiceConfig::default(),
    ));
    let registry: Arc<dyn SwarmStore> = store.clone();
    let router =
        build_router(AppState::new(service.clone(), config(&workspace)).with_registry(registry));
    SessionHarness {
        workspace,
        router,
        store,
        service,
    }
}

fn saved_agent_body(model: &str) -> Value {
    json!({
        "model": model,
        "name": "saved-name",
        "instructions": "saved instructions",
        "metadata": {"registry-only": "value"},
        "tools": [{
            "type": "mcp",
            "server_label": "saved-mcp",
            "transport": {
                "type": "http",
                "server_url": "https://user:pass@mcp.example.test/mcp?token=secret",
                "headers": {"Authorization": "Bearer caller-secret"}
            },
            "allowed_tools": ["read"]
        }]
    })
}

async fn saved_agent(harness: &SessionHarness, model: &str) -> String {
    let agent = create_agent(&harness.router, saved_agent_body(model)).await;
    agent["id"].as_str().expect("agent id").to_owned()
}

async fn create_session(harness: &SessionHarness, body: Value) -> (StatusCode, Value) {
    send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(&body),
        Some(TOKEN),
    )
    .await
}

fn assert_agent_projection(agent: &Value, id: &str, model: &str) {
    for key in SAVED_AGENT_KEYS {
        assert!(
            agent.get(key).is_some(),
            "agent projection misses `{key}`: {agent}"
        );
    }
    assert_eq!(agent["id"], json!(id));
    assert_eq!(agent["name"], json!("saved-name"));
    assert_eq!(agent["model"], json!(model));
    assert_eq!(agent["instructions"], json!("saved instructions"));
    assert_eq!(agent["tools"].as_array().expect("tools").len(), 1);
    let tool = &agent["tools"][0];
    assert_eq!(tool["server_label"], json!("saved-mcp"));
    assert_eq!(
        tool["transport"]["server_url"],
        json!("https://mcp.example.test/mcp")
    );
    assert_eq!(tool["allowed_tools"], json!(["read"]));
    assert!(tool.get("headers").is_none());
    assert_eq!(tool["credential_id"], Value::Null);
    assert_eq!(tool["request_metadata"], json!({}));
    assert_eq!(tool["required"], json!(false));
    assert_eq!(tool["connection_origin"], json!("service"));
    let serialized = agent.to_string();
    assert!(!serialized.contains("caller-secret"), "{serialized}");
    assert!(!serialized.contains("user:pass"), "{serialized}");
    assert!(!serialized.contains("registry-only"), "{serialized}");
}

#[tokio::test]
async fn create_with_saved_agent_survives_registry_edit_and_delete() {
    let harness = session_harness();
    let agent_id = saved_agent(&harness, "saved-model").await;

    let (status, created) = create_session(
        &harness,
        json!({ "logicalId": "agent-saved", "agent_id": agent_id }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["created"], json!(true));
    assert_agent_projection(&created["agent"], &agent_id, "saved-model");

    let (status, fetched) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-saved",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_agent_projection(&fetched["agent"], &agent_id, "saved-model");

    let (status, page) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions?agent_id={agent_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["data"].as_array().expect("page").len(), 1, "{page}");

    // Editing the registry does not change the frozen session.
    let (status, _) = send(
        &harness.router,
        Method::POST,
        &format!("/v1/agents/{agent_id}"),
        Some(&json!({
            "model": "changed-model",
            "name": "changed-name",
            "instructions": "changed",
            "tools": null
        })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, fetched) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-saved",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_agent_projection(&fetched["agent"], &agent_id, "saved-model");

    // A session-local update moves only the effective fields.
    let (status, updated) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-saved",
        Some(&json!({ "agent": { "model": "session-model" } })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["agent"]["model"], json!("session-model"));
    assert_eq!(updated["agent"]["id"], json!(agent_id));
    assert_eq!(updated["agent"]["name"], json!("saved-name"));
    assert_eq!(
        updated["agent"]["instructions"],
        json!("saved instructions")
    );
    assert_eq!(
        updated["agent"]["tools"].as_array().expect("tools").len(),
        1
    );

    // A deleted agent no longer accepts new sessions but keeps existing ones.
    let (status, deleted) = send(
        &harness.router,
        Method::DELETE,
        &format!("/v1/agents/{agent_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let (status, fetched) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-saved",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["agent"]["id"], json!(agent_id));
    assert_eq!(
        fetched["agent"]["tools"].as_array().expect("tools").len(),
        1
    );
    let (status, page) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions?agent_id={agent_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["data"].as_array().expect("page").len(), 1);

    // The existing session still attaches by its stored snapshot.
    let (status, attached) = create_session(
        &harness,
        json!({ "logicalId": "agent-saved", "agent_id": agent_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{attached}");
    assert_eq!(attached["created"], json!(false));
    assert_eq!(attached["agent"]["model"], json!("session-model"));
    assert_eq!(
        attached["agent"]["tools"].as_array().expect("tools").len(),
        1
    );

    let (status, missing) = create_session(
        &harness,
        json!({ "logicalId": "agent-after-delete", "agent_id": agent_id }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["error"]["code"], json!("unknown_agent"));
    assert!(harness
        .store
        .swarm_get_session("agent-after-delete")
        .await
        .expect("store")
        .is_none());
}

#[tokio::test]
async fn same_logical_id_uses_stored_agent_and_rejects_rebind() {
    let harness = session_harness();
    let first = saved_agent(&harness, "saved-model").await;
    let second = saved_agent(&harness, "other-model").await;
    let body = json!({ "logicalId": "agent-attach", "agent_id": first });
    let (status, created) = create_session(&harness, body.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    // The same selector attaches without re-reading the registry.
    let (status, attached) = create_session(&harness, body).await;
    assert_eq!(status, StatusCode::OK, "{attached}");
    assert_eq!(attached["created"], json!(false));
    assert_agent_projection(&attached["agent"], &first, "saved-model");

    // Rebinding in either direction is an identity conflict.
    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-attach", "agent_id": second }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], json!("identity_conflict"));
    assert_eq!(error["error"]["details"]["field"], json!("agent_id"));

    let (status, error) = create_session(&harness, json!({ "logicalId": "agent-attach" })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["details"]["field"], json!("agent_id"));

    // Explicit overrides are validated before they are compared.
    let (status, error) = create_session(
        &harness,
        json!({
            "logicalId": "agent-attach",
            "agent_id": first,
            "agent": { "instructions": "different" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(
        error["error"]["details"]["field"],
        json!("agent.instructions")
    );

    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-attach", "agent_id": first, "agent": { "tools": [] } }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["details"]["field"], json!("agent.tools"));

    let (status, error) = create_session(
        &harness,
        json!({
            "logicalId": "agent-attach",
            "agent_id": first,
            "agent": { "model": "different-model" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], json!("model_not_supported"));

    // A root session cannot become saved either.
    let (status, root) = create_session(&harness, json!({ "logicalId": "agent-root" })).await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-root", "agent_id": first }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["details"]["field"], json!("agent_id"));
}

#[tokio::test]
async fn root_selector_on_an_existing_root_session_is_an_unknown_agent() {
    let harness = session_harness();
    let (status, root) = create_session(&harness, json!({ "logicalId": "agent-root" })).await;
    assert_eq!(status, StatusCode::CREATED, "{root}");
    assert_eq!(root["agent"]["id"], json!("root"));

    // `agent_id: "root"` is a saved-registry selector, never an attach to the
    // existing root row.
    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-root", "agent_id": "root" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));
    assert_eq!(error["error"]["details"]["received"], json!("root"));
}

#[tokio::test]
async fn explicit_overrides_equal_to_the_snapshot_attach_with_200() {
    let harness = session_harness();
    let tool = json!({
        "type": "mcp",
        "server_label": "plain-mcp",
        "transport": {"type": "http", "server_url": "https://plain.example.test/mcp"},
        "allowed_tools": ["read"]
    });
    let agent = create_agent(
        &harness.router,
        json!({
            "model": "plain-model",
            "instructions": "plain instructions",
            "tools": [tool.clone()]
        }),
    )
    .await;
    let agent_id = agent["id"].as_str().expect("agent id").to_owned();
    let (status, created) = create_session(
        &harness,
        json!({ "logicalId": "agent-equal", "agent_id": agent_id }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    // Repeating the persisted values explicitly is an accepted attach, not a
    // conflict.
    let (status, attached) = create_session(
        &harness,
        json!({
            "logicalId": "agent-equal",
            "agent_id": agent_id,
            "agent": { "instructions": "plain instructions", "tools": [tool] }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{attached}");
    assert_eq!(attached["created"], json!(false));
    assert_eq!(attached["agent"]["id"], json!(agent_id));
    assert_eq!(
        attached["agent"]["tools"][0]["allowed_tools"],
        json!(["read"])
    );
}

#[tokio::test]
async fn inline_tool_overrides_keep_peri_extensions_in_the_row() {
    let harness = session_harness();
    let agent_id = saved_agent(&harness, "saved-model").await;
    let (status, created) = create_session(
        &harness,
        json!({
            "logicalId": "agent-inline-tools",
            "agent_id": agent_id,
            "agent": {
                "tools": [{
                    "type": "mcp",
                    "server_label": "inline-mcp",
                    "server_url": "https://inline.example.test/mcp",
                    "allowed_tools": {"tool_names": ["read"], "read_only": false},
                    "require_approval": "always",
                    "defer_loading": false
                }]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    // The public projection has no filter-object form and never publishes the
    // Peri extensions; the row must still keep the declaration verbatim.
    assert_eq!(created["agent"]["tools"][0]["allowed_tools"], Value::Null);
    let row = harness
        .store
        .swarm_get_session("agent-inline-tools")
        .await
        .expect("store")
        .expect("row");
    let declaration = serde_json::to_value(&row.mcp_tools[0]).expect("declaration");
    assert_eq!(
        declaration["allowed_tools"],
        json!({"tool_names": ["read"], "read_only": false})
    );
    assert_eq!(declaration["require_approval"], json!("always"));
    assert_eq!(declaration["defer_loading"], json!(false));

    // The historical array form is forwarded and projected.
    let (status, array_created) = create_session(
        &harness,
        json!({
            "logicalId": "agent-inline-array",
            "agent_id": agent_id,
            "agent": {
                "tools": [{
                    "type": "mcp",
                    "server_label": "inline-array",
                    "server_url": "https://inline.example.test/array",
                    "allowed_tools": ["read", "write"],
                    "require_approval": "never"
                }]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{array_created}");
    assert_eq!(
        array_created["agent"]["tools"][0]["allowed_tools"],
        json!(["read", "write"])
    );
    let row = harness
        .store
        .swarm_get_session("agent-inline-array")
        .await
        .expect("store")
        .expect("row");
    let declaration = serde_json::to_value(&row.mcp_tools[0]).expect("declaration");
    assert_eq!(declaration["allowed_tools"], json!(["read", "write"]));
    assert_eq!(declaration["require_approval"], json!("never"));
}

#[tokio::test]
async fn local_shape_errors_do_not_create_the_default_workspace_directory() {
    let harness = session_harness();
    for (logical_id, body) in [
        (
            "agent-cwd-bad-selector",
            json!({ "logicalId": "agent-cwd-bad-selector", "agent_id": true }),
        ),
        (
            "agent-cwd-legacy",
            json!({
                "logicalId": "agent-cwd-legacy",
                "agent_id": "agent_missing",
                "instructions": "legacy top-level"
            }),
        ),
        (
            "agent-cwd-bad-metadata",
            json!({
                "logicalId": "agent-cwd-bad-metadata",
                "metadata": { "team": 1 }
            }),
        ),
    ] {
        let (status, error) = create_session(&harness, body).await;
        assert!(
            status.is_client_error(),
            "{logical_id} must be a local 4xx: {status} {error}"
        );
        assert!(
            !harness.workspace.path().join(logical_id).exists(),
            "{logical_id} must not leave the default cwd directory behind"
        );
    }
}

#[tokio::test]
async fn invalid_or_unavailable_agent_does_not_admit_a_session() {
    let harness = session_harness();

    // Authentication is checked before the registry lookup.
    let (status, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(&json!({ "logicalId": "agent-noauth", "agent_id": "agent_missing" })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{value}");

    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-unknown", "agent_id": "agent_missing" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));
    assert_eq!(error["error"]["details"]["field"], json!("agent_id"));

    // An inline definition is not a fallback for a missed selector.
    let (status, error) = create_session(
        &harness,
        json!({
            "logicalId": "agent-unknown-inline",
            "agent_id": "agent_missing",
            "agent": {"model": "inline-model"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));

    // `agent_id: "root"` is an unknown saved agent, never the inline root.
    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-root-ref", "agent_id": "root" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["details"]["received"], json!("root"));

    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-stream-unknown", "agent_id": "agent_missing", "stream": true }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_agent"));

    // A NUL filter is rejected before it reaches a store.
    let (status, error) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?agent_id=agent%00id",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], json!("invalid_query"));
    assert_eq!(error["error"]["details"]["field"], json!("agent_id"));

    for body in [
        json!({ "logicalId": "agent-bad-id", "agent_id": null }),
        json!({ "logicalId": "agent-bad-id", "agent_id": 7 }),
        json!({ "logicalId": "agent-bad-id", "agent_id": "" }),
        json!({ "logicalId": "agent-bad-id", "agent_id": "a".repeat(65) }),
        json!({ "logicalId": "agent-bad-id", "agent_id": "agent\u{0000}id" }),
    ] {
        let (status, error) = create_session(&harness, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"]["code"], json!("invalid_input"), "{error}");
        assert_eq!(error["error"]["details"]["field"], json!("agent_id"));
    }

    // A legacy top-level field next to `agent_id` is a stated 422.
    for field in ["model", "instructions", "tools"] {
        let mut body = json!({ "logicalId": "agent-legacy", "agent_id": "agent_missing" });
        body[field] = if field == "tools" {
            json!([null])
        } else {
            Value::Null
        };
        let (status, error) = create_session(&harness, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {error}");
        assert_eq!(error["error"]["details"]["param"], json!(field));
        assert_eq!(
            error["error"]["details"]["reason"],
            json!("legacy_agent_alias_with_agent_id")
        );
    }

    // The registry itself accepts a definition this deployment cannot execute;
    // applying it is what fails.
    let unsupported = create_agent(
        &harness.router,
        json!({"model": "saved-model", "multi_agent": {"enabled": true}}),
    )
    .await;
    let unsupported_id = unsupported["id"].as_str().expect("id").to_owned();
    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-unsupported", "agent_id": unsupported_id }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["error"]["code"], json!("unsupported_contract"));
    assert_eq!(
        error["error"]["details"]["param"],
        json!("agent.multi_agent.enabled")
    );

    for logical_id in [
        "agent-unknown",
        "agent-unknown-inline",
        "agent-root-ref",
        "agent-bad-id",
        "agent-legacy",
        "agent-unsupported",
        "agent-stream-unknown",
    ] {
        assert!(
            harness
                .store
                .swarm_get_session(logical_id)
                .await
                .expect("store")
                .is_none(),
            "{logical_id} must not create a row"
        );
        assert!(
            harness
                .store
                .swarm_items_after(logical_id, 0, 10)
                .await
                .expect("items")
                .is_empty(),
            "{logical_id} must not record the initial input"
        );
    }
}

#[tokio::test]
async fn explicit_inline_defaults_and_saved_overrides_share_the_matrix() {
    let harness = session_harness();
    let agent_id = saved_agent(&harness, "saved-model").await;

    // Official defaults are accepted inline and never become a non-default
    // snapshot.
    let (status, created) = create_session(
        &harness,
        json!({
            "logicalId": "agent-inline-default",
            "agent": {
                "reasoning": {},
                "text": {"format": {"type": "text"}, "verbosity": "medium"},
                "service_tier": "auto",
                "multi_agent": {"enabled": false},
                "compaction": {},
                "experimental": {}
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["agent"]["id"], json!("root"));

    let (status, error) = create_session(
        &harness,
        json!({
            "logicalId": "agent-inline-reasoning",
            "agent": {"reasoning": {"effort": "high"}}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["error"]["details"]["param"], json!("agent.reasoning"));

    // A saved non-default can be cleared by an inline override before the
    // applicability check.
    let mut body = saved_agent_body("saved-model");
    body["reasoning"] = json!({"effort": "high"});
    let override_agent = create_agent(&harness.router, body).await;
    let override_id = override_agent["id"].as_str().expect("id").to_owned();
    let (status, created) = create_session(
        &harness,
        json!({
            "logicalId": "agent-override",
            "agent_id": override_id,
            "agent": {"reasoning": null}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["agent"]["reasoning"]["effort"], Value::Null);
    assert_eq!(created["agent"]["id"], json!(override_id));
    assert_eq!(created["agent"]["name"], json!("saved-name"));

    // `allowed_tools` stays a forwarded historical declaration.
    let (status, updated) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-override",
        Some(&json!({
            "agent": {
                "tools": [{
                    "type": "mcp",
                    "server_label": "updated-mcp",
                    "server_url": "https://mcp.example.test/other",
                    "allowed_tools": ["write"]
                }]
            }
        })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(
        updated["agent"]["tools"][0]["allowed_tools"],
        json!(["write"])
    );

    // Unknown selector spellings and rebinding are unknown fields.
    let (status, error) = create_session(
        &harness,
        json!({ "logicalId": "agent-nested", "agent": {"agent_id": agent_id} }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["code"], json!("unknown_field"));
    assert_eq!(error["error"]["details"]["field"], json!("agent.agent_id"));

    let (status, error) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-override",
        Some(&json!({ "agent_id": agent_id })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["details"]["field"], json!("agent_id"));

    let (status, error) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-override",
        Some(&json!({ "agent": {"id": "other"} })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["error"]["details"]["field"], json!("agent.id"));

    // PATCH is not the official update verb.
    let (status, _) = send(
        &harness.router,
        Method::PATCH,
        "/v1/agents/sessions/agent-override",
        Some(&json!({ "agent": {"model": "m"} })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

fn user_input(text: &str) -> InputSubmission {
    InputSubmission {
        input_id: Uuid::now_v7().to_string(),
        kind: InputKind::User,
        mode: InputMode::Turn,
        text: Some(text.to_owned()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

fn session_agent_from(event: &StreamEvent) -> Option<peri_swarm::domain::SessionAgentResource> {
    let StreamEvent::Official(event) = event else {
        return None;
    };
    match event {
        OfficialEvent::SessionInProgress { session, .. }
        | OfficialEvent::SessionIdle { session, .. }
        | OfficialEvent::SessionFailed { session, .. } => Some(session.agent.clone()),
        _ => None,
    }
}

#[tokio::test]
async fn live_and_replayed_frames_carry_the_frozen_agent() {
    let harness = session_harness();
    let agent_id = saved_agent(&harness, "saved-model").await;
    let (status, _) = create_session(
        &harness,
        json!({ "logicalId": "agent-live", "agent_id": agent_id }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    // The live frames read the frozen snapshot: deleting the registry entry
    // before the turn starts must not change what the stream reports.
    let (status, deleted) = send(
        &harness.router,
        Method::DELETE,
        &format!("/v1/agents/{agent_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let logical_id = LogicalId::parse("agent-live").expect("id");

    let subscription = harness
        .service
        .subscribe(&logical_id, EventCursor::Tail)
        .await
        .expect("subscription");
    harness
        .service
        .submit_input(&logical_id, user_input("hello"))
        .await
        .expect("turn");

    let (_, mut live) = subscription.into_parts();
    let mut live_agent = None;
    while let Ok(stream_event) = tokio::time::timeout(Duration::from_millis(500), live.recv()).await
    {
        let Ok(stream_event) = stream_event else {
            break;
        };
        if let Some(agent) = session_agent_from(&stream_event) {
            live_agent = Some(agent);
        }
    }
    let live_agent = live_agent.expect("live session snapshot");
    assert_eq!(live_agent.id, agent_id);
    assert_eq!(live_agent.tools.len(), 1);
    assert_eq!(live_agent.tools[0].server_label, "saved-mcp");

    let replay = harness
        .service
        .subscribe(&logical_id, EventCursor::START)
        .await
        .expect("replay");
    let replayed_agent = replay
        .backlog()
        .iter()
        .rev()
        .find_map(session_agent_from)
        .expect("replayed session snapshot");
    assert_eq!(replayed_agent, live_agent);
    assert_eq!(replayed_agent.name.as_deref(), Some("saved-name"));
    assert_eq!(
        replayed_agent.instructions.as_deref(),
        Some("saved instructions")
    );

    // The same snapshot serves an update after the registry entry is gone.
    let (status, updated) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-live",
        Some(&json!({ "agent": { "model": "after-delete-model" } })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["agent"]["id"], json!(agent_id));
    assert_eq!(updated["agent"]["model"], json!("after-delete-model"));
    assert_eq!(
        updated["agent"]["tools"][0]["server_label"],
        json!("saved-mcp")
    );
}
