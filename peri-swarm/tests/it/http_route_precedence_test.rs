//! Router precedence smoke test for the Agents registry.
//!
//! `matchit` prefers a static segment over `{agent_id}`, but the ordering is a
//! routing fact worth pinning: `/v1/agents/metrics`, `/v1/agents/sessions` and
//! `/v1/agents/environments...` must never be read as saved-agent ids. The
//! unsupported-method fallback must also keep the JSON error envelope.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, SwarmService};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "test-deployment-key";

fn harness() -> Router {
    let workspace = tempfile::tempdir().expect("workspace");
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config =
        Arc::new(SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config"));
    let service: Arc<dyn SwarmService> =
        Arc::new(InMemorySwarmService::in_memory(ServiceConfig::default()));
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    build_router(AppState::new(service, config).with_registry(store))
}

async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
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
    let request = builder.body(body).expect("request");
    let response = router.clone().oneshot(request).await.expect("response");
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

#[tokio::test]
async fn static_agents_paths_win_over_the_agent_id_segment() {
    let router = harness();

    let (status, metrics) = send(&router, Method::GET, "/v1/agents/metrics", None).await;
    assert_eq!(status, StatusCode::OK, "{metrics}");
    assert!(metrics.get("sessions").is_some(), "{metrics}");
    assert!(metrics.get("totals").is_some(), "{metrics}");
    assert!(metrics.get("object").is_none(), "{metrics}");

    let (status, sessions) = send(&router, Method::GET, "/v1/agents/sessions?limit=1", None).await;
    assert_eq!(status, StatusCode::OK, "{sessions}");
    assert_eq!(sessions["object"], "list");

    // The in-memory service has no sandbox bridge, so the environments surface
    // fails with its stated 503 rather than `404 unknown_agent`.
    let (status, environments) = send(&router, Method::GET, "/v1/agents/environments", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{environments}");
    assert_eq!(
        environments["error"]["code"], "sandbox_bridge_unavailable",
        "{environments}"
    );
}

#[tokio::test]
async fn the_template_prefix_is_not_an_environment_id() {
    let router = harness();

    let (status, page) = send(
        &router,
        Method::GET,
        "/v1/agents/environments/templates",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["object"], "list");
    assert_eq!(page["data"], json!([]));

    let (status, template) = send(
        &router,
        Method::POST,
        "/v1/agents/environments/templates",
        Some(&json!({"name": "smoke"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{template}");
    let id = template["id"].as_str().expect("id");
    assert_eq!(template["object"], "agent.environment.template");

    let (status, fetched) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/environments/templates/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["id"], id);
    assert_eq!(fetched["object"], "agent.environment.template");
}

#[tokio::test]
async fn unsupported_methods_keep_the_json_envelope() {
    let router = harness();
    for (method, uri) in [
        (Method::PUT, "/v1/agents"),
        (Method::PATCH, "/v1/agents/agent_x"),
        (Method::PUT, "/v1/agents/environments/templates"),
        (Method::PUT, "/v1/agents/environments/templates/tmpl_x"),
    ] {
        let (status, value) = send(&router, method, uri, None).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{uri}: {value}");
        assert_eq!(
            value["error"]["code"], "method_not_allowed",
            "{uri}: {value}"
        );
    }
}
