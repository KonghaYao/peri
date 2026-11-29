//! Bun bridge client checks. Pure checks plus local HTTP fixtures; the end-to-end
//! actor path is exercised by `tests/it/openai_environments_test.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};
use url::Url;

use super::{
    is_valid_logical_env_id, BunSandboxClient, SandboxBridgeState, SandboxClientConfig,
    SandboxClientError,
};

const OUTER_TOKEN: &str = "outer-secret";

fn config(base_url: &str) -> SandboxClientConfig {
    SandboxClientConfig {
        base_url: Url::parse(base_url).expect("url"),
        token: Some(OUTER_TOKEN.to_owned()),
    }
}

#[test]
fn logical_env_id_pattern_matches_the_bun_service() {
    for valid in ["env_abc", "a", "A9._-", &"x".repeat(128)] {
        assert!(is_valid_logical_env_id(valid), "{valid}");
    }
    for invalid in ["", "_leading", "-leading", "with/slash", &"x".repeat(129)] {
        assert!(!is_valid_logical_env_id(invalid), "{invalid}");
    }
}

#[test]
fn debug_never_renders_the_outer_token() {
    let client = BunSandboxClient::new(config("http://127.0.0.1:8081"));
    let rendered = format!("{client:?}");
    assert!(!rendered.contains(OUTER_TOKEN));
    assert!(rendered.contains("<redacted>"));
    assert!(rendered.contains("SandboxClientConfig"));
}

#[derive(Default)]
struct Stub {
    status: u16,
    body: Value,
    hang: bool,
    seen: Mutex<Vec<(String, Option<String>)>>,
}

impl Stub {
    fn new(status: u16, body: Value) -> Self {
        Self {
            status,
            body,
            ..Self::default()
        }
    }
}

async fn observe_stub(State(stub): State<Arc<Stub>>, headers: HeaderMap) -> Response {
    stub.seen.lock().expect("stub lock").push((
        "/v1/sandboxes/env_test".to_owned(),
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    ));
    if stub.hang {
        std::future::pending::<()>().await;
    }
    let status = StatusCode::from_u16(stub.status).unwrap_or(StatusCode::OK);
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        stub.body.to_string(),
    )
        .into_response()
}

async fn delete_stub(State(stub): State<Arc<Stub>>, headers: HeaderMap, uri: Uri) -> Response {
    stub.seen.lock().expect("stub lock").push((
        format!(
            "DELETE {}",
            uri.path_and_query()
                .map_or("", axum::http::uri::PathAndQuery::as_str)
        ),
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    ));
    if stub.hang {
        std::future::pending::<()>().await;
    }
    let status = StatusCode::from_u16(stub.status).unwrap_or(StatusCode::OK);
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        stub.body.to_string(),
    )
        .into_response()
}

async fn start_stub(stub: Arc<Stub>) -> String {
    let router = Router::new()
        .route(
            "/v1/sandboxes/{logicalEnvId}",
            get(observe_stub).delete(delete_stub),
        )
        .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn sandbox_view(state: &str) -> Value {
    json!({
        "sandbox": {
            "logicalEnvId": "env_test",
            "sandboxId": "sbx_0123456789abcdef0123456789abcdef",
            "state": state,
            "runId": null,
            "workspacePath": "/var/lib/peri-sandbox/sandboxes/sbx_test/workspace",
            "mcpUrl": "http://127.0.0.1:8081/sandboxes/env_test/mcp",
            "lastUsedAt": "2026-11-28T00:00:00Z",
            "lastError": null,
            "providerVersion": "0.0.81"
        }
    })
}

#[tokio::test]
async fn observe_returns_the_typed_state_and_sends_the_outer_bearer() {
    let stub = Arc::new(Stub::new(200, sandbox_view("ready")));
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = BunSandboxClient::new(config(&base_url));

    let observation = client.observe("env_test").await.expect("observe");
    assert_eq!(observation.logical_env_id, "env_test");
    assert_eq!(
        observation.sandbox_id,
        "sbx_0123456789abcdef0123456789abcdef"
    );
    assert_eq!(observation.state, SandboxBridgeState::Ready);
    assert_eq!(
        observation.workspace_path,
        std::path::PathBuf::from("/var/lib/peri-sandbox/sandboxes/sbx_test/workspace")
    );
    assert!(observation.last_error.is_none());

    let seen = stub.seen.lock().expect("stub lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, Some(format!("Bearer {OUTER_TOKEN}")));
}

#[tokio::test]
async fn observe_maps_404_to_not_found() {
    let stub = Arc::new(Stub::new(
        404,
        json!({"error": {"code": "sandbox_not_found"}}),
    ));
    let base_url = start_stub(stub).await;
    let client = BunSandboxClient::new(config(&base_url));

    assert!(matches!(
        client.observe("env_test").await,
        Err(SandboxClientError::NotFound)
    ));
}

#[tokio::test]
async fn observe_keeps_the_bridge_code_on_a_5xx_rejection() {
    let stub = Arc::new(Stub::new(500, json!({"error": {"code": "internal_error"}})));
    let base_url = start_stub(stub).await;
    let client = BunSandboxClient::new(config(&base_url));

    let error = client.observe("env_test").await.expect_err("5xx");
    match &error {
        SandboxClientError::Rejected { status, code, .. } => {
            assert_eq!(*status, 500);
            assert_eq!(code, "internal_error");
        }
        other => panic!("expected a rejected response, got {other:?}"),
    }
    assert!(!error.to_string().contains(OUTER_TOKEN));
}

#[tokio::test]
async fn delete_releases_the_reservation_with_the_outer_bearer() {
    let stub = Arc::new(Stub::new(
        200,
        json!({"logicalEnvId": "env_test", "closed": false, "deletedData": true}),
    ));
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = BunSandboxClient::new(config(&base_url));

    client.delete("env_test", true).await.expect("delete");

    let seen = stub.seen.lock().expect("stub lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "DELETE /v1/sandboxes/env_test?deleteData=true");
    assert_eq!(seen[0].1, Some(format!("Bearer {OUTER_TOKEN}")));
}

#[tokio::test]
async fn delete_maps_404_to_not_found() {
    let stub = Arc::new(Stub::new(
        404,
        json!({"error": {"code": "sandbox_not_found"}}),
    ));
    let base_url = start_stub(stub).await;
    let client = BunSandboxClient::new(config(&base_url));

    assert!(matches!(
        client.delete("env_test", true).await,
        Err(SandboxClientError::NotFound)
    ));
}

#[tokio::test]
async fn observe_reads_the_bridge_last_error() {
    let mut body = sandbox_view("failed");
    body["sandbox"]["lastError"] = json!({"code": "start_failed", "message": "bwrap exited"});
    let stub = Arc::new(Stub::new(200, body));
    let base_url = start_stub(stub).await;
    let client = BunSandboxClient::new(config(&base_url));

    let observation = client.observe("env_test").await.expect("observe");
    assert_eq!(observation.state, SandboxBridgeState::Failed);
    let failure = observation.last_error.expect("last error");
    assert_eq!(failure.code, "start_failed");
    assert_eq!(failure.message, "bwrap exited");
}

#[tokio::test]
async fn test_observe_detail_has_a_1500_ms_request_budget() {
    let stub = Arc::new(Stub {
        hang: true,
        ..Stub::default()
    });
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = BunSandboxClient::new(config(&base_url));
    let error = tokio::time::timeout(
        Duration::from_millis(1900),
        client.observe_detail(
            "env_test",
            "sbx_0123456789abcdef0123456789abcdef",
            "/workspace",
        ),
    )
    .await
    .expect("retrieve 观察没有在自己的预算内结束")
    .expect_err("桥未响应");
    assert!(matches!(error, SandboxClientError::Unavailable(_)));
    assert_eq!(stub.seen.lock().unwrap().len(), 1);
    assert!(!error.to_string().contains(&base_url));
    assert!(!error.to_string().contains(OUTER_TOKEN));
}

#[tokio::test]
async fn test_close_sends_authenticated_stop_only_delete() {
    let stub = Arc::new(Stub::new(204, Value::Null));
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = BunSandboxClient::new(config(&base_url));
    client.close("env_test").await.expect("停止失败");
    let seen = stub.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "DELETE /v1/sandboxes/env_test");
    assert_eq!(seen[0].1, Some(format!("Bearer {OUTER_TOKEN}")));
    assert!(
        !seen[0].0.contains("deleteData"),
        "close 不得请求删除数据: {}",
        seen[0].0
    );
}

#[tokio::test]
async fn test_close_maps_only_typed_404_to_not_found() {
    let body = json!({"error": {"code": "sandbox_not_found"}});
    let base_url = start_stub(Arc::new(Stub::new(404, body))).await;
    let client = BunSandboxClient::new(config(&base_url));
    assert!(matches!(
        client.close("env_test").await,
        Err(SandboxClientError::NotFound)
    ));

    for body in [Value::Null, json!({"error": {"code": "route_not_found"}})] {
        let base_url = start_stub(Arc::new(Stub::new(404, body))).await;
        let client = BunSandboxClient::new(config(&base_url));
        assert!(matches!(
            client.close("env_test").await,
            Err(SandboxClientError::Rejected { status: 404, .. })
        ));
    }
}

#[tokio::test]
async fn test_close_retains_the_rejection_class() {
    let base_url = start_stub(Arc::new(Stub::new(
        500,
        json!({"error": {"code": "stop_failed"}}),
    )))
    .await;
    let client = BunSandboxClient::new(config(&base_url));
    assert!(matches!(
        client.close("env_test").await,
        Err(SandboxClientError::Rejected { status: 500, code, .. }) if code == "stop_failed"
    ));
}

#[tokio::test]
async fn test_close_has_a_two_second_request_budget() {
    let stub = Arc::new(Stub {
        hang: true,
        ..Stub::default()
    });
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = BunSandboxClient::new(config(&base_url));
    let result = tokio::time::timeout(Duration::from_secs(4), client.close("env_test"))
        .await
        .expect("停止请求没有在自己的预算内结束");
    assert!(matches!(result, Err(SandboxClientError::Unavailable(_))));
    assert_eq!(stub.seen.lock().unwrap().len(), 1);
}
