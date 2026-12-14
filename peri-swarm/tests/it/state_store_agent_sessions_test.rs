//! Two-database deployment: a saved-Agent session created over HTTP keeps its
//! frozen snapshot across a state-store reopen and a registry edit/delete.
//!
//! `PERI_SWARM_SESSION_STORE` and `PERI_SWARM_STATE_STORE` must name two
//! different PostgreSQL databases (the same instance is fine). The model is a
//! deterministic local stub. An explicit `--ignored` run without both variables
//! fails with a fixed message; it never reads `deploy/.env` and never prints a
//! DSN.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{ProductionSwarmService, SwarmService};
use peri_swarm::store::{SwarmStateStore, SwarmStore};

use crate::state_store_support::{
    assert_distinct_locators, assert_swarm_schema, clear_telemetry_env, close, connect, deployment,
    environment, machine_id, open, peri_schema, required_env_strict, settings_json, start_stub,
    state_store_config, wait_until, workspace, PERI_SCHEMA_VERSION,
};

const TOKEN: &str = "test-deployment-key";
const MODEL: &str = "stub-model";
const FROZEN_INSTRUCTIONS: &str = "frozen saved instructions";
const EDITED_INSTRUCTIONS: &str = "edited registry instructions";

fn config(workspace_root: &Path) -> Arc<SwarmConfig> {
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace_root.to_string_lossy().into_owned(),
        ),
    ]);
    Arc::new(SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config"))
}

/// A router backed by the state store (registry + session rows) and the Peri
/// session database (host history), exactly like the production bootstrap.
fn service_router(
    store: Arc<SwarmStateStore>,
    session_dsn: &str,
    base_url: &str,
    root: &Path,
    machine: &uuid::Uuid,
) -> (Router, Arc<AcpSwarmService>) {
    let store: Arc<dyn SwarmStore> = store;
    let service = Arc::new(AcpSwarmService::new(
        Arc::clone(&store),
        ActorServiceConfig {
            settings_json: Some(settings_json(base_url)),
            session_store: Some(deployment(session_dsn)),
            machine_id: Some(*machine),
            workspace_root: Some(root.to_path_buf()),
            model: Some(MODEL.to_owned()),
            ..ActorServiceConfig::cluster_closed()
        },
    ));
    let served: Arc<dyn SwarmService> = Arc::new(ProductionSwarmService::with_commands(
        Arc::clone(&store),
        None,
        Arc::clone(&service),
    ));
    let registry: Arc<dyn SwarmStore> = store;
    let router = build_router(AppState::new(served, config(root)).with_registry(registry));
    (router, service)
}

fn request(method: Method, uri: &str, body: Option<&Value>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"));
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    builder.body(body).expect("request")
}

async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(request(method, uri, body))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

fn assert_frozen(agent: &Value, agent_id: &str) {
    assert_eq!(agent["id"], json!(agent_id));
    assert_eq!(agent["name"], json!("saved dual name"));
    assert_eq!(agent["model"], json!(MODEL));
    assert_eq!(agent["instructions"], json!(FROZEN_INSTRUCTIONS));
    assert_eq!(agent["tools"], json!([]));
}

fn recorded_request_texts(stub: &crate::state_store_support::StubModel) -> Vec<String> {
    stub.requests()
        .iter()
        .map(|body| body.to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires two PostgreSQL databases"]
async fn saved_agent_session_survives_postgres_reopen_and_uses_snapshotted_acp_config() {
    if std::env::var_os("SWARM_TRACE_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .try_init();
    }
    clear_telemetry_env();
    let (session_dsn, state_dsn) = required_env_strict();
    assert_distinct_locators(&session_dsn, &state_dsn);

    let (base_url, stub) = start_stub().await;
    let (_workspace_temp, root, _cwd) = workspace();
    let machine = machine_id();

    // The Peri session database is initialised and probed once; it must never
    // adopt a Swarm object.
    let probe_env = environment(&machine, &root);
    let resources = open(&deployment(&session_dsn), &probe_env).await;
    let peri_probe = connect(&session_dsn).await;
    let peri_before = peri_schema(&peri_probe).await;
    assert_eq!(
        peri_before.meta.len(),
        1,
        "peri_store_meta holds exactly one row: {:?}",
        peri_before.meta
    );
    assert_eq!(peri_before.meta[0].0, PERI_SCHEMA_VERSION);
    assert!(
        peri_before
            .objects
            .iter()
            .all(|(_, name)| !name.starts_with("swarm_")),
        "the session database must carry no swarm table or index: {:?}",
        peri_before.objects
    );
    close(resources).await;

    let state_store = Arc::new(
        SwarmStateStore::open(&state_store_config(&state_dsn))
            .await
            .expect("open the independent swarm state store"),
    );
    let state_probe = connect(&state_dsn).await;
    assert_swarm_schema(&state_probe).await;

    let run = uuid::Uuid::now_v7().to_string();
    let logical_id = format!("agent-dual-{run}");
    let (router, service) = service_router(
        Arc::clone(&state_store),
        &session_dsn,
        &base_url,
        &root,
        &machine,
    );

    let (status, agent) = send(
        &router,
        Method::POST,
        "/v1/agents",
        Some(&json!({
            "model": MODEL,
            "name": "saved dual name",
            "instructions": FROZEN_INSTRUCTIONS,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{agent}");
    let agent_id = agent["id"].as_str().expect("agent id").to_owned();

    // ── first process: create the saved session and run one real turn ───────
    let (status, created) = send(
        &router,
        Method::POST,
        "/v1/agents/sessions",
        Some(&json!({
            "logicalId": logical_id,
            "agent_id": agent_id,
            "input": "first turn from the saved agent",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_frozen(&created["agent"], &agent_id);
    assert!(
        stub.main_calls() >= 1,
        "the first turn reached the stub model"
    );
    let first_turn_calls = stub.main_calls();
    assert!(
        recorded_request_texts(&stub)
            .iter()
            .any(|body| body.contains(FROZEN_INSTRUCTIONS)),
        "the first turn carried the saved instructions"
    );
    service.shutdown_all().await;
    drop(router);
    drop(service);
    drop(state_store);

    // ── second process: reopen the state store, edit and delete the registry ─
    let state_store = Arc::new(
        SwarmStateStore::open(&state_store_config(&state_dsn))
            .await
            .expect("reopen the independent swarm state store"),
    );
    let (router, service) = service_router(
        Arc::clone(&state_store),
        &session_dsn,
        &base_url,
        &root,
        &machine,
    );

    let (status, edited) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/{agent_id}"),
        Some(&json!({
            "model": MODEL,
            "name": "edited registry name",
            "instructions": EDITED_INSTRUCTIONS,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{edited}");

    let (status, fetched) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/sessions/{logical_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_frozen(&fetched["agent"], &agent_id);

    let (status, page) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/sessions?agent_id={agent_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["data"].as_array().expect("page").len(),
        1,
        "the frozen identity still filters the session: {page}"
    );

    let (status, deleted) = send(
        &router,
        Method::DELETE,
        &format!("/v1/agents/{agent_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let (status, fetched) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/sessions/{logical_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_frozen(&fetched["agent"], &agent_id);
    let (status, page) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/sessions?agent_id={agent_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["data"].as_array().expect("page").len(),
        1,
        "a deleted registry entry still matches its frozen sessions: {page}"
    );

    // ── recovery turn: the cold host still uses the snapshotted config ──────
    let (status, accepted) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/sessions/{logical_id}/events"),
        Some(&json!({
            "inputId": uuid::Uuid::now_v7().to_string(),
            "text": "second turn after the registry is gone",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{accepted}");
    wait_until(
        "the recovery turn reaches the stub",
        Duration::from_secs(30),
        || {
            let stub = Arc::clone(&stub);
            async move { stub.main_calls() > first_turn_calls }
        },
    )
    .await;
    let bodies = recorded_request_texts(&stub);
    assert!(
        bodies.iter().any(|body| body.contains(FROZEN_INSTRUCTIONS)),
        "the recovery turn carried the frozen instructions"
    );
    assert!(
        bodies
            .iter()
            .all(|body| !body.contains(EDITED_INSTRUCTIONS)),
        "the registry edit never reached a frozen session"
    );

    // The persisted identity is the saved agent, not `root`, and the snapshot
    // holds the values the session was created with.
    let row = state_store
        .swarm_get_session(&logical_id)
        .await
        .expect("session read")
        .expect("the session row survives the reopen");
    assert_eq!(row.agent_id, agent_id);
    assert_eq!(row.model.as_deref(), Some(MODEL));
    assert_eq!(row.instructions.as_deref(), Some(FROZEN_INSTRUCTIONS));
    assert_eq!(row.agent.name.as_deref(), Some("saved dual name"));
    assert_ne!(row.agent_id, peri_swarm::domain::SESSION_AGENT_ROOT_ID);

    // Both databases still own exactly their schema.
    assert_swarm_schema(&state_probe).await;
    let peri_after = peri_schema(&peri_probe).await;
    assert!(
        peri_after
            .objects
            .iter()
            .all(|(_, name)| !name.starts_with("swarm_")),
        "the session database must not adopt a Swarm object: {:?}",
        peri_after.objects
    );

    service.shutdown_all().await;
}
