//! One `SessionAgentResource` projection for JSON create/retrieve/list/update.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, TurnPolicy};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "test-deployment-key";
const AGENT_KEYS: [&str; 11] = [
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

struct Harness {
    router: Router,
    _workspace: TempDir,
}

fn harness() -> Harness {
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
            turn_policy: TurnPolicy::Manual,
            ..ServiceConfig::default()
        },
    ));
    Harness {
        router: build_router(AppState::new(service, Arc::new(config))),
        _workspace: workspace,
    }
}

async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"));
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let body = match body {
        Some(value) => Body::from(value.to_string()),
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("request"))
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

fn assert_agent_shape(agent: &Value) {
    let mut keys: Vec<&str> = agent
        .as_object()
        .expect("agent")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    let mut expected = AGENT_KEYS.to_vec();
    expected.sort_unstable();
    assert_eq!(keys, expected, "{agent}");
    assert_eq!(agent["id"], json!("root"));
    assert_eq!(agent["name"], Value::Null);
    assert_eq!(agent["reasoning"], json!({"effort": null, "summary": null}));
    assert_eq!(
        agent["text"],
        json!({"format": {"type": "text"}, "verbosity": "medium"})
    );
    assert_eq!(agent["service_tier"], json!("auto"));
    assert_eq!(
        agent["multi_agent"],
        json!({"enabled": false, "max_concurrent_subagents": null})
    );
    assert_eq!(agent["compaction"], json!({"async": false}));
    assert_eq!(agent["experimental"], json!({"time_awareness": false}));
}

#[tokio::test]
async fn json_and_http_views_share_one_complete_agent_projection() {
    let harness = harness();
    let tool = json!({
        "type": "mcp",
        "server_label": "deepwiki",
        "server_url": "https://user:secret@mcp.example.test/mcp?token=secret#fragment",
        "headers": {"Authorization": "Bearer secret"},
        "allowed_tools": ["search", "read"]
    });
    let (status, created) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({
            "logicalId": "agent-projection",
            "agent": {
                "model": "model-a",
                "instructions": "be brief",
                "tools": [tool]
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let agent = &created["agent"];
    assert_agent_shape(agent);
    assert_eq!(agent["model"], json!("model-a"));
    assert_eq!(agent["instructions"], json!("be brief"));
    assert_eq!(agent["tools"].as_array().expect("tools").len(), 1);
    let projected = &agent["tools"][0];
    assert_eq!(projected["type"], json!("mcp"));
    assert_eq!(
        projected["transport"],
        json!({"type": "http", "server_url": "https://mcp.example.test/mcp"})
    );
    assert_eq!(projected["allowed_tools"], json!(["search", "read"]));
    assert_eq!(projected["credential_id"], Value::Null);
    assert_eq!(projected["request_metadata"], json!({}));
    assert_eq!(projected["required"], json!(false));
    assert_eq!(projected["connection_origin"], json!("service"));
    let rendered = created.to_string();
    assert!(!rendered.contains("Bearer"), "{rendered}");
    assert!(!rendered.contains("token=secret"), "{rendered}");

    let (status, retrieved) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions/agent-projection",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retrieved}");
    assert_eq!(
        retrieved["agent"], *agent,
        "retrieve uses the same projection"
    );

    let (status, page) = send(
        &harness.router,
        Method::GET,
        "/v1/agents/sessions?limit=10",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["data"][0]["agent"], *agent,
        "list uses the same projection"
    );

    // POST update changes the session-local model/tools, not the frozen id/name
    // or the instructions column.
    let (status, updated) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-projection",
        Some(json!({"agent": {"model": "model-b", "tools": []}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_agent_shape(&updated["agent"]);
    assert_eq!(updated["agent"]["model"], json!("model-b"));
    assert_eq!(updated["agent"]["instructions"], json!("be brief"));
    assert_eq!(updated["agent"]["tools"], json!([]));

    // A row without a model projects the official empty string, not `null`.
    let (status, empty) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({"logicalId": "agent-empty"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{empty}");
    assert_agent_shape(&empty["agent"]);
    assert_eq!(empty["agent"]["model"], json!(""));
    assert_eq!(empty["agent"]["instructions"], Value::Null);
    assert_eq!(empty["agent"]["tools"], json!([]));
}
