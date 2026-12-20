//! Official `sessions` resource surface beyond the original five routes:
//! `sessions.list`/`update`/`delete`, `turns.list`/`retrieve`, and the explicit
//! `404` for official resources the gateway cannot map.
//!
//! The tests drive the real axum router over the in-memory service/store; the
//! actor path is covered by `actor_runtime_test.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{InputState, ItemOrder, SessionsWindow, TurnStatus, TurnsWindow};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, TurnPolicy};
use peri_swarm::store::{
    InputPut, MemorySwarmStore, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
    SwarmTurnUsageRow,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "test-deployment-key";

struct Harness {
    router: Router,
    _workspace: TempDir,
    store: Arc<MemorySwarmStore>,
}

fn harness_with(policy: TurnPolicy) -> Harness {
    let workspace = tempfile::tempdir().expect("workspace");
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config = SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config");
    let store = Arc::new(MemorySwarmStore::new());
    let service = Arc::new(InMemorySwarmService::new(
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        ServiceConfig {
            turn_policy: policy,
            ..ServiceConfig::default()
        },
    ));
    Harness {
        router: build_router(AppState::new(service, Arc::new(config))),
        _workspace: workspace,
        store,
    }
}

fn harness() -> Harness {
    harness_with(TurnPolicy::Immediate)
}

fn request(method: Method, uri: &str, body: Option<Value>, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let body = match body {
        Some(value) => Body::from(value.to_string()),
        None => Body::empty(),
    };
    builder.body(body).expect("request")
}

async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(request(method, uri, body, token))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            panic!(
                "non-JSON response ({status}): {}",
                String::from_utf8_lossy(&bytes)
            )
        })
    };
    (status, value)
}

/// `POST` with an explicit content-type (or none) and a raw body string, so
/// the "no body at all" shape the official SDK sends stays expressible.
async fn send_raw(
    harness: &Harness,
    uri: &str,
    content_type: Option<&str>,
    body: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"));
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    let response = harness
        .router
        .clone()
        .oneshot(builder.body(Body::from(body.to_owned())).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("json")
    };
    (status, value)
}

async fn stored_session(harness: &Harness, logical_id: &str) -> SwarmSessionRow {
    harness
        .store
        .swarm_get_session(logical_id)
        .await
        .expect("row")
        .expect("session")
}

async fn create(harness: &Harness, body: Value) -> (StatusCode, Value) {
    send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body),
        Some(TOKEN),
    )
    .await
}

fn input_id(index: u64) -> String {
    format!("0192f0c5-0000-7000-8000-{:012}", index)
}

async fn submit(
    harness: &Harness,
    logical_id: &str,
    index: u64,
    text: &str,
) -> (StatusCode, Value) {
    send(
        &harness.router,
        Method::POST,
        &format!("/v1/agents/sessions/{logical_id}/events"),
        Some(json!({ "inputId": input_id(index), "text": text })),
        Some(TOKEN),
    )
    .await
}

fn turn_id(index: u64) -> String {
    format!("turn_input_{}", input_id(index))
}

// ── create / get / list / update round trips ───────────────────────────────

#[tokio::test]
async fn create_get_and_list_round_trip_metadata_and_prompt_cache() {
    let harness = harness();
    let (status, created) = create(
        &harness,
        json!({
            "logicalId": "agent-a",
            "metadata": { "team": "alpha", "env": "dev" },
            "prompt_cache_options": { "ttl": "12h" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["metadata"]["team"], json!("alpha"));
    assert_eq!(created["metadata"]["env"], json!("dev"));
    assert_eq!(created["prompt_cache_options"]["ttl"], json!("12h"));
    assert!(
        created.get("promptCacheOptions").is_none(),
        "the official SDK reads only `prompt_cache_options`: {created}"
    );

    let (status, read) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-a",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["metadata"], created["metadata"]);
    assert_eq!(
        read["prompt_cache_options"],
        created["prompt_cache_options"]
    );
    assert!(read.get("promptCacheOptions").is_none());

    // A second session without metadata proves filters and default order.
    let (status, second) = create(&harness, json!({ "logicalId": "agent-b" })).await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    assert_eq!(second["metadata"], json!({}));
    assert_eq!(second["prompt_cache_options"], json!(null));

    let (status, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["object"], json!("list"));
    assert_eq!(page["has_more"], json!(false));
    assert_eq!(page["hasMore"], json!(false));
    assert_eq!(page["nextCursor"], json!(null));
    let ids: Vec<&str> = page["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|session| session["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, vec!["agent-b", "agent-a"], "default order is desc");
    for session in page["data"].as_array().expect("data") {
        assert!(
            session.get("promptCacheOptions").is_none(),
            "list items must use the official spelling: {session}"
        );
    }

    let (status, filtered) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?metadata%5Bteam%5D=alpha",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    let data = filtered["data"].as_array().expect("data");
    assert_eq!(data.len(), 1);
    assert_eq!(data[0]["id"], json!("agent-a"));

    let (status, by_root) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?agent_id=root",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(by_root["data"].as_array().expect("data").len(), 2);

    let (status, other_agent) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?agent_id=someone-else",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(other_agent["data"].as_array().expect("data").len(), 0);
    assert_eq!(other_agent["has_more"], json!(false));

    // Keyset pagination: `after` is the last id of the previous page.
    let (status, first_page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?limit=1",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first_page["data"].as_array().expect("data").len(), 1);
    assert_eq!(first_page["data"][0]["id"], json!("agent-b"));
    assert_eq!(first_page["has_more"], json!(true));
    assert_eq!(first_page["hasMore"], json!(true));
    assert_eq!(first_page["nextCursor"], json!("agent-b"));

    let (status, second_page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?limit=1&after=agent-b",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second_page["data"][0]["id"], json!("agent-a"));
    assert_eq!(second_page["has_more"], json!(false));
    assert_eq!(second_page["nextCursor"], json!(null));

    let (status, asc) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?order=asc&limit=1",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(asc["data"][0]["id"], json!("agent-a"));
    assert_eq!(asc["nextCursor"], json!("agent-a"));
}

#[tokio::test]
async fn create_and_retrieve_expose_empty_official_default_fields() {
    let harness = harness();
    let (status, created) = create(&harness, json!({ "logicalId": "agent-defaults" })).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let (status, read) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-defaults",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");

    for (label, value) in [("create", &created), ("retrieve", &read)] {
        assert_eq!(value["required_actions"], json!([]), "{label}: {value}");
        assert_eq!(value["vault_ids"], json!([]), "{label}: {value}");
        assert_eq!(value["usage"], json!(null), "{label}: {value}");
        assert_eq!(value["error"], json!(null), "{label}: {value}");
        assert_eq!(
            value["environment"],
            json!({ "type": "none" }),
            "official EnvironmentResourceNone has only `type`: {label}: {value}"
        );
    }
}

#[tokio::test]
async fn session_times_use_official_snake_case_unix_seconds() {
    let harness = harness();
    let (status, created) = create(&harness, json!({ "logicalId": "agent-times" })).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    let (status, read) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-times",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");

    // Storage keeps RFC3339 strings; only the projection turns them into Unix
    // seconds, so the expected value comes from the row the create wrote.
    let row = stored_session(&harness, "agent-times").await;
    let expected_created_at = peri_swarm::domain::official::unix_from_rfc3339(&row.created_at);
    let expected_last_active_at =
        peri_swarm::domain::official::unix_from_rfc3339(&row.last_activity_at);

    for (label, value) in [("create", &created), ("retrieve", &read)] {
        let created_at = value["created_at"]
            .as_i64()
            .unwrap_or_else(|| panic!("{label}: `created_at` must be a JSON integer: {value}"));
        let last_active_at = value["last_active_at"]
            .as_i64()
            .unwrap_or_else(|| panic!("{label}: `last_active_at` must be a JSON integer: {value}"));
        assert_eq!(created_at, expected_created_at, "{label}: {value}");
        assert_eq!(last_active_at, expected_last_active_at, "{label}: {value}");
        assert!(
            created_at > 0 && last_active_at > 0,
            "{label}: the persisted RFC3339 times must yield real Unix seconds: {value}"
        );
        assert!(
            value.get("createdAt").is_none(),
            "{label}: the official `created_at` replaces `createdAt`: {value}"
        );
        assert!(
            value.get("lastActivityAt").is_none(),
            "{label}: the official `last_active_at` replaces `lastActivityAt`: {value}"
        );
    }
    assert_eq!(created["created_at"], read["created_at"]);
    assert_eq!(created["last_active_at"], read["last_active_at"]);
}

#[tokio::test]
async fn prompt_cache_options_empty_object_uses_the_official_default_ttl() {
    let harness = harness();
    let (status, created) = create(
        &harness,
        json!({
            "logicalId": "agent-default-ttl",
            "prompt_cache_options": {}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(
        created["prompt_cache_options"],
        json!({ "ttl": "30m" }),
        "official PromptCacheOptions.ttl defaults to 30m: {created}"
    );

    // Omission still keeps the stored value on attach.
    let (status, attached) = create(&harness, json!({ "logicalId": "agent-default-ttl" })).await;
    assert_eq!(status, StatusCode::OK, "{attached}");
    assert_eq!(attached["prompt_cache_options"], json!({ "ttl": "30m" }));

    // `{}` is an explicit 30m value, so it matches the stored default...
    let (status, same) = create(
        &harness,
        json!({
            "logicalId": "agent-default-ttl",
            "prompt_cache_options": {}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{same}");

    // ...and `null` still means "unset", which conflicts with 30m.
    let (status, error) = create(
        &harness,
        json!({ "logicalId": "agent-default-ttl", "prompt_cache_options": null }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], json!("identity_conflict"));

    // A session with no configured value can adopt the default explicitly;
    // `null` still clears it, and omission keeps whatever is stored.
    let (status, _) = create(&harness, json!({ "logicalId": "agent-unset-ttl" })).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, set) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-unset-ttl",
        Some(json!({ "prompt_cache_options": {} })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    assert_eq!(set["prompt_cache_options"], json!({ "ttl": "30m" }));

    let (status, kept) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-unset-ttl",
        Some(json!({})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["prompt_cache_options"], json!({ "ttl": "30m" }));

    let (status, cleared) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-unset-ttl",
        Some(json!({ "prompt_cache_options": null })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["prompt_cache_options"], json!(null));
}

#[tokio::test]
async fn session_list_query_and_create_validation_are_explicit() {
    let harness = harness();
    let long_key = "k".repeat(65);
    let long_value = "v".repeat(513);
    let mut too_many = serde_json::Map::new();
    for index in 0..17 {
        too_many.insert(format!("k{index}"), json!("v"));
    }

    for body in [
        json!({ "logicalId": "agent-1", "prompt_cache_options": { "ttl": "5m" } }),
        json!({ "logicalId": "agent-1", "prompt_cache_options": { "ttl": 30 } }),
        json!({ "logicalId": "agent-1", "prompt_cache_options": { "other": true } }),
        json!({ "logicalId": "agent-1", "metadata": { "k": 1 } }),
        json!({ "logicalId": "agent-1", "metadata": { long_key.clone(): "v" } }),
        json!({ "logicalId": "agent-1", "metadata": { "k": long_value.clone() } }),
        json!({ "logicalId": "agent-1", "metadata": Value::Object(too_many) }),
    ] {
        let (status, error) = create(&harness, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(error["error"]["code"], json!("invalid_input"), "{error}");
        assert!(
            error["error"]["details"]["field"].as_str().is_some(),
            "validation must name the field: {error}"
        );
    }

    let queries = vec![
        "cursor=whatever".to_owned(),
        "limit=0".to_owned(),
        "limit=501".to_owned(),
        "limit=abc".to_owned(),
        "order=sideways".to_owned(),
        "metadata%5B%5D=x".to_owned(),
        format!("metadata%5Bk%5D={}", "v".repeat(513)),
    ];
    for query in queries {
        let (status, error) = send(
            &harness.router,
            Method::GET,
            &format!("/v1/agents/sessions?{query}"),
            None,
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {error}");
        assert_eq!(error["error"]["code"], json!("invalid_query"), "{query}");
    }
}

#[path = "session_resources_test/artifacts.rs"]
mod artifacts;
#[path = "session_resources_test/flow.rs"]
mod flow;
#[path = "session_resources_test/update.rs"]
mod update;
#[path = "session_resources_test/usage.rs"]
mod usage;
