use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use chrono::DateTime;
use serde_json::Value;
use tower::ServiceExt;

use super::*;
use crate::bindings::{Binding, BindingsStore};
use crate::lifecycle::worker::LaunchFailureCode;
use crate::lifecycle::{Manager, ManagerConfig};
use crate::test_support::{FakeLauncher, StartBehaviour, StopBehaviour};

const HOST: &str = "127.0.0.1:8081";
const BASE_MILLIS: i64 = 1_796_169_600_000; // 2026-12-02T00:00:00Z

struct Harness {
    #[allow(dead_code)]
    directory: tempfile::TempDir,
    root: PathBuf,
    app: Router,
    bindings: Arc<BindingsStore>,
    launcher: Arc<FakeLauncher>,
    tick: Arc<AtomicUsize>,
}

impl Harness {
    fn start(token: Option<&str>) -> Self {
        Self::start_with_launcher(token, Arc::new(FakeLauncher::new()))
    }

    fn start_with_launcher(token: Option<&str>, launcher: Arc<FakeLauncher>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let bindings = Arc::new(BindingsStore::load(&root).unwrap());
        let token = token.map(|value| ExpectedToken::new(value).unwrap());
        let tick = Arc::new(AtomicUsize::new(0));
        let clock = Arc::clone(&tick);
        let manager = Arc::new(
            Manager::new_with_clock(
                ManagerConfig {
                    root: root.clone(),
                    bindings: Arc::clone(&bindings),
                    idle_ms: 30 * 60_000,
                    launcher: Arc::clone(&launcher)
                        as Arc<dyn crate::lifecycle::worker::WorkerLauncher>,
                },
                move || {
                    let index = clock.fetch_add(1, Ordering::SeqCst);
                    DateTime::from_timestamp_millis(BASE_MILLIS + index as i64 * 1_000)
                        .expect("test timestamp is valid")
                },
            )
            .unwrap(),
        );
        let state = AdminState::new(Arc::clone(&manager), token, HOST.to_owned());
        Self {
            directory,
            root,
            app: router(state),
            bindings,
            launcher,
            tick,
        }
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, headers, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn post(&self, body: &str) -> (StatusCode, HeaderMap, String) {
        self.send(request(Method::POST, "/v1/sandboxes", Some(body)))
            .await
    }

    async fn get(&self, uri: &str) -> (StatusCode, HeaderMap, String) {
        self.send(request(Method::GET, uri, None)).await
    }

    async fn delete(&self, uri: &str) -> (StatusCode, HeaderMap, String) {
        self.send(request(Method::DELETE, uri, None)).await
    }
}

fn request(method: Method, uri: &str, body: Option<&str>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, HOST);
    match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

fn assert_json_headers(headers: &HeaderMap) {
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        JSON_CONTENT_TYPE,
        "content type"
    );
}

fn error_of(body: &str) -> (String, String) {
    let value: Value = serde_json::from_str(body).unwrap();
    (
        value["error"]["code"].as_str().unwrap().to_owned(),
        value["error"]["message"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn healthz_is_the_only_unguarded_route() {
    let harness = Harness::start(Some("token"));
    let (status, headers, body) = harness.get("/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert_json_headers(&headers);
    assert_eq!(body, r#"{"status":"ok"}"#);

    let (status, headers, body) = harness.send(request(Method::POST, "/healthz", None)).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
    assert_eq!(
        error_of(&body),
        (
            "method_not_allowed".to_owned(),
            "method not allowed.".to_owned()
        )
    );
    // axum 的 `get()` 会自动接 HEAD；这里用显式 MethodFilter::GET，HEAD 也走 405。
    let (status, headers, _) = harness.send(request(Method::HEAD, "/healthz", None)).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET");
}

#[tokio::test]
async fn lazy_reserve_returns_fixed_identity_without_creating_directories() {
    let harness = Harness::start(None);
    let (status, headers, body) = harness
        .post(r#"{"logicalEnvId":"env-a","lazy":true}"#)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_json_headers(&headers);
    let value: Value = serde_json::from_str(&body).unwrap();
    let sandbox_id = "sbx_98ee61ee1f5ab036cbad06a6d94928f1";
    let workspace = harness.root.join(sandbox_id).join("workspace");
    assert_eq!(value["sandbox"]["logicalEnvId"], "env-a");
    assert_eq!(value["sandbox"]["sandboxId"], sandbox_id);
    assert_eq!(value["sandbox"]["state"], "reserved");
    assert!(value["sandbox"]["runId"].is_null());
    assert!(value["sandbox"]["lastError"].is_null());
    assert!(value["sandbox"]["providerVersion"].is_null());
    assert_eq!(
        value["sandbox"]["workspacePath"],
        workspace.to_str().unwrap()
    );
    assert_eq!(
        value["sandbox"]["mcpUrl"],
        "http://127.0.0.1:8081/sandboxes/env-a/mcp"
    );
    assert_eq!(value["sandbox"]["lastUsedAt"], "2026-12-02T00:00:00.000Z");
    // 预留不建目录、不起进程。
    assert!(!harness.root.join(sandbox_id).exists());
    assert!(harness.bindings.path().exists());

    #[cfg(unix)]
    {
        let expected = format!(
            "{{\"sandbox\":{{\"logicalEnvId\":\"env-a\",\"sandboxId\":\"{sandbox_id}\",\"state\":\"reserved\",\"runId\":null,\"workspacePath\":\"{}\",\"mcpUrl\":\"http://127.0.0.1:8081/sandboxes/env-a/mcp\",\"lastUsedAt\":\"2026-12-02T00:00:00.000Z\",\"lastError\":null,\"providerVersion\":null}}}}",
            workspace.to_str().unwrap()
        );
        assert_eq!(body, expected);
    }
}

#[tokio::test]
async fn repeated_reserve_keeps_identity_and_last_used_at() {
    let harness = Harness::start(None);
    let body = r#"{"logicalEnvId":"env-a","lazy":true}"#;
    let (_, _, first) = harness.post(body).await;
    let (_, _, second) = harness.post(body).await;
    assert_eq!(first, second);
    assert_eq!(harness.tick.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_lazy_reserve_returns_one_identity() {
    let harness = Harness::start(None);
    let body = r#"{"logicalEnvId":"env-a","lazy":true}"#;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let app = harness.app.clone();
        tasks.push(tokio::spawn(async move {
            let response = app
                .oneshot(request(Method::POST, "/v1/sandboxes", Some(body)))
                .await
                .unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            (status, headers, String::from_utf8(body.to_vec()).unwrap())
        }));
    }
    let mut bodies = std::collections::HashSet::new();
    for task in tasks {
        let (status, headers, body) = task.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_json_headers(&headers);
        bodies.insert(body);
    }
    assert_eq!(bodies.len(), 1, "all callers must see the same projection");
    let value: Value = serde_json::from_str(bodies.iter().next().unwrap()).unwrap();
    let sandbox_id = "sbx_98ee61ee1f5ab036cbad06a6d94928f1";
    assert_eq!(value["sandbox"]["state"], "reserved");
    assert_eq!(value["sandbox"]["sandboxId"], sandbox_id);
    assert_eq!(value["sandbox"]["lastUsedAt"], "2026-12-02T00:00:00.000Z");
    assert_eq!(
        value["sandbox"]["workspacePath"],
        harness
            .root
            .join(sandbox_id)
            .join("workspace")
            .to_str()
            .unwrap()
    );
    // 预留不建目录、不起 worker，时间戳只采样一次。
    assert!(!harness.root.join(sandbox_id).exists());
    assert_eq!(harness.launcher.starts(), 0);
    assert_eq!(harness.tick.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stopped_binding_is_rereserved_with_its_original_identity() {
    let harness = Harness::start(None);
    let sandbox_id = "sbx_98ee61ee1f5ab036cbad06a6d94928f1";
    let workspace = harness
        .root
        .join(sandbox_id)
        .join("workspace")
        .to_str()
        .unwrap()
        .to_owned();
    harness
        .bindings
        .record(
            "env-a",
            Binding {
                sandbox_id: sandbox_id.to_owned(),
                workspace_path: workspace.clone(),
                last_run_id: Some("run-7".to_owned()),
                last_used_at: "2026-11-01T01:02:03.456Z".to_owned(),
            },
        )
        .await
        .unwrap();

    let (status, _, body) = harness.get("/v1/sandboxes/env-a").await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["sandbox"]["state"], "stopped");
    assert_eq!(value["sandbox"]["runId"], "run-7");
    assert!(value["sandbox"]["mcpUrl"].is_null());

    let (status, _, body) = harness
        .post(r#"{"logicalEnvId":"env-a","lazy":true}"#)
        .await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["sandbox"]["state"], "reserved");
    assert!(value["sandbox"]["runId"].is_null());
    assert_eq!(value["sandbox"]["sandboxId"], sandbox_id);
    assert_eq!(value["sandbox"]["workspacePath"], workspace);
}

#[tokio::test]
async fn malformed_bodies_use_bun_messages() {
    let harness = Harness::start(None);
    let cases = [
        ("{not json", "request body must be JSON."),
        ("", "request body must be JSON."),
        ("[]", "request body must be a JSON object."),
        (r#"{"lazy":true}"#, "logicalEnvId must be a string."),
        (
            r#"{"logicalEnvId":7,"lazy":true}"#,
            "logicalEnvId must be a string.",
        ),
        (
            r#"{"logicalEnvId":"env-a","lazy":"yes"}"#,
            "lazy must be a boolean.",
        ),
    ];
    for (body, message) in cases {
        let (status, headers, response) = harness.post(body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_json_headers(&headers);
        assert_eq!(
            error_of(&response),
            ("invalid_request".to_owned(), message.to_owned()),
            "{body}"
        );
    }
}

#[tokio::test]
async fn invalid_logical_env_id_is_rejected_before_reserve() {
    let harness = Harness::start(None);
    for body in [
        r#"{"logicalEnvId":"-leading","lazy":true}"#,
        r#"{"logicalEnvId":"","lazy":true}"#,
        r#"{"logicalEnvId":"a/b","lazy":true}"#,
    ] {
        let (status, _, response) = harness.post(body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            error_of(&response),
            (
                "invalid_logical_env_id".to_owned(),
                "logicalEnvId must match [A-Za-z0-9][A-Za-z0-9._-]{0,127}.".to_owned()
            )
        );
    }
    // 128 字节上限。
    let longest = format!(r#"{{"logicalEnvId":"{}","lazy":true}}"#, "a".repeat(128));
    let (status, _, _) = harness.post(&longest).await;
    assert_eq!(status, StatusCode::OK);
    let too_long = format!(r#"{{"logicalEnvId":"{}","lazy":true}}"#, "a".repeat(129));
    let (status, _, _) = harness.post(&too_long).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn vault_environment_ids_are_refused_on_the_tcp_surface() {
    let harness = Harness::start(None);
    let (status, _, body) = harness
        .post(r#"{"logicalEnvId":"env_vlt_abc","lazy":true}"#)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        error_of(&body),
        (
            "vault_route_unavailable".to_owned(),
            "vault environments are only reachable over the private vault socket.".to_owned()
        )
    );

    let (status, _, body) = harness.get("/v1/sandboxes/env_vlt_abc").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_of(&body).0, "vault_route_unavailable");
}

#[tokio::test]
async fn unknown_sandbox_and_route_have_fixed_messages() {
    let harness = Harness::start(None);
    let (status, _, body) = harness.get("/v1/sandboxes/env-missing").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        error_of(&body),
        (
            "sandbox_not_found".to_owned(),
            "sandbox is not running.".to_owned()
        )
    );

    // S4：`/v1/sandboxes/{id}/files` 已注册，未知 id 走文件桥的 404。
    let (status, headers, body) = harness.get("/v1/sandboxes/env-a/files").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_json_headers(&headers);
    assert_eq!(
        error_of(&body),
        (
            "sandbox_not_found".to_owned(),
            "sandbox is not running.".to_owned()
        )
    );

    let (status, headers, body) = harness.get("/v1/sandboxes/env-a/unknown").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_json_headers(&headers);
    assert_eq!(
        error_of(&body),
        ("not_found".to_owned(), "route not found.".to_owned())
    );
}

#[tokio::test]
async fn method_mismatches_carry_allow() {
    let harness = Harness::start(None);
    let (status, headers, body) = harness.get("/v1/sandboxes").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "POST");
    assert_json_headers(&headers);
    assert_eq!(error_of(&body).0, "method_not_allowed");

    let (status, headers, _) = harness
        .send(request(Method::PUT, "/v1/sandboxes/env-a", None))
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET, DELETE");

    let (status, headers, _) = harness
        .send(request(Method::HEAD, "/v1/sandboxes/env-a", None))
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "GET, DELETE");

    // S3：`/sandboxes/{id}/mcp` 已注册；未知 id 走 `routeMcp` 的 404。
    let (status, _, body) = harness
        .send(request(Method::GET, "/sandboxes/env-a/mcp", None))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_of(&body).0, "sandbox_not_found");

    let (status, headers, body) = harness
        .send(request(Method::PUT, "/sandboxes/env-a/mcp", None))
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "POST, GET, DELETE");
    assert_json_headers(&headers);
    assert_eq!(error_of(&body).0, "method_not_allowed");
}

#[tokio::test]
async fn percent_decoding_failures_use_the_bun_message() {
    let harness = Harness::start(None);
    let (status, _, body) = harness.get("/v1/sandboxes/%zz").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        error_of(&body),
        (
            "invalid_request".to_owned(),
            "logicalEnvId is not valid URL encoding.".to_owned()
        )
    );
    // `%2F` 解码成路径分隔符后由 id 规则拒绝。
    let (status, _, body) = harness.get("/v1/sandboxes/a%2Fb").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&body).0, "invalid_logical_env_id");
}

#[tokio::test]
async fn bearer_gate_covers_v1_and_sandboxes_prefixes() {
    let harness = Harness::start(Some("s3cret"));
    let body = r#"{"logicalEnvId":"env-a","lazy":true}"#;
    let (status, headers, response) = harness.post(body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_json_headers(&headers);
    assert_eq!(
        error_of(&response),
        (
            "unauthorized".to_owned(),
            "missing or invalid bearer token.".to_owned()
        )
    );

    let wrong = Request::builder()
        .method(Method::POST)
        .uri("/v1/sandboxes")
        .header(header::HOST, HOST)
        .header(header::AUTHORIZATION, "Bearer nope")
        .body(Body::from(body))
        .unwrap();
    let (status, _, _) = harness.send(wrong).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 鉴权在路由之前：未知的受保护路径同样 401。
    let (status, _, _) = harness.get("/v1/unknown").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let correct = Request::builder()
        .method(Method::POST)
        .uri("/v1/sandboxes")
        .header(header::HOST, HOST)
        .header(header::AUTHORIZATION, "Bearer s3cret")
        .body(Body::from(body))
        .unwrap();
    let (status, _, _) = harness.send(correct).await;
    assert_eq!(status, StatusCode::OK);

    // `/healthz` 永远不鉴权。
    let (status, _, _) = harness.get("/healthz").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn non_lazy_post_starts_once_and_projects_ready() {
    let harness = Harness::start(None);
    let (status, headers, body) = harness.post(r#"{"logicalEnvId":"env-a"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_json_headers(&headers);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["sandbox"]["state"], "ready");
    let run_id = value["sandbox"]["runId"].as_str().unwrap();
    assert!(run_id.starts_with("run_"), "{run_id}");
    assert_eq!(value["sandbox"]["logicalEnvId"], "env-a");
    assert_eq!(
        value["sandbox"]["mcpUrl"],
        "http://127.0.0.1:8081/sandboxes/env-a/mcp"
    );
    assert!(value["sandbox"]["lastError"].is_null());
    assert!(value["sandbox"]["providerVersion"].is_null());
    let sandbox_id = value["sandbox"]["sandboxId"].as_str().unwrap();
    assert!(harness.root.join(sandbox_id).join("workspace").is_dir());
    assert_eq!(harness.launcher.starts(), 1);

    let (status, _, body) = harness.post(r#"{"logicalEnvId":"env-a"}"#).await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["sandbox"]["state"], "ready");
    assert_eq!(value["sandbox"]["runId"], run_id);
    assert_eq!(harness.launcher.starts(), 1);
}

#[tokio::test]
async fn non_lazy_start_failure_is_a_502_and_stays_failed() {
    let launcher = Arc::new(FakeLauncher::new());
    launcher.set_start(StartBehaviour::Fail(LaunchFailureCode::BackendExited));
    let harness = Harness::start_with_launcher(None, launcher);
    let (status, headers, body) = harness.post(r#"{"logicalEnvId":"env-a"}"#).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_json_headers(&headers);
    assert_eq!(
        error_of(&body),
        (
            "backend_exited".to_owned(),
            "fake backend exited".to_owned()
        )
    );
    let (status, _, body) = harness.get("/v1/sandboxes/env-a").await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["sandbox"]["state"], "failed");
    assert!(value["sandbox"]["runId"].is_null());
    assert_eq!(value["sandbox"]["lastError"]["code"], "backend_exited");
}

#[tokio::test]
async fn delete_closes_or_deletes_data_per_query() {
    let harness = Harness::start(None);

    // 只有预留：closed=false，绑定保留。
    harness
        .post(r#"{"logicalEnvId":"env-a","lazy":true}"#)
        .await;
    let (status, headers, body) = harness.delete("/v1/sandboxes/env-a").await;
    assert_eq!(status, StatusCode::OK);
    assert_json_headers(&headers);
    assert_eq!(
        body,
        r#"{"logicalEnvId":"env-a","closed":false,"deletedData":false}"#
    );
    let binding = harness.bindings.get("env-a").await.unwrap();
    assert!(binding.last_run_id.is_none());

    // 运行中 + deleteData=true：目录与绑定一起消失。
    let (_, _, body) = harness.post(r#"{"logicalEnvId":"env-b"}"#).await;
    let value: Value = serde_json::from_str(&body).unwrap();
    let sandbox_id = value["sandbox"]["sandboxId"].as_str().unwrap().to_owned();
    let workspace = harness.root.join(&sandbox_id).join("workspace");
    assert!(workspace.is_dir());
    let (status, _, body) = harness.delete("/v1/sandboxes/env-b?deleteData=true").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        r#"{"logicalEnvId":"env-b","closed":true,"deletedData":true}"#
    );
    assert!(!workspace.exists());
    assert!(harness.bindings.get("env-b").await.is_none());
    let (status, _, body) = harness.get("/v1/sandboxes/env-b").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_of(&body).0, "sandbox_not_found");

    // 运行中 + deleteData=false：保留目录，投影 stopped。
    let (_, _, body) = harness.post(r#"{"logicalEnvId":"env-c"}"#).await;
    let value: Value = serde_json::from_str(&body).unwrap();
    let run_id = value["sandbox"]["runId"].as_str().unwrap().to_owned();
    let sandbox_id = value["sandbox"]["sandboxId"].as_str().unwrap().to_owned();
    let workspace = harness.root.join(&sandbox_id).join("workspace");
    let (status, _, body) = harness.delete("/v1/sandboxes/env-c?deleteData=false").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        r#"{"logicalEnvId":"env-c","closed":true,"deletedData":false}"#
    );
    assert!(workspace.is_dir());
    let (_, _, body) = harness.get("/v1/sandboxes/env-c").await;
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["sandbox"]["state"], "stopped");
    assert_eq!(value["sandbox"]["runId"], run_id);
    assert!(value["sandbox"]["mcpUrl"].is_null());
}

#[tokio::test]
async fn delete_validates_query_encoding_and_identity() {
    let harness = Harness::start(None);
    let (status, _, body) = harness.delete("/v1/sandboxes/env-a?deleteData=maybe").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        error_of(&body),
        (
            "invalid_request".to_owned(),
            "deleteData must be true or false.".to_owned()
        )
    );

    let (status, _, body) = harness.delete("/v1/sandboxes/env-missing").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        error_of(&body),
        (
            "sandbox_not_found".to_owned(),
            "sandbox is not running.".to_owned()
        )
    );

    let (status, _, body) = harness.delete("/v1/sandboxes/%zz").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&body).0, "invalid_request");

    let (status, _, body) = harness.delete("/v1/sandboxes/a%2Fb").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&body).0, "invalid_logical_env_id");

    let (status, _, body) = harness.delete("/v1/sandboxes/env_vlt_abc").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_of(&body).0, "vault_route_unavailable");
}

#[tokio::test]
async fn delete_reports_stop_incomplete_without_restarting() {
    let launcher = Arc::new(FakeLauncher::new());
    launcher.set_stop(StopBehaviour::Unconfirmed);
    let harness = Harness::start_with_launcher(None, launcher.clone());
    harness.post(r#"{"logicalEnvId":"env-a"}"#).await;

    let (status, _, body) = harness.delete("/v1/sandboxes/env-a").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let (code, message) = error_of(&body);
    assert_eq!(code, "stop_incomplete");
    assert!(message.contains("not confirmed"));
    let (status, _, body) = harness.get("/v1/sandboxes/env-a").await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["sandbox"]["state"], "failed");
    assert_eq!(value["sandbox"]["lastError"]["code"], "stop_incomplete");

    // 不自动重启：再 POST 非 lazy 仍失败，启动次数保持 1。
    let (status, _, body) = harness.post(r#"{"logicalEnvId":"env-a"}"#).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error_of(&body).0, "stop_incomplete");
    assert_eq!(launcher.starts(), 1);
}

#[tokio::test]
async fn origin_falls_back_to_the_bound_address_without_a_host_header() {
    let harness = Harness::start(None);
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/sandboxes")
        .body(Body::from(r#"{"logicalEnvId":"env-a","lazy":true}"#))
        .unwrap();
    let response = harness.app.clone().oneshot(request).await.unwrap();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        value["sandbox"]["mcpUrl"],
        format!("http://{HOST}/sandboxes/env-a/mcp")
    );
}
