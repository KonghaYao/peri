//! HTTP contract for environment templates
//! (`/v1/agents/environments/templates`).
//!
//! Templates store only the safe metadata the official response returns.
//! Confidential inputs (`env`, `setup_commands`) and archive-carrying inputs
//! (`files`, `plugins`, inline `skills`) must be rejected with `422`, never
//! stored and never applied: `environments.create` keeps rejecting any
//! `environment_template_id`.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, SwarmService};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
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
    let workspace = tempfile::tempdir().expect("workspace");
    let service: Arc<dyn SwarmService> =
        Arc::new(InMemorySwarmService::in_memory(ServiceConfig::default()));
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    build_router(AppState::new(service, config(&workspace)).with_registry(store))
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

async fn create_template(router: &Router, body: Option<Value>) -> Value {
    let (status, value) = send(
        router,
        Method::POST,
        "/v1/agents/environments/templates",
        body.as_ref(),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    value
}

fn error_code(value: &Value) -> &str {
    value["error"]["code"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn create_resolves_the_official_defaults() {
    let router = harness();
    let template = create_template(&router, None).await;

    assert!(template["id"].as_str().unwrap().starts_with("tmpl_"));
    assert_eq!(template["object"], "agent.environment.template");
    assert!(template["created_at"].as_i64().unwrap() > 0);
    assert!(template["updated_at"].as_i64().unwrap() >= template["created_at"].as_i64().unwrap());
    assert!(template["name"].is_null());
    assert_eq!(template["capability_directories"], json!([]));
    assert_eq!(template["files"], json!([]));
    assert_eq!(
        template["network"],
        json!({"access": "enabled", "allowed_domains": []})
    );
    assert!(template["network"].get("blocked_domains").is_none());
    assert_eq!(
        template["packages"],
        json!({"npm": [], "python": [], "system": []})
    );
    assert_eq!(template["plugins"], json!([]));
    assert_eq!(template["skills"], json!([]));
    assert!(template.get("desktop").is_none());
}

#[tokio::test]
async fn create_round_trips_the_safe_metadata() {
    let router = harness();
    let body = json!({
        "name": "node",
        "capability_directories": ["/opt/skills"],
        "network": {"access": "restricted", "allowed_domains": ["example.test"]},
        "packages": {"npm": ["left-pad"], "python": ["requests"], "system": ["git"]},
        "skills": [
            {"type": "skill_reference", "skill_id": "skill_1", "version": "latest"},
            {"type": "skill_reference", "skill_id": "skill_2", "version": "3"}
        ],
        "desktop": {"enabled": true}
    });
    let template = create_template(&router, Some(body)).await;

    assert_eq!(template["name"], "node");
    assert_eq!(template["capability_directories"], json!(["/opt/skills"]));
    assert_eq!(
        template["network"],
        json!({"access": "restricted", "allowed_domains": ["example.test"]})
    );
    assert_eq!(
        template["packages"],
        json!({"npm": ["left-pad"], "python": ["requests"], "system": ["git"]})
    );
    assert_eq!(
        template["skills"],
        json!([
            {"type": "skill_reference", "skill_id": "skill_1", "version": "latest"},
            {"type": "skill_reference", "skill_id": "skill_2", "version": "3"}
        ])
    );
    assert_eq!(template["desktop"], json!({"enabled": true}));
    assert_eq!(template["files"], json!([]));
    assert_eq!(template["plugins"], json!([]));
}

#[tokio::test]
async fn blocked_domains_are_stored_but_never_returned() {
    let router = harness();
    let body = json!({
        "network": {"access": "restricted", "blocked_domains": ["blocked.test"]}
    });
    let template = create_template(&router, Some(body)).await;
    assert_eq!(
        template["network"],
        json!({"access": "restricted", "allowed_domains": []})
    );
    assert!(template["network"].get("blocked_domains").is_none());
}

#[tokio::test]
async fn confidential_and_archive_inputs_are_422() {
    let router = harness();
    let cases = [
        (json!({"env": {"SECRET": "value"}}), "env.SECRET"),
        (
            json!({"setup_commands": [{"command": "echo hi"}]}),
            "setup_commands[0]",
        ),
        (
            json!({"files": [{"type": "inline", "path": "/workspace/a", "data": "aGk="}]}),
            "files[0]",
        ),
        (
            json!({"plugins": [{"type": "inline", "source": {}}]}),
            "plugins[0]",
        ),
        (
            json!({"skills": [{"type": "inline", "name": "n", "description": "d", "source": {}}]}),
            "skills[0]",
        ),
    ];
    for (body, param) in cases {
        let (status, value) = send(
            &router,
            Method::POST,
            "/v1/agents/environments/templates",
            Some(&body),
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {value}");
        assert_eq!(
            error_code(&value),
            "unsupported_contract",
            "{body}: {value}"
        );
        assert_eq!(value["error"]["details"]["param"], param, "{body}: {value}");
    }

    // Empty/null spellings are the official "nothing to apply" forms.
    let empty = create_template(
        &router,
        Some(json!({
            "env": {},
            "setup_commands": [],
            "files": [],
            "plugins": []
        })),
    )
    .await;
    assert_eq!(empty["files"], json!([]));
    assert_eq!(empty["plugins"], json!([]));
}

#[tokio::test]
async fn invalid_fields_are_bad_requests() {
    let router = harness();
    let many_directories = json!((0..33)
        .map(|index| format!("/opt/{index}"))
        .collect::<Vec<_>>());
    let cases = [
        (json!({"name": ""}), "name"),
        (json!({"name": "x".repeat(257)}), "name"),
        (
            json!({"capability_directories": many_directories}),
            "capability_directories",
        ),
        (
            json!({"capability_directories": [""]}),
            "capability_directories[0]",
        ),
        (
            json!({"packages": {"npm": ["x".repeat(513)]}}),
            "packages.npm[0]",
        ),
        (json!({"network": {}}), "network.access"),
        (
            json!({"network": {"access": "enabled", "blocked_domains": ["blocked.test"]}}),
            "network.blocked_domains",
        ),
        (
            json!({
                "network": {
                    "access": "restricted",
                    "allowed_domains": ["allowed.test"],
                    "blocked_domains": ["blocked.test"]
                }
            }),
            "network.blocked_domains",
        ),
        (
            json!({"network": {"access": "restricted", "blocked_domains": ["*.test"]}}),
            "network.blocked_domains[0]",
        ),
        (json!({"desktop": {}}), "desktop.enabled"),
        (
            json!({"skills": [{"type": "skill_reference", "skill_id": "s", "version": "0"}]}),
            "skills[0].version",
        ),
        (
            json!({"skills": [{"type": "skill_reference", "skill_id": "s", "version": "abc"}]}),
            "skills[0].version",
        ),
        (
            json!({"skills": [{"type": "skill_reference"}]}),
            "skills[0].skill_id",
        ),
    ];
    for (body, field) in cases {
        let (status, value) = send(
            &router,
            Method::POST,
            "/v1/agents/environments/templates",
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
        "/v1/agents/environments/templates",
        Some(&json!({"network": {"access": "enabled", "unknown": true}})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "unknown_field");
    assert_eq!(value["error"]["details"]["field"], "network.unknown");

    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/environments/templates",
        Some(&json!({"unknown": true})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "unknown_field");
}

#[tokio::test]
async fn update_replaces_and_clears_fields() {
    let router = harness();
    let template = create_template(
        &router,
        Some(json!({
            "name": "old",
            "capability_directories": ["/old"],
            "network": {"access": "restricted", "allowed_domains": ["old.test"]},
            "packages": {"npm": ["old"], "python": ["pkg"], "system": ["git"]},
            "skills": [{"type": "skill_reference", "skill_id": "old_skill"}],
            "desktop": {"enabled": true}
        })),
    )
    .await;
    let id = template["id"].as_str().unwrap();

    let (status, updated) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/environments/templates/{id}"),
        Some(&json!({
            "name": null,
            "capability_directories": ["/new"],
            "network": null,
            "packages": {"npm": ["new"]},
            "skills": [],
            "desktop": null,
            "env": {},
            "setup_commands": []
        })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert!(updated["name"].is_null());
    assert_eq!(updated["capability_directories"], json!(["/new"]));
    assert_eq!(
        updated["network"],
        json!({"access": "enabled", "allowed_domains": []})
    );
    assert_eq!(
        updated["packages"],
        json!({"npm": ["new"], "python": [], "system": []})
    );
    assert_eq!(updated["skills"], json!([]));
    assert!(updated.get("desktop").is_none());
    assert!(updated["updated_at"].as_i64().unwrap() >= template["updated_at"].as_i64().unwrap());

    // Omitted fields keep their stored value; an empty body is a valid no-op.
    let (status, unchanged) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/environments/templates/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(unchanged["capability_directories"], json!(["/new"]));

    let (status, value) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/environments/templates/{id}"),
        Some(&json!({"env": {"SECRET": "x"}})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_code(&value), "unsupported_contract");
    assert_eq!(value["error"]["details"]["param"], "env.SECRET");

    let (status, value) = send(
        &router,
        Method::POST,
        &format!("/v1/agents/environments/templates/{id}"),
        Some(&json!({"unknown": true})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&value), "unknown_field");

    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/environments/templates/tmpl_missing",
        Some(&json!({"name": "x"})),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&value), "unknown_environment_template");
}

#[tokio::test]
async fn list_paginates_by_the_id_cursor() {
    let router = harness();
    let mut ids = Vec::new();
    for name in ["first", "second", "third"] {
        let template = create_template(&router, Some(json!({"name": name}))).await;
        ids.push(template["id"].as_str().unwrap().to_owned());
    }

    let (status, page) = send(
        &router,
        Method::GET,
        "/v1/agents/environments/templates?limit=2",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["data"].as_array().unwrap().len(), 2);
    assert_eq!(page["has_more"], true);
    let cursor = page["nextCursor"].as_str().expect("cursor").to_owned();
    let first_page: Vec<String> = page["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|template| template["id"].as_str().unwrap().to_owned())
        .collect();
    let remaining: Vec<&String> = ids.iter().filter(|id| !first_page.contains(id)).collect();
    assert_eq!(remaining.len(), 1);

    let (status, page) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/environments/templates?limit=2&after={cursor}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["data"].as_array().unwrap().len(), 1);
    assert_eq!(&page["data"][0]["id"], remaining[0]);
    assert_eq!(page["has_more"], false);

    for query in ["limit=0", "limit=101", "order=sideways", "unknown=1"] {
        let (status, value) = send(
            &router,
            Method::GET,
            &format!("/v1/agents/environments/templates?{query}"),
            None,
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {value}");
        assert_eq!(error_code(&value), "invalid_query", "{query}: {value}");
    }
}

#[tokio::test]
async fn retrieve_and_delete_use_the_official_shapes() {
    let router = harness();
    let template = create_template(&router, Some(json!({"name": "node"}))).await;
    let id = template["id"].as_str().unwrap();

    let (status, fetched) = send(
        &router,
        Method::GET,
        &format!("/v1/agents/environments/templates/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched, template);

    let (status, value) = send(
        &router,
        Method::GET,
        "/v1/agents/environments/templates/tmpl_missing",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&value), "unknown_environment_template");

    let (status, deleted) = send(
        &router,
        Method::DELETE,
        &format!("/v1/agents/environments/templates/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        deleted,
        json!({
            "id": id,
            "deleted": true,
            "object": "agent.environment.template.deleted"
        })
    );

    let (status, value) = send(
        &router,
        Method::DELETE,
        &format!("/v1/agents/environments/templates/{id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&value), "unknown_environment_template");
}

#[tokio::test]
async fn environments_create_still_rejects_a_template_reference() {
    let router = harness();
    let template = create_template(&router, Some(json!({"name": "empty"}))).await;
    let id = template["id"].as_str().unwrap();

    let (status, value) = send(
        &router,
        Method::POST,
        "/v1/agents/environments",
        Some(&json!({
            "environment": {"type": "openai_hosted", "environment_template_id": id}
        })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(error_code(&value), "unsupported_environment_field");
    assert_eq!(
        value["error"]["details"]["param"],
        "environment.environment_template_id"
    );
}
