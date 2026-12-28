use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, SSE_HEARTBEAT_MS_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{
    InputState, ItemOrder, McpHeader, McpToolSpec, SessionState, SessionsWindow, TurnStatus,
    TurnsWindow,
};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{
    InMemorySwarmService, ProductionSwarmService, ServiceConfig, SwarmService, TurnPolicy,
};
use peri_swarm::store::{
    InputPut, MemorySwarmStore, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
    SwarmTurnUsageRow,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "test-deployment-key";

#[path = "http_contract/events.rs"]
mod events;
#[path = "http_contract/failure.rs"]
mod failure;
#[path = "http_contract/idempotency_keys.rs"]
mod idempotency_keys;
#[path = "http_contract/mcp.rs"]
mod mcp;
#[path = "http_contract/official_cancel.rs"]
mod official_cancel;
#[path = "http_contract/sdk_boundary.rs"]
mod sdk_boundary;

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
        "2"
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
        &[("x-peri-swarm-expect", "1")],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"]["code"], json!("unsupported_contract"));
    assert_eq!(
        value["error"]["details"],
        json!({ "received": "1", "supported": "2" })
    );
    assert_eq!(
        value["error"]["message"],
        json!("x-peri-swarm-expect must be `2`")
    );

    let (status, _, value) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body),
        Some(TOKEN),
        &[("openai-beta", "agents=v1"), ("x-peri-swarm-expect", "2")],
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
async fn contract_two_serves_waiting_turn_semantics_without_expect_header() {
    let store = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(SwarmSessionRow {
            logical_id: "agent-waiting".to_owned(),
            root_session_id: "0192f0c5-0000-7000-8000-0000000000b1".to_owned(),
            actor_key: "agent/agent-waiting".to_owned(),
            cwd: "/tmp".to_owned(),
            state: SessionState::Idle,
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            agent_id: "root".to_owned(),
            agent: peri_swarm::domain::SessionAgentAttributes::default(),
            environment: peri_swarm::domain::EnvironmentRef::none(),
            metadata: Default::default(),
            prompt_cache_options: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
            last_item_seq: 0,
        })
        .await
        .expect("session row");
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: "agent-waiting".to_owned(),
            turn_id: "turn_waiting".to_owned(),
            status: TurnStatus::Waiting,
            created_at: 100,
            started_at: Some(100),
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await
        .expect("waiting turn");
    let commands = peri_swarm::actor::service::AcpSwarmService::new(
        store.clone(),
        peri_swarm::actor::service::ActorServiceConfig::cluster_closed(),
    );
    let service = ProductionSwarmService::with_commands(store.clone(), None, commands);
    let (router, _workspace) = harness_with_service(Arc::new(service), 15_000);

    // 不发 x-peri-swarm-expect 仍可调用，并观察到等待中的 Turn 语义。
    let (status, headers, view) = send(
        &router,
        Method::GET,
        "/v1/agents/sessions/agent-waiting",
        None,
        Some(TOKEN),
        &[("openai-beta", "agents=v1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(headers["x-peri-swarm-contract"], "2");
    assert_eq!(view["status"], json!("in_progress"));
    assert_eq!(view["state"], json!("idle"));
    assert_eq!(
        view["turn"],
        json!({ "requestId": Value::Null, "startedAt": Value::Null }),
        "waiting has no live Attempt slot"
    );

    let (status, _, page) = send(
        &router,
        Method::GET,
        "/v1/agents/sessions?limit=10",
        None,
        Some(TOKEN),
        &[("openai-beta", "agents=v1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["data"][0]["status"], json!("in_progress"));

    let (status, _, turn) = send(
        &router,
        Method::GET,
        "/v1/agents/sessions/agent-waiting/turns/turn_waiting",
        None,
        Some(TOKEN),
        &[("openai-beta", "agents=v1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{turn}");
    assert_eq!(turn["status"], json!("waiting"));
    assert_eq!(turn["started_at"], json!(100));
    assert_eq!(turn["completed_at"], Value::Null);
    let mut keys: Vec<_> = turn
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "agent_id",
            "completed_at",
            "created_at",
            "error",
            "id",
            "object",
            "session_id",
            "started_at",
            "status",
            "subagent_id",
            "usage",
        ],
        "turns.retrieve does not expose Attempt or waiting metadata"
    );

    let (status, _, page) = send(
        &router,
        Method::GET,
        "/v1/agents/sessions/agent-waiting/turns?limit=10",
        None,
        Some(TOKEN),
        &[("openai-beta", "agents=v1")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["data"], json!([turn]));
}
