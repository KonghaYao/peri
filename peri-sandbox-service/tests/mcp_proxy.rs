//! S3 端到端：线路代理、冷态、订阅与占用释放。
//!
//! 全部使用临时 root 与真实 `mcp-start` worker（`CARGO_BIN_EXE_peri-sandbox`），
//! 不监听公网端口，也不依赖外部网络。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body, BodyDataStream, Bytes};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use futures::StreamExt;
use peri_sandbox::admin::{router, AdminState};
use peri_sandbox::bindings::BindingsStore;
use peri_sandbox::lifecycle::worker::{
    ProcessLauncher, Worker, WorkerFuture, WorkerLauncher, WorkerSpec, WorkerStopError,
};
use peri_sandbox::lifecycle::{Manager, ManagerConfig};
use peri_sandbox::mcp::cold::ColdSnapshot;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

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

fn worker_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_peri-sandbox"))
}

async fn fixture(idle_ms: u64, cold: ColdSnapshot) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    std::fs::create_dir_all(&root).unwrap();
    let bindings = Arc::new(BindingsStore::load(&root).unwrap());
    let launcher = Arc::new(ProcessLauncher::direct_with_executable(
        worker_binary(),
        Duration::from_secs(45),
        Duration::from_secs(15),
    ));
    let manager = Manager::new(ManagerConfig {
        root: root.clone(),
        bindings,
        idle_ms,
        launcher: launcher as Arc<dyn WorkerLauncher>,
    })
    .unwrap();
    let router = router(AdminState::with_cold_snapshot(
        Arc::new(manager.clone()),
        None,
        "127.0.0.1:8081".to_owned(),
        Arc::new(cold),
    ));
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
    extra: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Bytes) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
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
    for (name, value) in extra {
        builder = builder.header(*name, *value);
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

async fn reserve(fixture: &Fixture, id: &str) {
    let (status, _, body) = send(
        &fixture.router,
        Method::POST,
        "/v1/sandboxes",
        Some(json!({"logicalEnvId": id, "lazy": true})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
}

#[tokio::test]
async fn cold_discovery_does_not_start_the_sandbox() {
    let binary = worker_binary();
    let launcher = ProcessLauncher::direct_with_executable(
        binary,
        Duration::from_secs(45),
        Duration::from_secs(15),
    );
    let cold_workspace = tempfile::tempdir().unwrap();
    let cold = ColdSnapshot::load(&launcher, cold_workspace.path().to_path_buf())
        .await
        .expect("冷态快照必须可加载");
    assert!(cold.tool_names().contains(&"Read"));
    assert!(cold.tool_names().contains(&"Bash"));

    let fixture = fixture(0, cold).await;
    reserve(&fixture, "env-cold").await;
    let sandbox_id = peri_sandbox::derive_sandbox_id("env-cold");
    let workspace = fixture.root.join(&sandbox_id).join("workspace");
    assert!(!workspace.exists(), "预留不得创建目录");

    let (status, headers, body) = send(
        &fixture.router,
        Method::POST,
        "/sandboxes/env-cold/mcp",
        Some(jsonrpc(
            json!(1),
            "initialize",
            json!({
                "protocolVersion": "2026-07-28",
                "capabilities": {},
                "clientInfo": {"name": "s3-test", "version": "1"}
            }),
        )),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("mcp-protocol-version").unwrap(), "2026-07-28");
    let response = response_message(&body, &json!(1));
    assert_eq!(response["result"]["protocolVersion"], "2026-07-28");
    assert_eq!(
        response["result"]["capabilities"]["tools"]["listChanged"],
        false
    );

    let (status, _, body) = send(
        &fixture.router,
        Method::POST,
        "/sandboxes/env-cold/mcp",
        Some(jsonrpc(json!(2), "tools/list", json!({}))),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let response = response_message(&body, &json!(2));
    let tools = response["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "Read"));
    assert!(!fixture.manager.is_running("env-cold").await);
    assert!(!workspace.exists(), "冷态 discovery 不得创建 workspace");

    let (status, headers, _) = send(
        &fixture.router,
        Method::GET,
        "/sandboxes/env-cold/mcp",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "POST");
    let (status, _, body) = send(
        &fixture.router,
        Method::GET,
        "/sandboxes/env-cold/mcp",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(String::from_utf8_lossy(&body).contains("sandbox_cold"));

    let (status, headers, _) = send(
        &fixture.router,
        Method::PUT,
        "/sandboxes/env-cold/mcp",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers.get(header::ALLOW).unwrap(), "POST, GET, DELETE");

    let (status, _, body) = send(
        &fixture.router,
        Method::POST,
        "/sandboxes/missing/mcp",
        Some(jsonrpc(
            json!(3),
            "tools/call",
            with_meta(json!({"name": "Read", "arguments": {}})),
        )),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(String::from_utf8_lossy(&body).contains("sandbox_not_found"));
}

#[tokio::test]
async fn first_tool_call_starts_worker_and_forwards_tools() {
    let fixture = fixture(0, ColdSnapshot::empty()).await;
    reserve(&fixture, "env-run").await;
    let sandbox_id = peri_sandbox::derive_sandbox_id("env-run");
    let workspace = fixture.root.join(&sandbox_id).join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let file = workspace.join("hello.txt");
    std::fs::write(&file, "hello from the sandbox\n").unwrap();

    let (status, headers, body) = send(
        &fixture.router,
        Method::POST,
        "/sandboxes/env-run/mcp",
        Some(jsonrpc(
            json!(7),
            "tools/call",
            with_meta(json!({
                "name": "Read",
                "arguments": { "file_path": file.to_string_lossy() }
            })),
        )),
        &[("authorization", "Bearer outer-swarm-token")],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert!(headers.get(header::CONTENT_TYPE).is_some());
    let response = response_message(&body, &json!(7));
    let text = response["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("hello from the sandbox"), "{text}");
    assert!(fixture.manager.is_running("env-run").await);
    assert!(fixture
        .manager
        .provider_version("env-run")
        .is_some_and(|version| !version.is_empty()));

    let (status, _, body) = send(
        &fixture.router,
        Method::POST,
        "/sandboxes/env-run/mcp",
        Some(jsonrpc(json!(8), "tools/list", with_meta(json!({})))),
        &[],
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
        "/sandboxes/env-run/mcp",
        Some(jsonrpc(
            json!(9),
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "s3-test", "version": "1"}
            }),
        )),
        &[("mcp-protocol-version", "2026-07-28")],
    )
    .await;
    if status == StatusCode::OK {
        let response = response_message(&body, &json!(9));
        assert_eq!(response["result"]["protocolVersion"], "2026-07-28");
    } else {
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    let (status, _, body) = send(
        &fixture.router,
        Method::GET,
        "/v1/sandboxes/env-run",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        serde_json::from_slice::<Value>(&body).unwrap()["sandbox"]["providerVersion"]
            .as_str()
            .is_some_and(|version| !version.is_empty())
    );

    let (status, _, _) = send(
        &fixture.router,
        Method::DELETE,
        "/v1/sandboxes/env-run",
        None,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn listen_streams_ack_complete_and_blocks_idle() {
    let fixture = fixture(1_000, ColdSnapshot::empty()).await;
    reserve(&fixture, "env-listen").await;
    let ensure = fixture.manager.ensure("env-listen").await.unwrap();
    assert_eq!(ensure.state, peri_sandbox::SandboxState::Ready);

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
                .uri("/sandboxes/env-listen/mcp")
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
    assert!(ack["params"]["notifications"].is_object());

    // 流式 listen 持有在途 pin：越过 idle 阈值也不得回收。
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let sweep = fixture.manager.sweep_idle().await;
    assert!(sweep.reclaimed.is_empty(), "listen 期间不得回收");
    assert!(sweep.in_flight.contains(&"env-listen".to_owned()));

    // 断开客户端后占用释放；下一轮扫描回收。
    drop(reader);
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let sweep = fixture.manager.sweep_idle().await;
    assert!(
        sweep.reclaimed.contains(&"env-listen".to_owned()),
        "断连后应可回收: {sweep:?}"
    );
    assert!(!fixture.manager.is_running("env-listen").await);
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
async fn running_without_inner_service_maps_to_502() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    std::fs::create_dir_all(&root).unwrap();
    let manager = Manager::new(ManagerConfig {
        root: root.clone(),
        bindings: Arc::new(BindingsStore::load(&root).unwrap()),
        idle_ms: 0,
        launcher: Arc::new(NoMcpLauncher),
    })
    .unwrap();
    let router = router(AdminState::new(
        Arc::new(manager),
        None,
        "127.0.0.1:8081".to_owned(),
    ));
    let (status, _, _) = send(
        &router,
        Method::POST,
        "/v1/sandboxes",
        Some(json!({"logicalEnvId": "env-no-mcp", "lazy": true})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(
        &router,
        Method::POST,
        "/sandboxes/env-no-mcp/mcp",
        Some(jsonrpc(
            json!(1),
            "tools/call",
            with_meta(json!({"name": "Read", "arguments": {}})),
        )),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(String::from_utf8_lossy(&body).contains("mcp_unavailable"));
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
