use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, SSE_HEARTBEAT_MS_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{
    InputState, ItemOrder, McpHeader, McpToolSpec, SessionState, SessionsWindow, TurnsWindow,
};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, SwarmService, TurnPolicy};
use peri_swarm::store::{
    InputPut, MemorySwarmStore, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
    SwarmTurnUsageRow,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "test-deployment-key";

#[path = "http_contract/idempotency_keys.rs"]
mod idempotency_keys;
#[path = "http_contract/official_cancel.rs"]
mod official_cancel;

struct Harness {
    router: Router,
    workspace: TempDir,
}

fn config_for(workspace: &TempDir, heartbeat_ms: u64) -> SwarmConfig {
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
        (SSE_HEARTBEAT_MS_ENV.to_owned(), heartbeat_ms.to_string()),
    ]);
    SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config")
}

fn harness_with_service(service: Arc<dyn SwarmService>, heartbeat_ms: u64) -> (Router, TempDir) {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = Arc::new(config_for(&workspace, heartbeat_ms));
    (build_router(AppState::new(service, config)), workspace)
}

fn harness() -> Harness {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = Arc::new(config_for(&workspace, 15_000));
    let service = Arc::new(InMemorySwarmService::in_memory(ServiceConfig::default()));
    let router = build_router(AppState::new(service, config));
    Harness { router, workspace }
}

fn request(
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: Option<&str>,
    headers: &[(&str, &str)],
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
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
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let response = router
        .clone()
        .oneshot(request(method, uri, body, token, headers))
        .await
        .expect("response");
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

async fn create_session(harness: &Harness, body: Value) -> (StatusCode, Value) {
    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body),
        Some(TOKEN),
        &[("openai-beta", "agents=v1")],
    )
    .await;
    (status, value)
}

#[tokio::test]
async fn healthz_is_unauthenticated_and_session_routes_stay_gated() {
    let harness = harness();

    // The process entry's liveness probe carries no contract header and no
    // bearer: it must not require either, and must not open a session path.
    let (status, _, value) = send(&harness.router, Method::GET, "/healthz", None, None, &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value, json!({ "status": "ok" }));

    // Adding the probe must not widen the session surface.
    let (status, _, value) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-01",
        None,
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(value["error"]["code"], json!("unauthorized"));
}

#[tokio::test]
async fn missing_or_wrong_bearer_is_401_with_contract_header() {
    let harness = harness();
    let body = json!({ "logicalId": "agent-01" });

    let (status, headers, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body.clone()),
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(value["error"]["code"], json!("unauthorized"));
    assert_eq!(
        headers
            .get("x-peri-swarm-contract")
            .expect("contract")
            .to_str()
            .expect("ascii"),
        "1"
    );
    assert_eq!(
        headers
            .get("www-authenticate")
            .expect("challenge")
            .to_str()
            .expect("ascii"),
        "Bearer"
    );

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body),
        Some("wrong-key"),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(value["error"]["code"], json!("unauthorized"));
}

#[tokio::test]
async fn openai_beta_and_contract_headers_are_validated() {
    let harness = harness();
    let body = json!({ "logicalId": "agent-01" });

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body.clone()),
        Some(TOKEN),
        &[("openai-beta", "assistants=v2")],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("unsupported_beta"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body.clone()),
        Some(TOKEN),
        &[("x-peri-swarm-expect", "2")],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], json!("unsupported_contract"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body),
        Some(TOKEN),
        &[("openai-beta", "agents=v1"), ("x-peri-swarm-expect", "1")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
}

#[tokio::test]
async fn create_returns_the_documented_shape_and_sdk_aliases() {
    let harness = harness();
    let (status, value) = create_session(
        &harness,
        json!({
            "logicalId": "agent-01",
            "agent": { "model": "model-a", "instructions": "be brief" },
            "input": "hello"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(value["id"], json!("agent-01"));
    assert_eq!(value["object"], json!("agent.session"));
    assert_eq!(value["logicalId"], json!("agent-01"));
    assert_eq!(value["created"], json!(true));
    assert_eq!(value["state"], json!("idle"));
    // The create input is logged as a user message; the fake reply follows it.
    assert_eq!(value["lastItemSeq"], json!(2));
    assert_eq!(value["agent"]["model"], json!("model-a"));
    assert_eq!(value["agent"]["instructions"], json!("be brief"));
    assert_eq!(
        value["environment"],
        json!({ "type": "none" }),
        "official EnvironmentResourceNone has only `type`"
    );
    assert_eq!(value["sandbox"], json!(null));
    let root_session_id = value["rootSessionId"].as_str().expect("root id");
    assert!(uuid::Uuid::parse_str(root_session_id).is_ok());
    let cwd = value["cwd"].as_str().expect("cwd");
    assert!(std::path::Path::new(cwd).is_absolute());
    // C：`none` 环境没有沙箱绑定，公开 cwd 就是网关运行目录
    // （`<workspaceRoot>/<logicalId>`，`resolve_cwd` 规范化后）。
    let expected = std::fs::canonicalize(harness.workspace.path())
        .expect("canonical workspace")
        .join("agent-01");
    assert_eq!(cwd, expected.to_string_lossy());
}

#[tokio::test]
async fn create_is_idempotent_by_logical_id_and_cwd() {
    let harness = harness();
    let (status, first) = create_session(&harness, json!({ "logicalId": "agent-01" })).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, second) = create_session(&harness, json!({ "logicalId": "agent-01" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["created"], json!(false));
    assert_eq!(second["rootSessionId"], first["rootSessionId"]);
}

#[tokio::test]
async fn create_rejects_identity_model_and_validation_errors() {
    let harness = harness();
    let workspace = harness.workspace.path().to_string_lossy().into_owned();
    let (status, first) = create_session(
        &harness,
        json!({ "logicalId": "agent-01", "cwd": workspace }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");

    let other = harness.workspace.path().join("other");
    std::fs::create_dir_all(&other).expect("other dir");
    let (status, value) = create_session(
        &harness,
        json!({ "logicalId": "agent-01", "cwd": other.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], json!("identity_conflict"));

    let (status, value) = create_session(&harness, json!({ "logicalId": "bad id" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("invalid_logical_id"));

    let missing = std::env::temp_dir()
        .join("peri-swarm-missing-cwd")
        .join("definitely-missing");
    let (status, value) = create_session(
        &harness,
        json!({ "logicalId": "agent-02", "cwd": missing.to_string_lossy() }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("cwd_not_found"));

    let (status, value) = create_session(
        &harness,
        json!({ "logicalId": "agent-03", "cwd": "relative/path" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("cwd_not_normalizable"));
}

#[tokio::test]
async fn unknown_fields_and_out_of_scope_capabilities_are_diagnosable() {
    let harness = harness();

    let (status, value) = create_session(
        &harness,
        json!({ "logicalId": "agent-empty-vaults", "vault_ids": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(value["vault_ids"], json!([]));
    assert_eq!(value["environment"]["type"], json!("none"));

    let (status, value) = create_session(
        &harness,
        json!({ "logicalId": "agent-01", "agent": { "model": "m", "extra": true } }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("unknown_field"));

    let (status, value) = create_session(
        &harness,
        json!({
            "logicalId": "agent-01",
            "environment": { "type": "openai_hosted" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(value["environment"]["type"], json!("openai_hosted"));
    assert!(value["environment"]["id"].as_str().is_some());
    assert_eq!(value["sandbox"], json!(null));

    let (status, value) = create_session(
        &harness,
        json!({ "logicalId": "agent-01", "environment": { "type": "container" } }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], json!("unsupported_environment"));

    let (status, value) = create_session(
        &harness,
        json!({
            "logicalId": "agent-01",
            "environment": { "type": "none", "environment_id": "env-1" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value["error"]["code"], json!("unsupported_environment"));
}

#[tokio::test]
async fn instructions_and_model_limits_are_enforced() {
    let harness = harness();
    let long_instructions = "x".repeat(64 * 1024 + 1);
    let (status, value) = create_session(
        &harness,
        json!({ "logicalId": "agent-01", "instructions": long_instructions }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("invalid_input"));
    assert_eq!(value["error"]["details"]["field"], json!("instructions"));

    let configured = Arc::new(InMemorySwarmService::in_memory(ServiceConfig {
        model: Some("deployment-model".to_owned()),
        ..ServiceConfig::default()
    }));
    let (router, _workspace) = harness_with_service(configured, 15_000);
    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01", "model": "other-model" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("model_not_supported"));
}

#[tokio::test]
async fn create_identity_includes_instructions() {
    let harness = harness();
    let (status, first) = create_session(
        &harness,
        json!({ "logicalId": "agent-01", "instructions": "A" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["agent"]["instructions"], json!("A"));

    let (status, conflict) = create_session(
        &harness,
        json!({ "logicalId": "agent-01", "instructions": "B" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"]["code"], json!("identity_conflict"));
    assert_eq!(conflict["error"]["details"]["field"], json!("instructions"));

    let (status, reused) = create_session(
        &harness,
        json!({ "logicalId": "agent-01", "instructions": "A" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reused}");
    assert_eq!(reused["created"], json!(false));
    assert_eq!(reused["agent"]["instructions"], json!("A"));
}

#[tokio::test]
async fn instructions_updates_are_422_and_models_still_update() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;

    for instructions in [json!("be terse"), Value::Null, json!({ "text": "x" })] {
        let (status, _, value) = send(
            &harness.router,
            Method::POST,
            "/v1/agents/sessions/agent-01",
            Some(json!({ "agent": { "instructions": instructions } })),
            Some(TOKEN),
            &[("openai-beta", "agents=v1")],
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
        assert_eq!(value["error"]["code"], json!("unsupported_contract"));
        assert_eq!(
            value["error"]["details"]["field"],
            json!("agent.instructions")
        );
        assert_eq!(
            value["error"]["details"]["reason"],
            json!("frozen_at_session_create")
        );
    }

    // `agent.model` 不受连坐，仍是可更新字段。
    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01",
        Some(json!({ "agent": { "model": "model-b" } })),
        Some(TOKEN),
        &[("openai-beta", "agents=v1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["agent"]["model"], json!("model-b"));

    // `deny_unknown_fields` 仍然生效：未知 agent 字段是 400，不是 422。
    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01",
        Some(json!({ "agent": { "model": "model-b", "extra": true } })),
        Some(TOKEN),
        &[("openai-beta", "agents=v1")],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(value["error"]["code"], json!("unknown_field"));
}

#[tokio::test]
async fn get_session_returns_state_or_404() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;

    let (status, _, value) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-01",
        None,
        Some(TOKEN),
        &[("openai-beta", "agents=v1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["logicalId"], json!("agent-01"));
    assert_eq!(value["state"], json!("idle"));
    assert_eq!(value["turn"]["requestId"], json!(null));
    assert_eq!(value["lastItemSeq"], json!(0));

    let (status, _, value) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/missing",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], json!("unknown_agent"));
}

#[tokio::test]
async fn session_status_projects_idle_in_progress_and_failed() {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = Arc::new(config_for(&workspace, 15_000));
    let store = Arc::new(MemorySwarmStore::new());
    let service = Arc::new(InMemorySwarmService::new(
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        ServiceConfig {
            turn_policy: TurnPolicy::Manual,
            ..ServiceConfig::default()
        },
    ));
    let router = build_router(AppState::new(service, config));

    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");

    let (_, _, view) = send(
        &router,
        Method::GET,
        "/v1/agents/sessions/agent-01",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(view["state"], json!("idle"));
    assert_eq!(view["status"], json!("idle"));
    assert_eq!(view["turn"]["requestId"], json!(null));

    // `Manual` keeps the turn open: the session reports `in_progress` while a
    // turn is in flight, and never a fabricated `requires_action`.
    let (status, _, accepted) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "hello" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    let (_, _, view) = send(
        &router,
        Method::GET,
        "/v1/agents/sessions/agent-01",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(view["state"], json!("running"));
    assert_eq!(view["status"], json!("in_progress"));
    assert!(view["turn"]["requestId"].is_string(), "{view}");
    assert!(view.get("requiresAction").is_none(), "{view}");

    // A durable `failed` row with no open turn reports `failed`.
    send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-02" })),
        Some(TOKEN),
        &[],
    )
    .await;
    store
        .swarm_update_session(SwarmSessionUpdate {
            logical_id: "agent-02".to_owned(),
            state: SessionState::Failed,
            last_item_seq: 0,
            last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        })
        .await
        .expect("mark failed");
    let (status, _, view) = send(
        &router,
        Method::GET,
        "/v1/agents/sessions/agent-02",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["state"], json!("failed"));
    assert_eq!(view["status"], json!("failed"));
}

#[tokio::test]
async fn accepted_input_returns_202_before_the_turn_runs() {
    let deferred = Arc::new(InMemorySwarmService::in_memory(ServiceConfig {
        turn_policy: TurnPolicy::Deferred,
        ..ServiceConfig::default()
    }));
    let (router, _workspace) = harness_with_service(deferred, 15_000);
    send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;

    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "hello" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    assert_eq!(value["accepted"], json!(true));
    assert_eq!(value["disposition"], json!("inserted"));
    assert_eq!(
        value["lastItemSeq"],
        json!(1),
        "acceptance persists the receipt and user item but not the reply: {value}"
    );

    // The turn runs out of band after the response; its assistant frame becomes
    // visible without the POST ever carrying the terminal.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (_, _, page) = send(
            &router,
            Method::GET,
            "/v1/agents/sessions/agent-01/items",
            None,
            Some(TOKEN),
            &[],
        )
        .await;
        if page["lastItemSeq"] == json!(2) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the deferred turn did not run: {page}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn event_submission_is_idempotent_and_conflicts_are_visible() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;
    let input_id = uuid::Uuid::now_v7().to_string();
    let body = json!({
        "inputId": input_id,
        "kind": "user",
        "mode": "turn",
        "text": "hello"
    });

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(body.clone()),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(value["accepted"], json!(true));
    assert_eq!(value["disposition"], json!("inserted"));
    // user message (acceptance) + fake assistant reply.
    assert_eq!(value["lastItemSeq"], json!(2));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(body),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(value["disposition"], json!("existing"));
    assert_eq!(value["lastItemSeq"], json!(2));

    let (status, _, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-01/items?order=asc",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        2,
        "a replayed inputId must not duplicate the user frame"
    );
    assert_eq!(items[0]["seq"], json!(1));
    assert_eq!(items[0]["kind"], json!("message"));
    assert_eq!(items[0]["payload"]["role"], json!("user"));
    assert_eq!(items[0]["payload"]["text"], json!("hello"));
    assert_eq!(items[0]["payload"]["inputId"], json!(input_id));
    assert_eq!(items[0]["id"], items[0]["itemId"]);
    assert_eq!(items[0]["itemId"], json!(format!("itim_input_{input_id}")));
    assert_eq!(items[1]["seq"], json!(2));
    assert_eq!(items[1]["payload"]["text"], json!("fake-echo: hello"));
    assert_eq!(page["lastItemSeq"], json!(2));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": input_id, "text": "different" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], json!("input_conflict"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "text": "missing id" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("invalid_input"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "   " })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("empty_input"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "attachments": [{ "type": "image", "url": "https://example.invalid/x" }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("invalid_input"));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "text": "hello",
            "unexpected": true
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("unknown_field"));
}

/// The fake records `openai_hosted` without contacting the sandbox service, so
/// this exercises the same item path the actor uses for hosted sessions.
#[tokio::test]
async fn hosted_session_items_carry_user_and_assistant_frames() {
    let harness = harness();
    let (status, created) = create_session(
        &harness,
        json!({
            "logicalId": "agent-hosted",
            "environment": { "type": "openai_hosted" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["environment"]["type"], json!("openai_hosted"));

    let input_id = uuid::Uuid::now_v7().to_string();
    let (status, _, ack) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-hosted/events",
        Some(json!({
            "inputId": input_id,
            "kind": "user",
            "mode": "turn",
            "text": "hosted hello"
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{ack}");
    assert_eq!(ack["lastItemSeq"], json!(2));

    let (status, _, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-hosted/items?order=asc",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(
        items
            .iter()
            .map(|item| item["seq"].as_u64().expect("seq"))
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(items[0]["payload"]["role"], json!("user"));
    assert_eq!(items[0]["payload"]["text"], json!("hosted hello"));
    assert_eq!(items[0]["itemId"], json!(format!("itim_input_{input_id}")));
    assert_eq!(
        items[1]["payload"]["text"],
        json!("fake-echo: hosted hello")
    );
    assert_eq!(page["lastItemSeq"], json!(2));
    assert_eq!(page["hasMore"], json!(false));
}

#[tokio::test]
async fn idempotency_key_header_can_supply_the_input_id() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;
    let input_id = uuid::Uuid::now_v7().to_string();

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "text": "via header" })),
        Some(TOKEN),
        &[("idempotency-key", input_id.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    assert_eq!(value["inputId"], json!(input_id));

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "x" })),
        Some(TOKEN),
        &[("idempotency-key", input_id.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"]["code"], json!("invalid_input"));
}

#[tokio::test]
async fn official_events_envelope_is_accepted_with_an_idempotency_key() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;
    let input_id = uuid::Uuid::now_v7().to_string();
    let body = json!({
        "events": [{
            "type": "agent.session.input.message",
            "input": [{
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "hello" },
                    { "type": "input_text", "text": "official sdk" }
                ]
            }]
        }]
    });

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(body.clone()),
        Some(TOKEN),
        &[("idempotency-key", input_id.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    assert_eq!(value["accepted"], json!(true));
    assert_eq!(value["disposition"], json!("inserted"));
    assert_eq!(value["inputId"], json!(input_id));

    let (status, _, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-01/items?order=asc",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "{page}");
    assert_eq!(items[0]["payload"]["role"], json!("user"));
    assert_eq!(items[0]["payload"]["text"], json!("hello\nofficial sdk"));
    assert_eq!(items[0]["payload"]["inputId"], json!(input_id));
    assert_eq!(items[0]["itemId"], json!(format!("itim_input_{input_id}")));
    assert_eq!(
        items[1]["payload"]["text"],
        json!("fake-echo: hello\nofficial sdk")
    );

    let (status, _, replay) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(body),
        Some(TOKEN),
        &[("idempotency-key", input_id.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{replay}");
    assert_eq!(replay["disposition"], json!("existing"));
    assert_eq!(replay["lastItemSeq"], json!(2));
}

#[tokio::test]
async fn official_events_envelope_without_a_key_generates_an_input_id() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "events": [{
                "type": "agent.session.input.message",
                "input": [{
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "no key" }]
                }]
            }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    let generated = value["inputId"].as_str().expect("generated inputId");
    assert_eq!(
        uuid::Uuid::parse_str(generated)
            .expect("generated inputId is a UUID")
            .get_version_num(),
        7,
        "the compatibility carve-out generates a UUIDv7"
    );

    let (status, _, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-01/items?order=asc",
        None,
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let items = page["items"].as_array().expect("items");
    assert_eq!(items[0]["payload"]["text"], json!("no key"));
    assert_eq!(items[0]["payload"]["inputId"], json!(generated));
}

#[tokio::test]
async fn official_events_envelope_rejects_unknown_event_types() {
    let harness = harness();
    create_session(&harness, json!({ "logicalId": "agent-01" })).await;

    for kind in ["tool_result", "computer_use_approval_request_result"] {
        let (status, _, value) = send(
            &harness.router,
            Method::POST,
            "/v1/agents/sessions/agent-01/events",
            Some(json!({"events": [{"type": format!("agent.session.input.{kind}") }]})),
            Some(TOKEN),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {value}");
        assert_eq!(value["error"]["code"], "invalid_input");
        assert_eq!(value["error"]["details"]["field"], "events[0].type");
    }
}

#[tokio::test]
async fn turn_in_progress_suggests_steer() {
    let manual = Arc::new(InMemorySwarmService::in_memory(ServiceConfig {
        turn_policy: peri_swarm::service::TurnPolicy::Manual,
        ..ServiceConfig::default()
    }));
    let (router, _workspace) = harness_with_service(manual, 15_000);
    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");

    let first = uuid::Uuid::now_v7().to_string();
    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": first, "text": "long" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");

    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": "next" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], json!("turn_in_progress"));
    assert_eq!(value["error"]["details"]["suggest"], json!("steer"));

    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "mode": "steer",
            "text": "adjust"
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
}

#[tokio::test]
async fn unknown_agent_is_404_on_events_and_items() {
    let harness = harness();
    for uri in [
        "/v1/agents/sessions/missing/items",
        "/v1/agents/sessions/missing/events",
    ] {
        let method = Method::GET;
        let (status, _, value) = send(&harness.router, method, uri, None, Some(TOKEN), &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(value["error"]["code"], json!("unknown_agent"), "{uri}");
    }

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/missing/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "text": "hello"
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"]["code"], json!("unknown_agent"));
}

struct FailingStore {
    inner: MemorySwarmStore,
    fail_put_input: bool,
    fail_append_item: bool,
}

#[async_trait]
impl SwarmStore for FailingStore {
    async fn swarm_upsert_session(&self, row: SwarmSessionRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_session(row).await
    }

    async fn swarm_create_hosted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        require_existing: bool,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_create_hosted_session(row, binding, require_existing)
            .await
    }
    async fn swarm_get_session(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmSessionRow>, StoreError> {
        self.inner.swarm_get_session(logical_id).await
    }

    async fn swarm_update_session(&self, update: SwarmSessionUpdate) -> Result<(), StoreError> {
        self.inner.swarm_update_session(update).await
    }

    async fn swarm_patch_session(&self, patch: SwarmSessionPatch) -> Result<(), StoreError> {
        self.inner.swarm_patch_session(patch).await
    }

    async fn swarm_list_sessions(
        &self,
        window: &SessionsWindow,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_list_sessions(window).await
    }

    async fn swarm_unsettled_sessions(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_unsettled_sessions(after, limit).await
    }

    async fn swarm_delete_session(&self, logical_id: &str) -> Result<(), StoreError> {
        self.inner.swarm_delete_session(logical_id).await
    }

    async fn swarm_append_item(&self, row: SwarmItemRow) -> Result<(), StoreError> {
        if self.fail_append_item {
            return Err(StoreError::Unavailable("append disabled".to_owned()));
        }
        self.inner.swarm_append_item(row).await
    }

    async fn swarm_append_items(
        &self,
        rows: &[SwarmItemRow],
        progress: Option<SwarmSessionUpdate>,
    ) -> Result<(), StoreError> {
        if self.fail_append_item {
            return Err(StoreError::Unavailable("append disabled".to_owned()));
        }
        self.inner.swarm_append_items(rows, progress).await
    }

    async fn swarm_items_after(
        &self,
        logical_id: &str,
        after: u64,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner.swarm_items_after(logical_id, after, limit).await
    }

    async fn swarm_items_before(
        &self,
        logical_id: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner
            .swarm_items_before(logical_id, before, limit)
            .await
    }

    async fn swarm_item_page(
        &self,
        logical_id: &str,
        order: ItemOrder,
        after: Option<u64>,
        limit: u32,
    ) -> Result<SwarmItemPage, StoreError> {
        self.inner
            .swarm_item_page(logical_id, order, after, limit)
            .await
    }

    async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError> {
        self.inner.swarm_last_seq(logical_id).await
    }

    async fn swarm_get_item(
        &self,
        logical_id: &str,
        item_id: &str,
    ) -> Result<Option<SwarmItemRow>, StoreError> {
        self.inner.swarm_get_item(logical_id, item_id).await
    }

    async fn swarm_put_input(&self, row: SwarmInputRow) -> Result<InputPut, StoreError> {
        if self.fail_put_input {
            return Err(StoreError::Unavailable("queue disabled".to_owned()));
        }
        self.inner.swarm_put_input(row).await
    }

    async fn swarm_get_input(
        &self,
        logical_id: &str,
        input_id: &str,
    ) -> Result<Option<SwarmInputRow>, StoreError> {
        self.inner.swarm_get_input(logical_id, input_id).await
    }

    async fn swarm_set_input_state(
        &self,
        logical_id: &str,
        input_id: &str,
        state: InputState,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_set_input_state(logical_id, input_id, state)
            .await
    }

    async fn swarm_put_binding(&self, row: SwarmBindingRow) -> Result<(), StoreError> {
        self.inner.swarm_put_binding(row).await
    }

    async fn swarm_get_binding(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SwarmBindingRow>, StoreError> {
        self.inner.swarm_get_binding(logical_env_id).await
    }

    async fn swarm_environment_in_use(&self, logical_env_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_environment_in_use(logical_env_id).await
    }

    async fn swarm_delete_binding_if_unreferenced(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_delete_binding_if_unreferenced(logical_env_id)
            .await
    }

    async fn swarm_list_bindings(
        &self,
        after: Option<&str>,
        order: ItemOrder,
        limit: u32,
    ) -> Result<Vec<SwarmBindingRow>, StoreError> {
        self.inner.swarm_list_bindings(after, order, limit).await
    }

    async fn swarm_upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_turn(row).await
    }

    async fn swarm_record_turn_usage(
        &self,
        logical_id: &str,
        turn_id: &str,
        created_at: i64,
        started_at: Option<i64>,
        usage: &serde_json::Value,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_record_turn_usage(logical_id, turn_id, created_at, started_at, usage)
            .await
    }

    async fn swarm_get_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_get_turn(logical_id, turn_id).await
    }

    async fn swarm_latest_failed_turn(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_latest_failed_turn(logical_id).await
    }

    async fn swarm_turn_page(
        &self,
        logical_id: &str,
        window: &TurnsWindow,
    ) -> Result<Vec<SwarmTurnRow>, StoreError> {
        self.inner.swarm_turn_page(logical_id, window).await
    }

    async fn swarm_session_usage_turns(
        &self,
        logical_id: &str,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_session_usage_turns(logical_id, limit)
            .await
    }

    async fn swarm_turn_usage_window(
        &self,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_turn_usage_window(start_at, end_at, limit)
            .await
    }

    async fn swarm_close_open_turns(
        &self,
        logical_id: &str,
        status: peri_swarm::domain::TurnStatus,
        completed_at: i64,
        error: Option<Value>,
    ) -> Result<u64, StoreError> {
        self.inner
            .swarm_close_open_turns(logical_id, status, completed_at, error)
            .await
    }
    async fn swarm_has_open_turn(&self, logical_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_has_open_turn(logical_id).await
    }
}

async fn failing_router(fail_put_input: bool, fail_append_item: bool) -> (Router, TempDir) {
    let store = Arc::new(FailingStore {
        inner: MemorySwarmStore::new(),
        fail_put_input,
        fail_append_item,
    });
    let service = Arc::new(InMemorySwarmService::new(store, ServiceConfig::default()));
    harness_with_service(service, 15_000)
}

#[tokio::test]
async fn queue_failure_maps_to_503_and_is_not_receipted() {
    let (router, _workspace) = failing_router(true, false).await;
    let (_, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(value["created"], json!(true), "{value}");

    let input_id = uuid::Uuid::now_v7().to_string();
    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({ "inputId": input_id, "text": "hello" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(value["error"]["code"], json!("queue_unavailable"));
}

#[tokio::test]
async fn append_failure_maps_to_502_upstream_unavailable() {
    let (router, _workspace) = failing_router(false, true).await;
    send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;

    let (status, _, value) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions/agent-01/events",
        Some(json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "text": "hello"
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(value["error"]["code"], json!("upstream_unavailable"));
}

// ── caller-declared MCP tools (S8a1) ────────────────────────────────────────

struct StoreHarness {
    router: Router,
    /// Kept alive so the configured workspace root outlives the router.
    _workspace: TempDir,
    store: Arc<MemorySwarmStore>,
}

fn harness_with_store() -> StoreHarness {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = Arc::new(config_for(&workspace, 15_000));
    let store = Arc::new(MemorySwarmStore::new());
    let service = Arc::new(InMemorySwarmService::new(
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        ServiceConfig::default(),
    ));
    StoreHarness {
        router: build_router(AppState::new(service, config)),
        _workspace: workspace,
        store,
    }
}

fn deepwiki_tools() -> Value {
    json!([{
        "type": "mcp",
        "server_label": "deepwiki",
        "server_url": "https://mcp.example.test/mcp",
        "headers": { "Authorization": "Bearer caller-token" },
        "require_approval": "never",
        "allowed_tools": ["read_wiki_structure"],
        "defer_loading": true
    }])
}

/// Official `openai@7.60.0` MCP tool shape (`agents.d.ts:2919`): the URL,
/// headers and authorization live inside `transport` (`agents.d.ts:3726`).
fn official_transport_tools() -> Value {
    json!([{
        "type": "mcp",
        "server_label": "get-time",
        "transport": {
            "type": "http",
            "server_url": "https://mcp.example.test/mcp",
            "headers": { "X-Trace": "abc" },
            "authorization": "caller-token"
        },
        "allowed_tools": ["get_time"]
    }])
}

#[tokio::test]
async fn create_accepts_the_official_sdk_transport_shape() {
    let harness = harness_with_store();
    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01", "agent": { "tools": official_transport_tools() } })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");

    let row = harness
        .store
        .swarm_get_session("agent-01")
        .await
        .expect("store read")
        .expect("row");
    let expected = McpToolSpec {
        headers: vec![
            McpHeader {
                name: "Authorization".to_owned(),
                value: "Bearer caller-token".to_owned(),
            },
            McpHeader {
                name: "X-Trace".to_owned(),
                value: "abc".to_owned(),
            },
        ],
        allowed_tools: Some(json!(["get_time"])),
        ..McpToolSpec::new("get-time", "https://mcp.example.test/mcp")
    };
    assert_eq!(row.mcp_tools, vec![expected], "官方形状归一化后逐字段落库");
}

#[tokio::test]
async fn official_transport_and_flat_alias_normalize_to_one_declaration() {
    let harness = harness_with_store();
    let (status, _, created) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01", "tools": official_transport_tools() })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    // 平铺形状保留为 deprecated alias；同一声明重放仍是幂等，不是身份冲突。
    let (status, _, replayed) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({
            "logicalId": "agent-01",
            "tools": [{
                "type": "mcp",
                "server_label": "get-time",
                "server_url": "https://mcp.example.test/mcp",
                "headers": {
                    "Authorization": "Bearer caller-token",
                    "X-Trace": "abc"
                },
                "allowed_tools": ["get_time"]
            }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(replayed["created"], json!(false));
    assert_eq!(replayed["rootSessionId"], created["rootSessionId"]);
}

#[tokio::test]
async fn transport_authorization_is_idempotent_and_empty_is_rejected() {
    let harness = harness_with_store();
    for (logical_id, authorization, expected) in [
        ("agent-token", "token", "Bearer token"),
        ("agent-bearer", "Bearer token", "Bearer token"),
        ("agent-basic", "Basic abc", "Basic abc"),
    ] {
        let (status, _, value) = send(
            &harness.router,
            Method::POST,
            "/v1/agents/sessions",
            Some(json!({
                "logicalId": logical_id,
                "tools": [{
                    "type": "mcp",
                    "server_label": "get-time",
                    "transport": {
                        "type": "http",
                        "server_url": "https://mcp.example.test/mcp",
                        "authorization": authorization
                    }
                }]
            })),
            Some(TOKEN),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{value}");

        let row = harness
            .store
            .swarm_get_session(logical_id)
            .await
            .expect("store read")
            .expect("row");
        assert_eq!(
            row.mcp_tools[0].headers.len(),
            1,
            "authorization 只能产生一条头：{authorization}"
        );
        assert_eq!(row.mcp_tools[0].headers[0].name, "Authorization");
        assert_eq!(
            row.mcp_tools[0].headers[0].value, expected,
            "{authorization}"
        );
    }

    for authorization in ["", "   "] {
        let (status, _, value) = send(
            &harness.router,
            Method::POST,
            "/v1/agents/sessions",
            Some(json!({
                "logicalId": "agent-empty",
                "tools": [{
                    "type": "mcp",
                    "server_label": "get-time",
                    "transport": {
                        "type": "http",
                        "server_url": "https://mcp.example.test/mcp",
                        "authorization": authorization
                    }
                }]
            })),
            Some(TOKEN),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(value["error"]["code"], json!("invalid_input"));
        assert_eq!(
            value["error"]["details"]["field"],
            json!("tools[0].transport.authorization")
        );
    }
}

#[tokio::test]
async fn disagreeing_flat_and_transport_urls_are_rejected_at_the_transport_path() {
    let harness = harness_with_store();
    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({
            "logicalId": "agent-01",
            "tools": [{
                "type": "mcp",
                "server_label": "get-time",
                "server_url": "https://legacy.example.test/mcp",
                "transport": {
                    "type": "http",
                    "server_url": "https://mcp.example.test/mcp"
                }
            }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(value["error"]["code"], json!("invalid_input"));
    assert_eq!(
        value["error"]["details"]["field"],
        json!("tools[0].transport")
    );
}

#[tokio::test]
async fn stdio_and_unknown_transports_are_rejected_at_the_transport_type() {
    let harness = harness_with_store();
    for (transport, expected) in [
        (
            json!({ "type": "stdio", "command": "uvx", "cwd": "/tmp" }),
            "stdio",
        ),
        (
            json!({ "type": "sse", "server_url": "https://mcp.test" }),
            "sse",
        ),
    ] {
        let (status, _, value) = send(
            &harness.router,
            Method::POST,
            "/v1/agents/sessions",
            Some(json!({
                "logicalId": "agent-01",
                "tools": [{
                    "type": "mcp",
                    "server_label": "get-time",
                    "transport": transport
                }]
            })),
            Some(TOKEN),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
        assert_eq!(value["error"]["code"], json!("unsupported_tool"));
        assert_eq!(
            value["error"]["details"]["field"],
            json!("tools[0].transport.type")
        );
        assert_eq!(value["error"]["details"]["value"], json!(expected));
    }
}

#[tokio::test]
async fn create_accepts_and_persists_caller_declared_mcp_tools() {
    let harness = harness_with_store();
    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01", "agent": { "tools": deepwiki_tools() } })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");

    let row = harness
        .store
        .swarm_get_session("agent-01")
        .await
        .expect("store read")
        .expect("row");
    let expected = McpToolSpec {
        headers: vec![McpHeader {
            name: "Authorization".to_owned(),
            value: "Bearer caller-token".to_owned(),
        }],
        require_approval: Some(json!("never")),
        allowed_tools: Some(json!(["read_wiki_structure"])),
        extra: serde_json::Map::from_iter([("defer_loading".to_owned(), json!(true))]),
        ..McpToolSpec::new("deepwiki", "https://mcp.example.test/mcp")
    };
    assert_eq!(row.mcp_tools, vec![expected], "声明必须逐字段落库");
}

#[tokio::test]
async fn create_without_tools_persists_no_mcp_declaration() {
    let harness = harness_with_store();
    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01" })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");

    let row = harness
        .store
        .swarm_get_session("agent-01")
        .await
        .expect("store read")
        .expect("row");
    assert!(row.mcp_tools.is_empty());
}

#[tokio::test]
async fn repeated_create_is_idempotent_for_the_same_declaration_and_conflicts_on_another() {
    let harness = harness_with_store();
    let (status, _, first) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01", "tools": deepwiki_tools() })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");

    // 同一声明：复用同一会话。
    let (status, _, second) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-01", "tools": deepwiki_tools() })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["created"], json!(false));
    assert_eq!(second["rootSessionId"], first["rootSessionId"]);

    // 数组形式的 headers 与对象形式规范化后相同：仍然幂等。
    let (status, _, third) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({
            "logicalId": "agent-01",
            "tools": [{
                "type": "mcp",
                "server_label": "deepwiki",
                "server_url": "https://mcp.example.test/mcp",
                "headers": [{ "name": "Authorization", "value": "Bearer caller-token" }],
                "require_approval": "never",
                "allowed_tools": ["read_wiki_structure"],
                "defer_loading": true
            }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{third}");

    // 声明不同：身份冲突，字段路径指向 tools。
    let (status, _, conflict) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({
            "logicalId": "agent-01",
            "tools": [{
                "type": "mcp",
                "server_label": "other",
                "server_url": "https://mcp.example.test/mcp"
            }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"]["code"], json!("identity_conflict"));
    assert_eq!(conflict["error"]["details"]["field"], json!("tools"));
}

#[tokio::test]
async fn malformed_tools_report_field_paths_and_non_mcp_tools_are_a_stated_gap() {
    let harness = harness_with_store();

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({
            "logicalId": "agent-01",
            "tools": [{ "type": "mcp", "server_label": "x" }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(value["error"]["code"], json!("invalid_input"));
    assert_eq!(
        value["error"]["details"]["field"],
        json!("tools[0].server_url")
    );

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({
            "logicalId": "agent-01",
            "tools": [{ "type": "function", "name": "run" }]
        })),
        Some(TOKEN),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_tool"));
    assert_eq!(value["error"]["details"]["field"], json!("tools[0].type"));
    assert_eq!(value["error"]["details"]["supported"], json!(["mcp"]));
}
