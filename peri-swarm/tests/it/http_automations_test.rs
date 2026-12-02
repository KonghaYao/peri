//! HTTP contract for `/v1/agents/automations`.
//!
//! Golden shapes follow the official `Automation`/`AutomationInvocation`
//! objects. The in-memory store keeps the suite dependency-free, so the
//! assertions cover request validation, official field round-trips, schedule
//! state rules, pagination, invocation history, cascading delete and the
//! `PERI_SWARM_AUTOMATIONS_ENABLED=false` switch.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{
    AutomationCreatedBy, AutomationRow, AutomationSchedule, AutomationStatus, AutomationTarget,
};
use peri_swarm::http::{build_router, AppState, MAX_BODY_BYTES};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, SwarmService};
use peri_swarm::store::{AutomationStore, MemorySwarmStore, SwarmStore};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "test-deployment-key";
const ENABLED_ENV: &str = "PERI_SWARM_AUTOMATIONS_ENABLED";

fn config(workspace: &TempDir, enabled: Option<&str>) -> Arc<SwarmConfig> {
    let mut env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    if let Some(value) = enabled {
        env.insert(ENABLED_ENV.to_owned(), value.to_owned());
    }
    Arc::new(SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config"))
}

fn harness() -> (Router, Arc<MemorySwarmStore>) {
    harness_with(None)
}

fn harness_with(enabled: Option<&str>) -> (Router, Arc<MemorySwarmStore>) {
    let workspace = tempfile::tempdir().expect("workspace");
    let service: Arc<dyn SwarmService> =
        Arc::new(InMemorySwarmService::in_memory(ServiceConfig::default()));
    let store = Arc::new(MemorySwarmStore::new());
    let registry: Arc<dyn SwarmStore> = store.clone();
    let router = build_router(
        AppState::new(service, config(&workspace, enabled)).with_registry(Arc::clone(&registry)),
    );
    (router, store)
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

fn error_code(value: &Value) -> &str {
    value["error"]["code"].as_str().unwrap_or_default()
}

fn unix_now() -> i64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    i64::try_from(seconds).expect("unix seconds")
}

fn user_input(text: &str) -> Value {
    json!({
        "type": "message",
        "role": "user",
        "content": [{"type": "input_text", "text": text}],
    })
}

fn new_session_target() -> Value {
    json!({
        "type": "new_session",
        "agent": {"model": "gpt-5.1"},
        "environment": {"type": "none"},
        "input": [user_input("run the nightly job")],
    })
}

fn existing_session_target(session_id: &str) -> Value {
    json!({
        "type": "existing_session",
        "session_id": session_id,
        "instructions": "check the failing build",
    })
}

fn periodic_body(name: &str, target: Value) -> Value {
    json!({
        "type": "periodic",
        "name": name,
        "expression": "0 9 * * *",
        "timezone": "UTC",
        "target": target,
    })
}

fn once_body(name: &str, run_at: i64, target: Value) -> Value {
    json!({
        "type": "once",
        "name": name,
        "run_at": run_at,
        "target": target,
    })
}

/// A valid periodic body with one deliberate mutation.
fn periodic_with(mutate: impl FnOnce(&mut Value)) -> Value {
    let mut body = periodic_body("Mutable", new_session_target());
    mutate(&mut body);
    body
}

async fn create_automation(router: &Router, body: Value) -> Value {
    let (status, value) = send(
        router,
        Method::POST,
        "/v1/agents/automations",
        Some(&body),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    value
}

async fn create_id(router: &Router, body: Value) -> String {
    let automation = create_automation(router, body).await;
    automation["id"].as_str().expect("automation id").to_owned()
}

async fn trigger(router: &Router, automation_id: &str) -> Value {
    let uri = format!("/v1/agents/automations/{automation_id}/invocations");
    let (status, value) = send(router, Method::POST, &uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value
}

fn stored_once(id: &str, status: AutomationStatus, next_run_at: Option<i64>) -> AutomationRow {
    AutomationRow {
        id: id.to_owned(),
        created_at: 1_700_000_000,
        name: "Stored once".to_owned(),
        status,
        pause_reason: None,
        created_by: AutomationCreatedBy::Developer,
        metadata: BTreeMap::from([("origin".to_owned(), "seed".to_owned())]),
        schedule: AutomationSchedule::Once {
            run_at: 1_800_000_000,
        },
        next_run_at,
        target: AutomationTarget::ExistingSession {
            instructions: "check the seed".to_owned(),
            session_id: "session-seed".to_owned(),
            agent_id: None,
        },
    }
}

#[tokio::test]
async fn create_periodic_resolves_the_official_shape() {
    let (router, _store) = harness();
    let automation = create_automation(
        &router,
        periodic_body("Nightly digest", new_session_target()),
    )
    .await;

    let id = automation["id"].as_str().expect("id");
    assert!(id.starts_with("auto_"), "{id}");
    assert_eq!(automation["object"], "agent.automation");
    assert_eq!(automation["type"], "periodic");
    assert_eq!(automation["name"], "Nightly digest");
    assert_eq!(automation["status"], "active");
    assert!(automation["created_at"].as_i64().expect("created_at") > 0);
    assert_eq!(automation["created_by"], json!({"type": "developer"}));
    assert_eq!(automation["expression"], "0 9 * * *");
    assert_eq!(automation["timezone"], "UTC");
    assert_eq!(automation["pause_reason"], Value::Null);
    assert!(
        automation.get("next_run_at").is_none(),
        "the internal schedule is never projected: {automation}"
    );

    let target = &automation["target"];
    assert_eq!(target["type"], "new_session");
    assert_eq!(target["agent"]["model"], "gpt-5.1");
    assert_eq!(target["agent_id"], Value::Null);
    assert_eq!(target["environment"], json!({"type": "none"}));
    assert_eq!(target["input"][0]["role"], "user");
    assert_eq!(
        target["input"][0]["content"][0],
        json!({"type": "input_text", "text": "run the nightly job"})
    );
    assert_eq!(target["metadata"], json!({}));
    assert_eq!(target["vault_ids"], json!([]));
    assert!(
        target.get("session_id").is_none(),
        "the new_session projection carries no session id: {target}"
    );
}

#[tokio::test]
async fn create_once_accepts_a_future_run_at_and_rejects_a_past_one() {
    let (router, _store) = harness();
    let run_at = unix_now() + 3_600;
    let automation =
        create_automation(&router, once_body("One-off", run_at, new_session_target())).await;

    assert_eq!(automation["type"], "once");
    assert_eq!(automation["run_at"].as_i64(), Some(run_at));
    assert_eq!(automation["status"], "active");
    assert!(automation.get("expression").is_none());

    let past = once_body("One-off", unix_now() - 3_600, new_session_target());
    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/automations",
        Some(&past),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "invalid_input");
    assert_eq!(value["error"]["details"]["field"], "run_at");
}

#[tokio::test]
async fn create_rejects_invalid_bodies() {
    let (router, _store) = harness();
    let cases = [
        (
            "unknown top-level field",
            periodic_with(|body| body["status"] = json!("paused")),
            "unknown_field",
        ),
        (
            "unknown type",
            periodic_with(|body| body["type"] = json!("hourly")),
            "invalid_input",
        ),
        (
            "missing target",
            periodic_with(|body| {
                body.as_object_mut().expect("body").remove("target");
            }),
            "invalid_input",
        ),
        (
            "six-field cron",
            periodic_with(|body| body["expression"] = json!("0 0 9 * * *")),
            "invalid_cron_expression",
        ),
        (
            "never-matching cron",
            periodic_with(|body| body["expression"] = json!("0 0 30 2 *")),
            "invalid_cron_expression",
        ),
        (
            "unknown timezone",
            periodic_with(|body| body["timezone"] = json!("Mars/Base")),
            "invalid_timezone",
        ),
        (
            "agent and agent_id together",
            periodic_with(|body| body["target"]["agent_id"] = json!("agent_saved")),
            "invalid_input",
        ),
        (
            "neither agent nor agent_id",
            periodic_with(|body| {
                body["target"]
                    .as_object_mut()
                    .expect("target")
                    .remove("agent");
            }),
            "invalid_input",
        ),
        (
            "missing input",
            periodic_with(|body| {
                body["target"]
                    .as_object_mut()
                    .expect("target")
                    .remove("input");
            }),
            "invalid_input",
        ),
        (
            "invalid existing session id",
            periodic_with(|body| {
                body["target"] = json!({
                    "type": "existing_session",
                    "session_id": "bad id!",
                    "instructions": "hi",
                });
            }),
            "invalid_input",
        ),
    ];
    for (label, body, expected) in cases {
        let (status, value) = send(
            &router,
            Method::POST,
            "/v1/agents/automations",
            Some(&body),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {value}");
        assert_eq!(error_code(&value), expected, "{label}: {value}");
    }

    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/automations",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "invalid_input");

    let mut request = request(Method::POST, "/v1/agents/automations", None, Some(TOKEN));
    request
        .headers_mut()
        .insert("content-type", "text/plain".parse().unwrap());
    *request.body_mut() = Body::from("{\"type\":\"once\"}");
    let (status, _, value) = send_raw(&router, request).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(error_code(&value), "invalid_content_type");

    let oversized = Request::builder()
        .method(Method::POST)
        .uri("/v1/agents/automations")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(Body::from(vec![b'x'; MAX_BODY_BYTES + 1]))
        .expect("oversized request");
    let (status, _, value) = send_raw(&router, oversized).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error_code(&value), "request_too_large");
}

#[tokio::test]
async fn create_rejects_features_the_deployment_cannot_honour() {
    let (router, _store) = harness();
    let cases = [
        (
            "subagents",
            periodic_body(
                "Subagents",
                json!({
                    "type": "new_session",
                    "agent": {"model": "gpt-5.1", "multi_agent": {"enabled": true}},
                    "environment": {"type": "none"},
                    "input": [user_input("hi")],
                }),
            ),
            "unsupported_contract",
            422,
        ),
        (
            "non-mcp tool",
            periodic_body(
                "Function tool",
                json!({
                    "type": "new_session",
                    "agent": {
                        "model": "gpt-5.1",
                        "tools": [{
                            "type": "function",
                            "name": "lookup",
                            "description": "lookup",
                            "parameters": {},
                        }],
                    },
                    "environment": {"type": "none"},
                    "input": [user_input("hi")],
                }),
            ),
            "unsupported_tool",
            422,
        ),
        (
            "self-hosted environment",
            periodic_body(
                "Self hosted",
                json!({
                    "type": "new_session",
                    "agent": {"model": "gpt-5.1"},
                    "environment": {"type": "self_hosted"},
                    "input": [user_input("hi")],
                }),
            ),
            "unsupported_environment",
            422,
        ),
        (
            "hosted override",
            periodic_body(
                "Hosted override",
                json!({
                    "type": "new_session",
                    "agent": {"model": "gpt-5.1"},
                    "environment": {
                        "type": "openai_hosted",
                        "network": {"allow": ["example.com"]},
                    },
                    "input": [user_input("hi")],
                }),
            ),
            "unsupported_environment_field",
            422,
        ),
        (
            "vault ids without a hosted environment",
            periodic_body(
                "Vault ids",
                json!({
                    "type": "new_session",
                    "agent": {"model": "gpt-5.1"},
                    "environment": {"type": "none"},
                    "input": [user_input("hi")],
                    "vault_ids": ["vault_0190a5c4-6f2b-7d3e-8a1b-2c3d4e5f6a7b"],
                }),
            ),
            "vault_requires_hosted_environment",
            422,
        ),
    ];
    for (label, body, expected, expected_status) in cases {
        let (status, value) = send(
            &router,
            Method::POST,
            "/v1/agents/automations",
            Some(&body),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status.as_u16(), expected_status, "{label}: {value}");
        assert_eq!(error_code(&value), expected, "{label}: {value}");
    }
}

#[tokio::test]
async fn create_rejects_an_unknown_saved_agent() {
    let (router, _store) = harness();
    let body = periodic_body(
        "Saved agent",
        json!({
            "type": "new_session",
            "agent_id": "agent_missing",
            "environment": {"type": "none"},
            "input": [user_input("hi")],
        }),
    );
    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/automations",
        Some(&body),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_agent");
}

#[tokio::test]
async fn pause_and_resume_are_idempotent() {
    let (router, _store) = harness();
    let id = create_id(&router, periodic_body("Pausable", new_session_target())).await;
    let pause = format!("/v1/agents/automations/{id}/pause");
    let resume = format!("/v1/agents/automations/{id}/resume");

    let (status, paused) = send(&router, Method::POST, &pause, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["status"], "paused");
    assert_eq!(paused["pause_reason"], Value::Null);

    let (status, paused_again) = send(&router, Method::POST, &pause, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{paused_again}");
    assert_eq!(paused_again["status"], "paused");

    let (status, resumed) = send(&router, Method::POST, &resume, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["status"], "active");

    let (status, resumed_again) = send(&router, Method::POST, &resume, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{resumed_again}");
    assert_eq!(resumed_again["status"], "active");

    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/automations/auto_missing/pause",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation");
}

#[tokio::test]
async fn update_replaces_editable_fields_and_guards_the_schedule() {
    let (router, _store) = harness();
    let run_at = unix_now() + 3_600;
    let id = create_id(
        &router,
        once_body("One-off", run_at, existing_session_target("session-update")),
    )
    .await;
    let uri = format!("/v1/agents/automations/{id}");

    let (status, updated) = send(
        &router,
        Method::POST,
        &uri,
        Some(&json!({"name": "Renamed", "metadata": {"team": "nightly"}})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "Renamed");
    assert_eq!(updated["metadata"], json!({"team": "nightly"}));
    assert_eq!(updated["target"]["type"], "existing_session");

    let later = run_at + 600;
    let (status, updated) = send(
        &router,
        Method::POST,
        &uri,
        Some(&json!({"run_at": later})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["run_at"].as_i64(), Some(later));

    let (status, value) = send(
        &router,
        Method::POST,
        &uri,
        Some(&json!({"expression": "0 9 * * *"})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "invalid_input");
    assert_eq!(value["error"]["details"]["field"], "expression");

    let (status, value) = send(
        &router,
        Method::POST,
        &uri,
        Some(&json!({"target": new_session_target()})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "invalid_input");
    assert_eq!(value["error"]["details"]["field"], "target.type");

    let (status, value) = send(
        &router,
        Method::POST,
        &uri,
        Some(&json!({"status": "paused"})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(error_code(&value), "unknown_field");

    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/automations/auto_missing",
        Some(&json!({"name": "None"})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation");
}

#[tokio::test]
async fn completed_automations_reject_state_changes_but_accept_metadata() {
    let (router, store) = harness();
    let id = "auto_stored_completed";
    store
        .create_automation(stored_once(id, AutomationStatus::Completed, None))
        .await
        .expect("seed completed automation");
    let uri = format!("/v1/agents/automations/{id}");

    let (status, updated) = send(
        &router,
        Method::POST,
        &uri,
        Some(&json!({"name": "Still editable"})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["name"], "Still editable");
    assert_eq!(updated["status"], "completed");

    let (status, value) = send(
        &router,
        Method::POST,
        &uri,
        Some(&json!({"target": existing_session_target("session-other")})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "automation_state_conflict");
    assert_eq!(value["error"]["details"]["operation"], "update");

    let (status, value) = send(
        &router,
        Method::POST,
        &format!("{uri}/pause"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "automation_state_conflict");

    let (status, value) = send(
        &router,
        Method::POST,
        &format!("{uri}/resume"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(error_code(&value), "automation_state_conflict");
}

#[tokio::test]
async fn manual_invocation_is_queued_without_touching_the_schedule() {
    let (router, _store) = harness();
    let id = create_id(&router, periodic_body("Manual", new_session_target())).await;

    let invocation = trigger(&router, &id).await;
    let invocation_id = invocation["id"].as_str().expect("invocation id").to_owned();
    assert!(invocation_id.starts_with("inv_"), "{invocation_id}");
    assert_eq!(invocation["object"], "agent.automation.invocation");
    assert_eq!(invocation["automation_id"], id);
    assert_eq!(invocation["status"], "queued");
    assert_eq!(invocation["source"], json!({"type": "manual"}));
    assert_eq!(invocation["scheduled_at"], Value::Null);
    assert_eq!(invocation["session_id"], Value::Null);
    assert_eq!(invocation["error"], Value::Null);
    assert_eq!(invocation["skip_reason"], Value::Null);

    let uri = format!("/v1/agents/automations/{id}/invocations/{invocation_id}");
    let (status, fetched) = send(&router, Method::GET, &uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["id"], invocation_id);

    let list_uri = format!("/v1/agents/automations/{id}/invocations");
    let (status, page) = send(&router, Method::GET, &list_uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["object"], "list");
    assert_eq!(page["data"].as_array().expect("data").len(), 1);
    assert_eq!(page["has_more"], false);
    assert_eq!(page["data"][0]["id"], invocation_id);

    // The manual invocation never moved the schedule: the automation is active
    // and no due occurrence was enqueued by this route.
    let (status, automation) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/automations/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{automation}");
    assert_eq!(automation["status"], "active");

    let other = create_id(&router, periodic_body("Other", new_session_target())).await;
    let (status, value) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/automations/{other}/invocations/{invocation_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation_invocation");

    let (status, value) = send(
        &router,
        Method::GET,
        "/v1/agents/automations/auto_missing/invocations",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation");
}

#[tokio::test]
async fn automations_page_paginates_and_filters_by_session() {
    let (router, _store) = harness();
    let first = create_id(&router, periodic_body("First", new_session_target())).await;
    let second = create_id(&router, periodic_body("Second", new_session_target())).await;
    let filtered = create_id(
        &router,
        periodic_body("Session target", existing_session_target("session-filter")),
    )
    .await;

    let (status, page) = send(
        &router,
        Method::GET,
        "/v1/agents/automations?limit=2&order=desc",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["object"], "list");
    let first_page = page["data"].as_array().expect("data").clone();
    assert_eq!(first_page.len(), 2);
    assert_eq!(page["has_more"], true);
    assert_eq!(page["hasMore"], true);
    let cursor = page["nextCursor"].as_str().expect("cursor").to_owned();
    assert_eq!(first_page[1]["id"], cursor);

    let uri = format!("/v1/agents/automations?limit=2&order=desc&after={cursor}");
    let (status, rest) = send(&router, Method::GET, &uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{rest}");
    let rest_page = rest["data"].as_array().expect("data").clone();
    assert_eq!(rest_page.len(), 1);
    assert_eq!(rest["has_more"], false);

    let mut seen: Vec<String> = first_page
        .iter()
        .chain(rest_page.iter())
        .map(|row| row["id"].as_str().expect("id").to_owned())
        .collect();
    let mut expected = vec![first, second, filtered.clone()];
    seen.sort();
    expected.sort();
    assert_eq!(seen, expected);

    let (status, page) = send(
        &router,
        Method::GET,
        "/v1/agents/automations?session_id=session-filter",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let filtered_rows = page["data"].as_array().expect("data");
    assert_eq!(filtered_rows.len(), 1);
    assert_eq!(filtered_rows[0]["id"], filtered);

    for query in ["session_id=bad%20id", "limit=101", "unknown=1"] {
        let uri = format!("/v1/agents/automations?{query}");
        let (status, value) = send(&router, Method::GET, &uri, None, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {value}");
        assert_eq!(error_code(&value), "invalid_query", "{query}: {value}");
    }
}

#[tokio::test]
async fn delete_returns_the_official_envelope_and_cascades_invocations() {
    let (router, _store) = harness();
    let id = create_id(&router, periodic_body("Deletable", new_session_target())).await;
    let invocation = trigger(&router, &id).await;
    let invocation_id = invocation["id"].as_str().expect("invocation id").to_owned();
    let uri = format!("/v1/agents/automations/{id}");

    let (status, deleted) = send(&router, Method::DELETE, &uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(
        deleted,
        json!({"id": id, "deleted": true, "object": "agent.automation.deleted"})
    );

    let (status, value) = send(&router, Method::GET, &uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation");

    let (status, value) = send(
        &router,
        Method::GET,
        &format!("{uri}/invocations"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation");

    let (status, value) = send(
        &router,
        Method::GET,
        &format!("{uri}/invocations/{invocation_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation_invocation");

    let (status, value) = send(&router, Method::DELETE, &uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation");
}

#[tokio::test]
async fn unknown_automation_is_scoped_to_its_own_routes() {
    let (router, _store) = harness();
    let (status, value) = send(
        &router,
        Method::GET,
        "/v1/agents/automations/auto_missing",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation");

    let (status, value) = send(
        &router,
        Method::GET,
        "/v1/agents/automations/auto_missing/invocations/inv_missing",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "unknown_automation_invocation");
}

#[tokio::test]
async fn the_disabled_switch_answers_503_and_keeps_agents_reachable() {
    let (router, _store) = harness_with(Some("false"));
    let create_body = periodic_body("Disabled", new_session_target());

    let cases: [(Method, &str, Option<&Value>); 9] = [
        (Method::GET, "/v1/agents/automations", None),
        (Method::POST, "/v1/agents/automations", Some(&create_body)),
        (Method::GET, "/v1/agents/automations/auto_x", None),
        (Method::POST, "/v1/agents/automations/auto_x", None),
        (Method::POST, "/v1/agents/automations/auto_x/pause", None),
        (Method::POST, "/v1/agents/automations/auto_x/resume", None),
        (
            Method::POST,
            "/v1/agents/automations/auto_x/invocations",
            None,
        ),
        (
            Method::GET,
            "/v1/agents/automations/auto_x/invocations",
            None,
        ),
        (Method::DELETE, "/v1/agents/automations/auto_x", None),
    ];
    for (method, uri, body) in cases {
        let (status, value) = send(&router, method.clone(), uri, body, Some(TOKEN)).await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{method} {uri}: {value}"
        );
        assert_eq!(error_code(&value), "automations_disabled", "{uri}: {value}");
    }

    // The switch precedes request parsing: a disabled deployment never reports
    // a request-shape error for the automation surface.
    let malformed = json!({"type": "periodic"});
    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/automations",
        Some(&malformed),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(error_code(&value), "automations_disabled", "{value}");

    for uri in [
        "/v1/agents/automations?limit=101",
        "/v1/agents/automations?session_id=bad%20id",
        "/v1/agents/automations/auto_x/invocations?limit=101",
    ] {
        let (status, value) = send(&router, Method::GET, uri, None, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {value}");
        assert_eq!(error_code(&value), "automations_disabled", "{uri}: {value}");
    }

    let (status, agents) = send(&router, Method::GET, "/v1/agents", None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{agents}");
    assert_eq!(agents["object"], "list");
}

#[tokio::test]
async fn action_routes_reject_other_verbs_and_require_auth() {
    let (router, _store) = harness();
    let (status, value) = send(
        &router,
        Method::PUT,
        "/v1/agents/automations/auto_x/pause",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{value}");
    assert_eq!(error_code(&value), "method_not_allowed");

    let (status, value) = send(&router, Method::GET, "/v1/agents/automations", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{value}");
    assert_eq!(error_code(&value), "unauthorized");
}

#[path = "http_automations_test/saved_agent.rs"]
mod saved_agent;
