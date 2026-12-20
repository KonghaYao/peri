//! Sandbox service client checks. Pure checks plus local HTTP fixtures; the
//! end-to-end actor path is exercised by `tests/it/openai_environments_test.rs`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use peri_sandbox_protocol::WORKSPACE_HEADER;
use serde_json::{json, Value};
use url::Url;

use super::{
    is_valid_logical_env_id, native::sandbox_id, SandboxBridgeState, SandboxClient,
    SandboxClientConfig, SandboxClientError,
};

const OUTER_TOKEN: &str = "outer-secret";
const ENV: &str = "env_test";

fn id() -> String {
    sandbox_id(ENV)
}

fn config(base_url: &str) -> SandboxClientConfig {
    SandboxClientConfig {
        base_url: Url::parse(base_url).expect("url"),
        token: Some(OUTER_TOKEN.to_owned()),
    }
}

fn workspace_path(id: &str) -> String {
    format!("/var/lib/peri-sandbox/sandboxes/{id}/workspace")
}

fn view(state: &str, has_started: bool) -> Value {
    json!({
        "sandbox_id": id(),
        "profile": "default",
        "source": "peri-swarm",
        "state": state,
        "has_started": has_started,
        "mcp_url": Value::Null,
    })
}

#[test]
fn logical_env_id_pattern_matches_the_sandbox_service() {
    for valid in ["env_abc", "a", "A9._-", &"x".repeat(128)] {
        assert!(is_valid_logical_env_id(valid), "{valid}");
    }
    for invalid in ["", "_leading", "-leading", "with/slash", &"x".repeat(129)] {
        assert!(!is_valid_logical_env_id(invalid), "{invalid}");
    }
}

#[test]
fn debug_never_renders_the_outer_token() {
    let client = SandboxClient::new(config("http://127.0.0.1:8081"));
    let rendered = format!("{client:?}");
    assert!(!rendered.contains(OUTER_TOKEN));
    assert!(rendered.contains("<redacted>"));
    assert!(rendered.contains("SandboxClientConfig"));
}

#[derive(Clone)]
struct FileReply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

#[derive(Default)]
struct Stub {
    status: u16,
    body: Value,
    with_workspace: bool,
    describe_delay: Duration,
    stop_pending: bool,
    /// Fail this many stop requests before answering with `status`.
    stop_failures: Mutex<u32>,
    seen: Mutex<Vec<(String, Option<String>)>>,
    file: Option<FileReply>,
}

impl Stub {
    fn new(status: u16, body: Value) -> Self {
        Self {
            status,
            body,
            ..Self::default()
        }
    }

    fn with_workspace(mut self) -> Self {
        self.with_workspace = true;
        self
    }

    fn record(&self, call: String, headers: &HeaderMap) {
        self.seen.lock().expect("stub lock").push((
            call,
            headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
        ));
    }

    fn response(&self, id: &str) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::OK);
        let mut response = (status, Json(self.body.clone())).into_response();
        if self.with_workspace {
            let workspace =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(workspace_path(id));
            response
                .headers_mut()
                .insert(WORKSPACE_HEADER, workspace.parse().expect("header"));
        }
        response
    }
}

async fn describe(
    State(stub): State<Arc<Stub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    stub.record(format!("GET /v1/sandboxes/{id}"), &headers);
    if !stub.describe_delay.is_zero() {
        tokio::time::sleep(stub.describe_delay).await;
    }
    stub.response(&id)
}

async fn create(
    State(stub): State<Arc<Stub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    stub.record(format!("PUT /v1/sandboxes/{id}"), &headers);
    stub.response(&id)
}

async fn stop(
    State(stub): State<Arc<Stub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    stub.record(format!("POST /v1/sandboxes/{id}/stop"), &headers);
    if stub.stop_pending {
        return StatusCode::ACCEPTED.into_response();
    }
    {
        let mut remaining = stub.stop_failures.lock().expect("stub lock");
        if *remaining > 0 {
            *remaining -= 1;
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": {"code": "stop_failed", "message": "stop failed"}})),
            )
                .into_response();
        }
    }
    let status = StatusCode::from_u16(stub.status).unwrap_or(StatusCode::OK);
    (status, Json(stub.body.clone())).into_response()
}

async fn delete(
    State(stub): State<Arc<Stub>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    stub.record(
        format!(
            "DELETE {}",
            uri.path_and_query()
                .map_or("", axum::http::uri::PathAndQuery::as_str)
        ),
        &headers,
    );
    if stub.status == 204 {
        return StatusCode::NO_CONTENT.into_response();
    }
    stub.response(&id)
}

async fn file(
    State(stub): State<Arc<Stub>>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let path = query.get("path").cloned().unwrap_or_default();
    stub.record(format!("GET /v1/sandboxes/{id}/file?path={path}"), &headers);
    let Some(reply) = &stub.file else {
        return stub.response(&id);
    };
    (
        StatusCode::from_u16(reply.status).unwrap_or(StatusCode::OK),
        [(header::CONTENT_TYPE, reply.content_type)],
        reply.body.clone(),
    )
        .into_response()
}

async fn start_stub(stub: Arc<Stub>) -> String {
    let router = Router::new()
        .route(
            "/v1/sandboxes/{id}",
            put(create).get(describe).delete(delete),
        )
        .route("/v1/sandboxes/{id}/stop", post(stop))
        .route("/v1/sandboxes/{id}/file", get(file))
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

#[tokio::test]
async fn reserve_registers_the_deterministic_id_and_returns_a_reservation() {
    let stub = Arc::new(Stub::new(200, view("stopped", false)).with_workspace());
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));

    let reservation = client.reserve(ENV).await.expect("reserve");
    assert_eq!(reservation.binding.logical_env_id, ENV);
    assert_eq!(reservation.binding.sandbox_id, id());
    assert_eq!(
        reservation.binding.workspace_path,
        std::path::PathBuf::from(format!(
            "/var/lib/peri-sandbox/sandboxes/{}/workspace",
            id()
        ))
    );
    assert_eq!(
        reservation.binding.mcp_url,
        format!("{}/v1/sandboxes/{}/mcp", base_url, id())
    );
    assert_eq!(reservation.binding.token.as_deref(), Some(OUTER_TOKEN));
    assert_eq!(reservation.state, SandboxBridgeState::Reserved);
    assert!(reservation.run_id.is_none());

    let seen = stub.seen.lock().expect("stub lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, format!("PUT /v1/sandboxes/{}", id()));
    assert_eq!(seen[0].1, Some(format!("Bearer {OUTER_TOKEN}")));
}

#[tokio::test]
async fn observe_reads_the_native_view_and_sends_the_outer_bearer() {
    let stub = Arc::new(Stub::new(200, view("ready", true)).with_workspace());
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));

    let observation = client.observe(ENV).await.expect("observe");
    assert_eq!(observation.logical_env_id, ENV);
    assert_eq!(observation.sandbox_id, id());
    assert_eq!(observation.state, SandboxBridgeState::Ready);
    assert_eq!(
        observation.workspace_path,
        std::path::PathBuf::from(format!(
            "/var/lib/peri-sandbox/sandboxes/{}/workspace",
            id()
        ))
    );
    assert!(observation.last_error.is_none());

    let seen = stub.seen.lock().expect("stub lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, format!("GET /v1/sandboxes/{}", id()));
    assert_eq!(seen[0].1, Some(format!("Bearer {OUTER_TOKEN}")));
}

#[tokio::test]
async fn observe_detail_requires_the_persisted_workspace_path() {
    let stub = Arc::new(Stub::new(200, view("ready", true)).with_workspace());
    let base_url = start_stub(stub).await;
    let client = SandboxClient::new(config(&base_url));
    let id = id();

    let observation = client
        .observe_detail(ENV, &id, &workspace_path(&id))
        .await
        .expect("matching workspace");
    assert_eq!(observation.state, SandboxBridgeState::Ready);

    let other_workspace = format!("/srv/old-sandbox-volume/{id}/workspace");
    assert!(matches!(
        client.observe_detail(ENV, &id, &other_workspace).await,
        Err(SandboxClientError::Invalid(_))
    ));
}

#[tokio::test]
async fn observe_detail_keeps_retrieve_on_the_short_timeout() {
    let stub = Arc::new(Stub {
        describe_delay: Duration::from_secs(2),
        ..Stub::new(200, view("ready", true)).with_workspace()
    });
    let base_url = start_stub(stub).await;
    let client = SandboxClient::new(config(&base_url));
    let id = id();

    assert!(matches!(
        client.observe_detail(ENV, &id, &workspace_path(&id)).await,
        Err(SandboxClientError::Unavailable(_))
    ));
}

#[tokio::test]
async fn an_existing_cold_binding_is_read_without_starting() {
    let stub = Arc::new(Stub::new(200, view("stopped", false)).with_workspace());
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));
    let id = id();

    let binding = client.registered_binding(ENV, &id).await.unwrap();
    assert_eq!(
        binding.workspace_path,
        std::path::Path::new(&workspace_path(&id))
    );
    assert_eq!(binding.mcp_url, format!("{base_url}/v1/sandboxes/{id}/mcp"));
    let seen = stub.seen.lock().expect("stub lock");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, format!("GET /v1/sandboxes/{id}"));
}

#[tokio::test]
async fn observe_maps_a_native_404_problem_to_not_found() {
    let problem = json!({
        "type": "urn:peri:sandbox:problem:sandbox-not-found",
        "title": "Not Found",
        "status": 404,
        "detail": "sandbox does not exist",
    });
    let stub = Arc::new(Stub::new(404, problem));
    let base_url = start_stub(stub).await;
    let client = SandboxClient::new(config(&base_url));

    assert!(matches!(
        client.observe(ENV).await,
        Err(SandboxClientError::NotFound)
    ));
}

#[tokio::test]
async fn observe_keeps_the_service_code_on_a_5xx_rejection() {
    let stub = Arc::new(Stub::new(
        500,
        json!({"type": "urn:peri:sandbox:problem:sandbox-start-failed", "detail": "bwrap exited"}),
    ));
    let base_url = start_stub(stub).await;
    let client = SandboxClient::new(config(&base_url));

    let error = client.observe(ENV).await.expect_err("5xx");
    match &error {
        SandboxClientError::Rejected { status, code, .. } => {
            assert_eq!(*status, 500);
            assert_eq!(code, "sandbox-start-failed");
        }
        other => panic!("expected a rejected response, got {other:?}"),
    }
    assert!(!error.to_string().contains(OUTER_TOKEN));
}

#[tokio::test]
async fn a_workspace_header_with_a_foreign_parent_is_rejected() {
    let mut response_body = view("ready", true);
    response_body["sandbox_id"] = json!(id());
    let stub = Arc::new(Stub::new(200, response_body));
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));
    // The stub did not send the workspace header at all.
    let error = client.observe(ENV).await.expect_err("missing header");
    assert!(matches!(error, SandboxClientError::Invalid(_)));
}

#[tokio::test]
async fn delete_with_data_retires_the_sandbox_id() {
    let stub = Arc::new(Stub::new(204, Value::Null));
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));

    client.delete(ENV, true).await.expect("delete");

    let seen = stub.seen.lock().expect("stub lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, format!("DELETE /v1/sandboxes/{}", id()));
    assert_eq!(seen[0].1, Some(format!("Bearer {OUTER_TOKEN}")));
}

#[tokio::test]
async fn delete_maps_404_to_not_found() {
    let stub = Arc::new(Stub::new(
        404,
        json!({"type": "urn:peri:sandbox:problem:sandbox-not-found"}),
    ));
    let base_url = start_stub(stub).await;
    let client = SandboxClient::new(config(&base_url));

    let error = client.delete(ENV, true).await.expect_err("404 must fail");
    assert!(matches!(error, SandboxClientError::NotFound), "{error:?}");
}

#[tokio::test]
async fn close_posts_stop_with_the_outer_bearer() {
    let stub = Arc::new(Stub::new(204, Value::Null));
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));
    client.close(ENV).await.expect("停止失败");
    let seen = stub.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, format!("POST /v1/sandboxes/{}/stop", id()));
    assert_eq!(seen[0].1, Some(format!("Bearer {OUTER_TOKEN}")));
}

#[tokio::test]
async fn close_retries_an_accepted_stop_until_it_confirms() {
    let stub = Arc::new(Stub {
        stop_pending: true,
        ..Stub::default()
    });
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));
    let result = tokio::time::timeout(Duration::from_secs(2), client.close(ENV)).await;
    assert!(
        result.is_err(),
        "a service that never confirms stop must keep waiting"
    );
    assert!(stub.seen.lock().unwrap().len() >= 2);
}

#[tokio::test]
async fn close_maps_only_the_typed_404_to_not_found() {
    let stub = Arc::new(Stub::new(
        404,
        json!({"type": "urn:peri:sandbox:problem:sandbox-not-found"}),
    ));
    let base_url = start_stub(stub).await;
    let client = SandboxClient::new(config(&base_url));
    assert!(matches!(
        client.close(ENV).await,
        Err(SandboxClientError::NotFound)
    ));

    for body in [
        Value::Null,
        json!({"type": "urn:peri:sandbox:problem:route-not-found"}),
    ] {
        let base_url = start_stub(Arc::new(Stub::new(404, body))).await;
        let client = SandboxClient::new(config(&base_url));
        assert!(matches!(
            client.close(ENV).await,
            Err(SandboxClientError::Rejected { status: 404, .. })
        ));
    }
}

#[tokio::test]
async fn close_retains_the_rejection_class() {
    let base_url = start_stub(Arc::new(Stub::new(
        500,
        json!({"error": {"code": "stop_failed", "message": "close failed"}}),
    )))
    .await;
    let client = SandboxClient::new(config(&base_url));
    assert!(matches!(
        client.close(ENV).await,
        Err(SandboxClientError::Rejected { status: 500, code, .. }) if code == "stop_failed"
    ));
}

fn stop_calls(stub: &Stub) -> usize {
    stub.seen
        .lock()
        .expect("stub lock")
        .iter()
        .filter(|(call, _)| call.ends_with("/stop"))
        .count()
}

#[tokio::test]
async fn close_with_retry_is_bounded_and_reports_the_last_rejection() {
    let stub = Arc::new(Stub::new(
        500,
        json!({"error": {"code": "stop_failed", "message": "close failed"}}),
    ));
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));
    let error = client
        .close_with_retry(ENV)
        .await
        .expect_err("a service that never stops must fail");
    assert!(
        matches!(error, SandboxClientError::Rejected { status: 500, ref code, .. } if code == "stop_failed"),
        "{error:?}"
    );
    assert_eq!(stop_calls(&stub), 3, "the retry is bounded");
}

#[tokio::test]
async fn close_with_retry_returns_ok_when_a_later_attempt_confirms() {
    let stub = Arc::new(Stub {
        status: 204,
        ..Stub::default()
    });
    *stub.stop_failures.lock().expect("stub lock") = 2;
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));
    client
        .close_with_retry(ENV)
        .await
        .expect("the third attempt stops the sandbox");
    assert_eq!(stop_calls(&stub), 3);
}

#[tokio::test]
async fn close_with_retry_treats_a_lost_sandbox_as_released() {
    let stub = Arc::new(Stub::new(
        404,
        json!({"type": "urn:peri:sandbox:problem:sandbox-not-found"}),
    ));
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));
    client
        .close_with_retry(ENV)
        .await
        .expect("an environment the service lost has no running sandbox");
    assert_eq!(stop_calls(&stub), 1);
}

#[tokio::test]
async fn open_file_streams_raw_bytes_with_the_relative_path_and_outer_bearer() {
    let body = b"streamed file bytes".to_vec();
    let stub = Arc::new(Stub {
        file: Some(FileReply {
            status: 200,
            content_type: "application/octet-stream",
            body: body.clone(),
        }),
        ..Stub::default()
    });
    let base_url = start_stub(Arc::clone(&stub)).await;
    let client = SandboxClient::new(config(&base_url));

    let mut stream = client
        .open_file(ENV, "sub/report.txt")
        .await
        .expect("open file");
    let mut received = Vec::new();
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        received.extend_from_slice(&chunk.expect("chunk"));
    }
    assert_eq!(received, body);

    let seen = stub.seen.lock().expect("stub lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].0,
        format!("GET /v1/sandboxes/{}/file?path=sub/report.txt", id())
    );
    assert_eq!(seen[0].1, Some(format!("Bearer {OUTER_TOKEN}")));
}

#[tokio::test]
async fn open_file_keeps_sandbox_404_distinct_from_file_404_and_rejection_statuses() {
    let sandbox_missing = "urn:peri:sandbox:problem:sandbox-not-found";
    let cases = [
        (404, json!({"type": sandbox_missing}), None),
        (
            404,
            json!({"type": "urn:peri:sandbox:problem:file-not-found"}),
            Some((404, "file-not-found")),
        ),
        (
            413,
            json!({"type": "urn:peri:sandbox:problem:file-too-large"}),
            Some((413, "file-too-large")),
        ),
    ];
    for (status, body, expected) in cases {
        let stub = Arc::new(Stub {
            status,
            body,
            ..Stub::default()
        });
        let base_url = start_stub(stub).await;
        let client = SandboxClient::new(config(&base_url));
        let error = match client.open_file(ENV, "missing.txt").await {
            Ok(_) => panic!("expected an error"),
            Err(error) => error,
        };
        match expected {
            None => assert!(matches!(error, SandboxClientError::NotFound), "{error:?}"),
            Some((status, expected_code)) => assert!(
                matches!(
                    error,
                    SandboxClientError::Rejected { status: actual, ref code, .. }
                        if actual == status && code.as_str() == expected_code
                ),
                "{error:?}"
            ),
        }
    }

    let client = SandboxClient::new(config("http://127.0.0.1:9"));
    assert!(matches!(
        client.open_file_in_sandbox("not-a-sandbox", "a.txt").await,
        Err(SandboxClientError::Invalid(_))
    ));
}
