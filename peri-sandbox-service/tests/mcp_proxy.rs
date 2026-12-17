//! Native Sandbox v1 MCP forwarding, subscriptions, and activity guards.
//!
//! Real workers use the peri-sandbox binary and stdio. Tests do not open a
//! public listener or require external network access.

#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body, BodyDataStream, Bytes};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use futures::StreamExt;
use peri_sandbox::auth::ExpectedToken;
use peri_sandbox::derive_sandbox_id;
use peri_sandbox::lifecycle::worker::{
    ProcessLauncher, Worker, WorkerFuture, WorkerLauncher, WorkerSpec, WorkerStopError,
};
use peri_sandbox::lifecycle::Manager;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "sandbox-test-token";

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "s3-test", "version": "1" },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

struct Fixture {
    _directory: TempDir,
    root: PathBuf,
    manager: Manager,
    router: Router,
}

async fn fixture(idle_ms: u64) -> Fixture {
    fixture_with_launcher(
        idle_ms,
        Arc::new(ProcessLauncher::direct_with_executable(
            PathBuf::from(env!("CARGO_BIN_EXE_peri-sandbox")),
            Duration::from_secs(45),
            Duration::from_secs(15),
        )),
    )
    .await
}

async fn fixture_with_launcher(idle_ms: u64, launcher: Arc<dyn WorkerLauncher>) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    std::fs::create_dir_all(&root).unwrap();
    let (router, manager) = peri_sandbox::v1::app(
        root.clone(),
        idle_ms,
        launcher,
        true,
        Some(ExpectedToken::new(TOKEN).unwrap()),
        "http://127.0.0.1:8081".to_owned(),
    )
    .await
    .unwrap();
    Fixture {
        _directory: directory,
        root,
        manager,
        router,
    }
}

async fn send(
    router: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Bytes) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28");
    // SEP-2243：2026-07-28 的 stateless 请求要求 Mcp-Method / Mcp-Name。
    if let Some(body) = &body {
        if let Some(method) = body.get("method").and_then(Value::as_str) {
            builder = builder.header("mcp-method", method);
        }
        if let Some(name) = body.pointer("/params/name").and_then(Value::as_str) {
            builder = builder.header("mcp-name", name);
        }
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let response = router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap();
    (status, headers, bytes)
}

fn jsonrpc(id: Value, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn with_meta(mut params: Value) -> Value {
    params
        .as_object_mut()
        .unwrap()
        .insert("_meta".to_owned(), meta());
    params
}

fn response_message(body: &[u8], id: &Value) -> Value {
    let text = String::from_utf8_lossy(body);
    if let Ok(value) = serde_json::from_str::<Value>(&text) {
        if value.get("id") == Some(id) || value.get("result").is_some() {
            return value;
        }
    }
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if value.get("id") == Some(id) {
            return value;
        }
    }
    panic!("no JSON-RPC response for {id} in body: {text}");
}

fn sandbox_path(id: &str) -> String {
    format!("/v1/sandboxes/{id}")
}

async fn reserve(fixture: &Fixture, path: &str) {
    let (status, _, body) = send(
        &fixture.router,
        Method::PUT,
        path,
        Some(json!({"profile": "default"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
}

async fn start(fixture: &Fixture, path: &str) -> Value {
    let (status, _, body) = send(
        &fixture.router,
        Method::POST,
        &format!("{path}/start"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let view: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["state"], "ready");
    view
}

#[derive(Debug)]
struct CountingLauncher {
    launcher: ProcessLauncher,
    starts: std::sync::atomic::AtomicUsize,
}

impl WorkerLauncher for CountingLauncher {
    fn start(
        &self,
        spec: WorkerSpec,
    ) -> WorkerFuture<'_, Result<Arc<dyn Worker>, peri_sandbox::lifecycle::worker::LaunchError>>
    {
        self.starts
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.launcher.start(spec)
    }
}

/// [回归测试] 登记不启动 worker；并发首个 MCP 请求以前会直接返回 not-ready。
#[tokio::test]
async fn concurrent_first_mcp_requests_start_only_one_worker() {
    use std::sync::atomic::Ordering;

    let launcher = Arc::new(CountingLauncher {
        launcher: ProcessLauncher::direct_with_executable(
            PathBuf::from(env!("CARGO_BIN_EXE_peri-sandbox")),
            Duration::from_secs(45),
            Duration::from_secs(15),
        ),
        starts: Default::default(),
    });
    let fixture = fixture_with_launcher(0, launcher.clone()).await;
    let sandbox_id = derive_sandbox_id("env-run");
    let path = sandbox_path(&sandbox_id);
    let mcp = format!("{path}/mcp");
    reserve(&fixture, &path).await;
    assert_eq!(launcher.starts.load(Ordering::SeqCst), 0);
    assert!(!fixture.manager.is_running(&sandbox_id).await);

    let list = |id| {
        send(
            &fixture.router,
            Method::POST,
            &mcp,
            Some(jsonrpc(json!(id), "tools/list", with_meta(json!({})))),
        )
    };
    let (first, second) = tokio::join!(list(5), list(6));
    for (id, (status, _, body)) in [(5, first), (6, second)] {
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert!(response_message(&body, &json!(id))["result"]["tools"].is_array());
    }
    assert_eq!(launcher.starts.load(Ordering::SeqCst), 1);
    assert!(fixture.manager.is_running(&sandbox_id).await);
    let workspace = fixture.root.join(&sandbox_id).join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let file = workspace.join("hello.txt");
    std::fs::write(&file, "hello from the sandbox\n").unwrap();

    let (status, headers, body) = send(
        &fixture.router,
        Method::POST,
        &mcp,
        Some(jsonrpc(
            json!(7),
            "tools/call",
            with_meta(json!({
                "name": "Read",
                "arguments": { "file_path": file.to_string_lossy() }
            })),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert!(headers.get(header::CONTENT_TYPE).is_some());
    let response = response_message(&body, &json!(7));
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("hello from the sandbox"), "{text}");
    assert!(fixture.manager.is_running(&sandbox_id).await);

    let (status, _, body) = send(
        &fixture.router,
        Method::POST,
        &mcp,
        Some(jsonrpc(json!(8), "tools/list", with_meta(json!({})))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let response = response_message(&body, &json!(8));
    assert!(response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "Bash"));

    // 内层协议固定 2026-07-28：请求旧版本不会得到旧版本应答。
    let (status, _, body) = send(
        &fixture.router,
        Method::POST,
        &mcp,
        Some(jsonrpc(
            json!(9),
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "s3-test", "version": "1"}
            }),
        )),
    )
    .await;
    if status == StatusCode::OK {
        let response = response_message(&body, &json!(9));
        assert_eq!(response["result"]["protocolVersion"], "2026-07-28");
    } else {
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    let (status, _, _) = send(&fixture.router, Method::POST, &format!("{path}/stop"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = send(&fixture.router, Method::DELETE, &path, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn listen_ack_stream_pins_worker_until_disconnect() {
    let fixture = fixture(1_000).await;
    let sandbox_id = derive_sandbox_id("env-listen");
    let path = sandbox_path(&sandbox_id);
    reserve(&fixture, &path).await;
    start(&fixture, &path).await;

    let listen = jsonrpc(
        json!("listen-1"),
        "subscriptions/listen",
        json!({
            "notifications": {},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }),
    );
    let response = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{path}/mcp"))
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream")
                .header("mcp-protocol-version", "2026-07-28")
                .body(Body::from(listen.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    let stream = response.into_body().into_data_stream();
    let mut reader = SseReader::new(stream);
    let ack = reader.next().await.expect("ACK 必须到达");
    assert_eq!(ack["method"], "notifications/subscriptions/acknowledged");
    assert_eq!(
        ack["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"],
        "listen-1"
    );
    assert_eq!(ack["params"]["notifications"], json!({}));

    // 流式 listen 持有在途 pin：越过 idle 阈值也不得回收。
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let sweep = fixture.manager.sweep_idle().await;
    assert!(sweep.reclaimed.is_empty(), "listen 期间不得回收");
    assert!(sweep.in_flight.contains(&sandbox_id));

    // 断开客户端后占用释放；下一轮扫描回收。
    drop(reader);
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let sweep = fixture.manager.sweep_idle().await;
    assert!(
        sweep.reclaimed.contains(&sandbox_id),
        "断连后应可回收: {sweep:?}"
    );
    assert!(!fixture.manager.is_running(&sandbox_id).await);
}

#[derive(Debug)]
struct NoMcpLauncher;

#[derive(Debug)]
struct NoMcpWorker;

impl Worker for NoMcpWorker {
    fn stop(&self) -> WorkerFuture<'_, Result<(), WorkerStopError>> {
        Box::pin(async { Ok(()) })
    }
}

impl WorkerLauncher for NoMcpLauncher {
    fn start(
        &self,
        _spec: WorkerSpec,
    ) -> WorkerFuture<'_, Result<Arc<dyn Worker>, peri_sandbox::lifecycle::worker::LaunchError>>
    {
        Box::pin(async { Ok(Arc::new(NoMcpWorker) as Arc<dyn Worker>) })
    }
}

#[tokio::test]
async fn running_without_inner_service_is_not_mcp_ready() {
    let fixture = fixture_with_launcher(0, Arc::new(NoMcpLauncher)).await;
    let id = derive_sandbox_id("env-no-mcp");
    let path = sandbox_path(&id);
    reserve(&fixture, &path).await;
    fixture.manager.ensure(&id).await.unwrap();
    assert!(fixture.manager.is_running(&id).await);

    let (status, _, body) = send(
        &fixture.router,
        Method::POST,
        &format!("{path}/mcp"),
        Some(jsonrpc(
            json!(1),
            "tools/call",
            with_meta(json!({"name": "Read", "arguments": {}})),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let problem: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        problem["type"],
        "urn:peri:sandbox:problem:sandbox-not-ready"
    );
}

struct SseReader {
    stream: BodyDataStream,
    buffer: String,
}

impl SseReader {
    fn new(stream: BodyDataStream) -> Self {
        Self {
            stream,
            buffer: String::new(),
        }
    }

    async fn next(&mut self) -> Option<Value> {
        loop {
            if let Some(index) = self.buffer.find("\n\n") {
                let event: String = self.buffer.drain(..index + 2).collect();
                for line in event.lines() {
                    if let Some(data) = line.strip_prefix("data: ") {
                        if let Ok(value) = serde_json::from_str::<Value>(data) {
                            return Some(value);
                        }
                    }
                }
                continue;
            }
            let chunk = tokio::time::timeout(Duration::from_secs(5), self.stream.next())
                .await
                .ok()?
                .and_then(Result::ok)?;
            self.buffer.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
}
