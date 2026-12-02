//! HTTP contract for the saved-Agents registry (`/v1/agents`).
//!
//! Golden shapes follow `openai@7.60.0` `Agent`; the state store is the
//! in-memory implementation, so the assertions cover request validation,
//! official field round-trips, pagination, delete and error envelopes without a
//! PostgreSQL dependency.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{
    AutomationCreatedBy, AutomationEnvironment, AutomationRow, AutomationSchedule,
    AutomationStatus, AutomationTarget,
};
use peri_swarm::http::{build_router, AppState, MAX_BODY_BYTES};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, SwarmService};
use peri_swarm::store::{AutomationStore, MemorySwarmStore, SwarmStore};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "test-deployment-key";

fn config(workspace: &TempDir) -> Arc<SwarmConfig> {
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    Arc::new(SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config"))
}

fn harness() -> Router {
    harness_with_store().0
}

fn harness_with_store() -> (Router, Arc<MemorySwarmStore>) {
    let workspace = tempfile::tempdir().expect("workspace");
    let service: Arc<dyn SwarmService> =
        Arc::new(InMemorySwarmService::in_memory(ServiceConfig::default()));
    let store = Arc::new(MemorySwarmStore::new());
    let registry: Arc<dyn SwarmStore> = store.clone();
    let router = build_router(
        AppState::new(service, config(&workspace)).with_registry(Arc::clone(&registry)),
    );
    (router, store)
}

fn harness_without_registry() -> Router {
    let workspace = tempfile::tempdir().expect("workspace");
    let service: Arc<dyn SwarmService> =
        Arc::new(InMemorySwarmService::in_memory(ServiceConfig::default()));
    build_router(AppState::new(service, config(&workspace)))
}

fn request(method: Method, uri: &str, body: Option<&Value>, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    builder.body(body).expect("request")
}

async fn send_raw(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = router.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, headers, value)
}

async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<&Value>,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let (status, _, value) = send_raw(router, request(method, uri, body, token)).await;
    (status, value)
}

async fn create_agent(router: &Router, body: Value) -> Value {
    let (status, value) = send(router, Method::POST, "/v1/agents", Some(&body), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    value
}

fn error_code(value: &Value) -> &str {
    value["error"]["code"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn create_resolves_the_official_defaults() {
    let router = harness();
    let agent = create_agent(&router, json!({"model": "gpt-5.1"})).await;

    assert!(agent["id"].as_str().unwrap().starts_with("agent_"));
    assert_eq!(agent["object"], "agent");
    assert_eq!(agent["model"], "gpt-5.1");
    assert!(agent["created_at"].as_i64().unwrap() > 0);
    assert!(agent["updated_at"].as_i64().unwrap() >= agent["created_at"].as_i64().unwrap());
    assert!(agent["name"].is_null());
    assert!(agent["instructions"].is_null());
    assert_eq!(agent["metadata"], json!({}));
    assert_eq!(agent["tools"], json!([]));
    assert_eq!(
        agent["multi_agent"],
        json!({"enabled": false, "max_concurrent_subagents": null})
    );
    assert_eq!(agent["reasoning"], json!({"effort": null, "summary": null}));
    assert_eq!(agent["service_tier"], "auto");
    assert_eq!(
        agent["text"],
        json!({"format": {"type": "text"}, "verbosity": "medium"})
    );
    assert_eq!(agent["compaction"], json!({"async": false}));
    assert_eq!(agent["experimental"], json!({"time_awareness": false}));
}

#[tokio::test]
async fn create_round_trips_every_official_field() {
    let router = harness();
    let body = json!({
        "model": "gpt-5.1",
        "instructions": "be precise",
        "name": "reviewer",
        "metadata": {"team": "swarm"},
        "multi_agent": {"enabled": true},
        "reasoning": {"effort": "high", "summary": "concise"},
        "service_tier": "priority",
        "text": {"format": {"type": "json_schema", "schema": {"type": "object"}}, "verbosity": "high"},
        "compaction": {"async": true},
        "experimental": {"time_awareness": true},
        "tools": [
            {
                "type": "mcp",
                "server_label": "search",
                "transport": {"type": "http", "server_url": "https://mcp.example.test", "headers": {"x-a": "b"}}
            },
            {"type": "function", "name": "lookup", "description": "lookup", "parameters": {"type": "object"}}
        ]
    });
    let agent = create_agent(&router, body).await;

    assert_eq!(agent["model"], "gpt-5.1");
    assert_eq!(agent["instructions"], "be precise");
    assert_eq!(agent["name"], "reviewer");
    assert_eq!(agent["metadata"], json!({"team": "swarm"}));
    assert_eq!(
        agent["multi_agent"],
        json!({"enabled": true, "max_concurrent_subagents": 6})
    );
    assert_eq!(
        agent["reasoning"],
        json!({"effort": "high", "summary": "concise"})
    );
    assert_eq!(agent["service_tier"], "priority");
    assert_eq!(
        agent["text"],
        json!({"format": {"type": "json_schema", "schema": {"type": "object"}}, "verbosity": "high"})
    );
    assert_eq!(agent["compaction"], json!({"async": true}));
    assert_eq!(agent["experimental"], json!({"time_awareness": true}));
    assert_eq!(agent["tools"][0]["type"], "mcp");
    assert_eq!(
        agent["tools"][0]["transport"]["server_url"],
        "https://mcp.example.test"
    );
    assert_eq!(agent["tools"][0]["connection_origin"], "service");
    assert_eq!(agent["tools"][0]["request_metadata"], json!({}));
    assert_eq!(agent["tools"][0]["required"], false);
    assert_eq!(agent["tools"][1]["type"], "function");
    assert_eq!(agent["tools"][1]["defer_loading"], false);
}

#[tokio::test]
async fn empty_instructions_are_accepted_but_empty_names_are_not() {
    let router = harness();
    let agent = create_agent(&router, json!({"model": "m", "instructions": ""})).await;
    assert_eq!(agent["instructions"], "");
    let id = agent["id"].as_str().unwrap();

    let (status, updated) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/{id}"),
        Some(&json!({"instructions": ""})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["instructions"], "");

    let (status, rejected) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/{id}"),
        Some(&json!({"name": ""})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    assert_eq!(error_code(&rejected), "invalid_input");
    assert_eq!(rejected["error"]["details"]["field"], "name");
}

#[tokio::test]
async fn create_rejects_invalid_fields() {
    let router = harness();
    let cases = [
        (json!({}), "model"),
        (json!({"model": null}), "model"),
        (json!({"model": ""}), "model"),
        (json!({"model": "x".repeat(257)}), "model"),
        (json!({"model": "m", "name": ""}), "name"),
        (json!({"model": "m", "metadata": {"k": 1}}), "metadata"),
        (
            json!({"model": "m", "multi_agent": {"enabled": true, "max_concurrent_subagents": 0}}),
            "multi_agent.max_concurrent_subagents",
        ),
        (
            json!({"model": "m", "multi_agent": {}}),
            "multi_agent.enabled",
        ),
        (
            json!({"model": "m", "reasoning": {"effort": "huge"}}),
            "reasoning.effort",
        ),
        (
            json!({"model": "m", "service_tier": "turbo"}),
            "service_tier",
        ),
        (
            json!({"model": "m", "text": {"format": {"type": "json_schema"}}}),
            "text.format.schema",
        ),
        (
            json!({"model": "m", "compaction": {"async": "yes"}}),
            "compaction.async",
        ),
        (json!({"model": "m", "experimental": null}), "experimental"),
        (json!({"model": "m", "tools": {}}), "tools"),
        (
            json!({"model": "m", "tools": [{"type": "nope"}]}),
            "tools[0]",
        ),
    ];
    for (body, field) in cases {
        let (status, value) = send(
            &router,
            Method::POST,
            "/v1/agents",
            Some(&body),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {value}");
        assert_eq!(error_code(&value), "invalid_input", "{body}: {value}");
        assert!(
            value["error"]["details"]["field"]
                .as_str()
                .is_some_and(|got| got.starts_with(field)),
            "{body}: expected field {field}, got {value}"
        );
    }

    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents",
        Some(&json!({"model": "m", "unknown": 1})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "unknown_field");
    assert_eq!(value["error"]["details"]["field"], "unknown");
}

#[tokio::test]
async fn create_rejects_an_oversized_tool_list() {
    let router = harness();
    let body = json!({
        "model": "m",
        "tools": [{
            "type": "function",
            "name": "big",
            "description": "x".repeat(3_200_000),
            "parameters": {}
        }]
    });
    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents",
        Some(&body),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(value["error"]["details"]["field"], "tools");
}

#[tokio::test]
async fn create_requires_a_json_object_body() {
    let router = harness();
    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents",
        Some(&json!([1, 2])),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "invalid_input");

    let (status, value) = send(&router, Method::POST, "/v1/agents", None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "invalid_input");

    let mut request = request(Method::POST, "/v1/agents", None, Some(TOKEN));
    request
        .headers_mut()
        .insert("content-type", "text/plain".parse().unwrap());
    *request.body_mut() = Body::from("{\"model\":\"m\"}");
    let (status, _, value) = send_raw(&router, request).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(error_code(&value), "invalid_content_type");

    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/agents")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(vec![b'x'; MAX_BODY_BYTES + 1]))
        .expect("oversized request");
    let (status, _, value) = send_raw(&router, request).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error_code(&value), "request_too_large");
}

#[tokio::test]
async fn retrieve_and_delete_use_the_official_shapes() {
    let router = harness();
    let agent = create_agent(&router, json!({"model": "m"})).await;
    let id = agent["id"].as_str().unwrap();

    let (status, fetched) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched, agent);

    let (status, value) = send(
        &router,
        Method::GET,
        "/v1/agents/agent_missing",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&value), "unknown_agent");

    let (status, deleted) = send(
        &router,
        Method::DELETE,
        &format!("/v1/agents/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        deleted,
        json!({"id": id, "deleted": true, "object": "agent.deleted"})
    );

    let (status, value) = send(
        &router,
        Method::DELETE,
        &format!("/v1/agents/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&value), "unknown_agent");
}

#[tokio::test]
async fn update_replaces_and_clears_official_fields() {
    let router = harness();
    let agent = create_agent(
        &router,
        json!({
            "model": "m",
            "name": "old",
            "instructions": "old instructions",
            "metadata": {"a": "b"},
            "multi_agent": {"enabled": true, "max_concurrent_subagents": 2},
            "tools": [{"type": "tool_search"}],
            "reasoning": {"effort": "low"},
            "service_tier": "flex",
            "text": {"verbosity": "low"},
            "compaction": {"async": true},
            "experimental": {"time_awareness": false}
        }),
    )
    .await;
    let id = agent["id"].as_str().unwrap();

    let clear = json!({
        "name": null,
        "instructions": null,
        "metadata": {},
        "multi_agent": null,
        "tools": null,
        "reasoning": null,
        "service_tier": null,
        "text": null,
        "compaction": {},
        "experimental": {"time_awareness": true}
    });
    let (status, updated) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/{id}"),
        Some(&clear),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["model"], "m");
    assert!(updated["name"].is_null());
    assert!(updated["instructions"].is_null());
    assert_eq!(updated["metadata"], json!({}));
    assert_eq!(
        updated["multi_agent"],
        json!({"enabled": false, "max_concurrent_subagents": null})
    );
    assert_eq!(updated["tools"], json!([]));
    assert_eq!(
        updated["reasoning"],
        json!({"effort": null, "summary": null})
    );
    assert_eq!(updated["service_tier"], "auto");
    assert_eq!(
        updated["text"],
        json!({"format": {"type": "text"}, "verbosity": "medium"})
    );
    assert_eq!(updated["compaction"], json!({"async": false}));
    assert_eq!(updated["experimental"], json!({"time_awareness": true}));
    assert!(updated["updated_at"].as_i64().unwrap() >= agent["updated_at"].as_i64().unwrap());

    // Omitted fields keep their stored value; an empty body is a valid no-op.
    let (status, unchanged) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unchanged["model"], "m");
    assert_eq!(unchanged["service_tier"], "auto");

    let (status, value) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/{id}"),
        Some(&json!({"model": null})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "invalid_input");

    let (status, value) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/{id}"),
        Some(&json!({"unknown": true})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "unknown_field");

    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/agent_missing",
        Some(&json!({"name": "x"})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&value), "unknown_agent");
}

#[tokio::test]
async fn list_paginates_by_the_id_cursor() {
    let router = harness();
    let mut ids = Vec::new();
    for name in ["first", "second", "third"] {
        let agent = create_agent(&router, json!({"model": "m", "name": name})).await;
        ids.push(agent["id"].as_str().unwrap().to_owned());
    }

    let (status, page) = send(
        &router,
        Method::GET,
        "/v1/agents?limit=2",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["object"], "list");
    assert_eq!(page["data"].as_array().unwrap().len(), 2);
    assert_eq!(page["has_more"], true);
    assert_eq!(page["hasMore"], true);
    let cursor = page["nextCursor"].as_str().expect("cursor").to_owned();
    let first_page: Vec<String> = page["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|agent| agent["id"].as_str().unwrap().to_owned())
        .collect();
    // The page is ordered by id, not by creation time (UUIDv7 random bits can
    // swap two ids minted in the same millisecond).
    assert_eq!(first_page[1], cursor);
    assert!(first_page[0] > first_page[1], "{first_page:?}");
    let remaining: Vec<&String> = ids.iter().filter(|id| !first_page.contains(id)).collect();
    assert_eq!(remaining.len(), 1);

    let (status, page) = send(
        &router,
        Method::GET,
        &format!("/v1/agents?limit=2&after={cursor}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["data"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], false);
    assert_eq!(&page["data"][0]["id"], remaining[0]);

    let smallest = ids.iter().min().unwrap();
    let (status, page) = send(
        &router,
        Method::GET,
        "/v1/agents?order=asc&limit=1",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&page["data"][0]["id"], smallest);

    for query in [
        "limit=0",
        "limit=21",
        "order=sideways",
        "unknown=1",
        "after=a&after=b",
    ] {
        let (status, value) = send(
            &router,
            Method::GET,
            &format!("/v1/agents?{query}"),
            None,
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {value}");
        assert_eq!(error_code(&value), "invalid_query", "{query}: {value}");
    }
}

#[tokio::test]
async fn delete_of_an_agent_referenced_by_an_automation_is_409() {
    let (router, store) = harness_with_store();
    let agent = create_agent(&router, json!({"model": "m"})).await;
    let id = agent["id"].as_str().unwrap();

    store
        .create_automation(AutomationRow {
            id: "auto_referencing".into(),
            created_at: 1,
            name: "nightly".into(),
            status: AutomationStatus::Active,
            pause_reason: None,
            created_by: AutomationCreatedBy::Developer,
            metadata: std::collections::BTreeMap::new(),
            schedule: AutomationSchedule::Once { run_at: 10 },
            next_run_at: Some(10),
            target: AutomationTarget::NewSession {
                agent: None,
                agent_id: Some(id.to_owned()),
                environment: AutomationEnvironment::None,
                input: Vec::new(),
                metadata: std::collections::BTreeMap::new(),
                vault_ids: Vec::new(),
                session_id: None,
            },
        })
        .await
        .expect("automation row");
    store
        .create_automation(AutomationRow {
            id: "auto_second".into(),
            created_at: 2,
            name: "weekly".into(),
            status: AutomationStatus::Active,
            pause_reason: None,
            created_by: AutomationCreatedBy::Developer,
            metadata: std::collections::BTreeMap::new(),
            schedule: AutomationSchedule::Once { run_at: 20 },
            next_run_at: Some(20),
            target: AutomationTarget::NewSession {
                agent: None,
                agent_id: Some(id.to_owned()),
                environment: AutomationEnvironment::None,
                input: Vec::new(),
                metadata: std::collections::BTreeMap::new(),
                vault_ids: Vec::new(),
                session_id: None,
            },
        })
        .await
        .expect("second automation row");

    let (status, value) = send(
        &router,
        Method::DELETE,
        &format!("/v1/agents/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "agent_in_use");
    let details = &value["error"]["details"];
    assert_eq!(details["received"], id);
    assert_eq!(details["automation_id"], "auto_referencing");
    assert_eq!(details["count"], 2);
}

#[tokio::test]
async fn routes_fail_closed_without_a_registry() {
    let router = harness_without_registry();
    for (method, uri, body) in [
        (Method::GET, "/v1/agents", None),
        (Method::POST, "/v1/agents", Some(json!({"model": "m"}))),
        (Method::GET, "/v1/agents/agent_x", None),
        (Method::GET, "/v1/agents/environments/templates", None),
    ] {
        let (status, value) = send(&router, method, uri, body.as_ref(), Some(TOKEN)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {value}");
        assert_eq!(error_code(&value), "registry_unavailable", "{uri}: {value}");
    }
}

#[tokio::test]
async fn the_contract_gate_precedes_parsing() {
    let router = harness();
    let (status, value) = send(&router, Method::GET, "/v1/agents", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error_code(&value), "unauthorized");
}

#[path = "http_agents_test/session_agent.rs"]
mod session_agent;

#[path = "http_agents_test/no_agents.rs"]
mod no_agents;
