//! `swarm_artifacts` 内建 MCP 注入的端到端验证。
//!
//! 通过真实 HTTP 路由、[`AcpSwarmService`]、进程内 ACP 宿主和监听在
//! loopback 上的内部 artifact MCP 路由，证明：
//! - 配置 artifacts、internal base URL 与签名 key 时，`session/new` 注入
//!   `swarm_artifacts`，模型可直接调用 `upload_artifact`，产物经 REST 可见；
//! - 宿主替换后的 `session/resume` 重新注入并重签 token；
//! - 未配置 artifacts 时不注入任何 artifact server。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use peri_swarm::artifacts::mcp::{ROUTE_PATH, SERVER_CONFIG_NAME, TOOL_NAME};
use peri_swarm::artifacts::{
    ArtifactBlobStore, ArtifactMcpKey, ArtifactOptions, ArtifactService, OpenDalBlobs,
};
use peri_swarm::config::{ArtifactsBackend, ArtifactsConfig, FsArtifactsConfig};
use peri_swarm::domain::LogicalId;

use super::*;

// ── internal route spy ──────────────────────────────────────────────────────

/// 记录每个到达内部 artifact MCP 路由的 `Authorization` 值，用来核对注入的
/// 是哪个 per-session token，以及 `session/resume` 是否重签。
#[derive(Default)]
struct InternalAuthSpy {
    authorizations: Mutex<Vec<String>>,
}

impl InternalAuthSpy {
    fn headers(&self) -> Vec<String> {
        self.authorizations.lock().clone()
    }
}

async fn record_internal_authorization(
    State(spy): State<Arc<InternalAuthSpy>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if request.uri().path() == ROUTE_PATH {
        if let Some(value) = request.headers().get(header::AUTHORIZATION) {
            spy.authorizations
                .lock()
                .push(value.to_str().unwrap_or_default().to_owned());
        }
    }
    next.run(request).await
}

fn bearer_token(header: &str) -> &str {
    header
        .strip_prefix("Bearer ")
        .unwrap_or_else(|| panic!("unexpected Authorization header: expected `Bearer ` prefix"))
}

fn assert_valid_tokens(key: &ArtifactMcpKey, headers: &[String], logical_id: &str) {
    assert!(
        !headers.is_empty(),
        "expected at least one authenticated request on {ROUTE_PATH}"
    );
    for header in headers {
        let token = bearer_token(header);
        assert!(
            token != TOKEN,
            "the deployment bearer must never be sent as an artifact token"
        );
        let claims = key.verify(token).expect("minted artifact token verifies");
        assert_eq!(claims.logical_id.as_str(), logical_id);
    }
}

// ── scripted model fixture ──────────────────────────────────────────────────

/// 每个宿主轮次的首次 `/chat/completions` 请求消费队列中的一个 tool call；
/// 工具结果回传后的收尾请求返回 `stop`；会话标题与下一步输入预测等内部请求
/// 不消费队列。用于在 `session/new` 与 `session/resume` 两个宿主代次上各触发
/// 一次真实 `upload_artifact` 调用。
#[derive(Default)]
struct ScriptModel {
    requests: Mutex<Vec<Value>>,
    calls: Mutex<VecDeque<(String, Value)>>,
}

impl ScriptModel {
    fn request_count(&self) -> usize {
        self.requests.lock().len()
    }

    fn first_request_tool_names(&self) -> Vec<String> {
        let requests = self.requests.lock();
        let Some(body) = requests.first() else {
            return Vec::new();
        };
        body.get("tools")
            .and_then(Value::as_array)
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn tool_results(&self) -> Vec<String> {
        let mut results = Vec::new();
        for body in self.requests.lock().iter() {
            let Some(messages) = body.get("messages").and_then(Value::as_array) else {
                continue;
            };
            for message in messages {
                if message["role"] == "tool" {
                    results.push(message["content"].as_str().unwrap_or_default().to_owned());
                }
            }
        }
        results
    }
}

/// 是否为一次需要模型作答的会话请求。内部辅助请求（会话标题、下一步输入预测）
/// 不带 `tools`，不能消费脚本队列，也不能算作宿主轮次。
fn has_tool_surface(request: &Value) -> bool {
    request
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
}

/// 本轮上一个回复仍是工具调用、且工具结果已送回模型：此时应结束本轮而不是再
/// 消费下一个脚本化工具调用。多轮历史的末条消息是新的用户输入，不是 `tool`。
fn follows_tool_result(request: &Value) -> bool {
    request
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
        .is_some_and(|message| message["role"] == "tool")
}

async fn stub_script_chat(State(model): State<Arc<ScriptModel>>, body: Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !has_tool_surface(&request) {
        return sse_frames(&[stop_frame()]);
    }
    let next = if follows_tool_result(&request) {
        None
    } else {
        model.calls.lock().pop_front()
    };
    model.requests.lock().push(request);
    match next {
        Some((name, arguments)) => {
            // 工具调用 ID 在同一会话历史中必须唯一，否则后续请求会被模型
            // 客户端以重复 tool call ID 拒绝。
            static NEXT_TOOL_CALL: AtomicU64 = AtomicU64::new(1);
            let call_id = format!(
                "call_artifact_upload_{}",
                NEXT_TOOL_CALL.fetch_add(1, Ordering::Relaxed)
            );
            sse_frames(&[
                tool_call_frame(&call_id, &name, arguments),
                json!({
                    "id": "chatcmpl-artifact-script",
                    "object": "chat.completion.chunk",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }],
                }),
            ])
        }
        None => sse_frames(&[stop_frame()]),
    }
}

async fn start_script_model(calls: Vec<(&str, Value)>) -> (String, Arc<ScriptModel>) {
    let model = Arc::new(ScriptModel {
        calls: Mutex::new(
            calls
                .into_iter()
                .map(|(name, arguments)| (name.to_owned(), arguments))
                .collect(),
        ),
        ..ScriptModel::default()
    });
    let router = Router::new()
        .fallback(axum::routing::any(stub_script_chat))
        .with_state(Arc::clone(&model));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind script model");
    let addr = listener.local_addr().expect("script model addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}/v1"), model)
}

async fn wait_for_script_requests(model: &ScriptModel, count: usize, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        if model.request_count() >= count {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

// ── artifacts-enabled harness ───────────────────────────────────────────────

/// 与 [`Harness`] 相同的服务装配，另外把 `ArtifactService` 同时接到 router、
/// `ActorServiceConfig` 的注入三元组，并把 router 监听在一个真实 loopback 端口，
/// 让 ACP 宿主的 MCP 客户端真正走 HTTP。
struct ArtifactsHarness {
    harness: Harness,
    key: ArtifactMcpKey,
    spy: Arc<InternalAuthSpy>,
    _blobs_root: tempfile::TempDir,
    _staging: tempfile::TempDir,
}

impl ArtifactsHarness {
    async fn new(store_path: std::path::PathBuf, model_url: &str) -> Self {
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
        let key = config.api_key.artifact_mcp_key();
        let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());

        let blobs_root = tempfile::tempdir().expect("blob root");
        let staging = tempfile::tempdir().expect("staging");
        let artifacts_config = ArtifactsConfig {
            backend: ArtifactsBackend::Fs(FsArtifactsConfig {
                root: blobs_root.path().to_path_buf(),
            }),
            staging_dir: staging.path().to_path_buf(),
            max_file_bytes: 1024 * 1024,
            read_concurrency: 4,
            io_timeout: Duration::from_secs(5),
        };
        let blobs = Arc::new(OpenDalBlobs::from_config(&artifacts_config).expect("blob backend"));
        let artifacts = Arc::new(ArtifactService::new(
            Arc::clone(&store),
            blobs as Arc<dyn ArtifactBlobStore>,
            ArtifactOptions::from_config(&artifacts_config),
        ));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind internal artifacts route");
        let addr = listener.local_addr().expect("internal route addr");
        let internal_base_url = format!("http://{addr}");

        let service = Arc::new(AcpSwarmService::new(
            Arc::clone(&store),
            ActorServiceConfig {
                settings_json: Some(settings_json(model_url)),
                session_store_path: Some(store_path),
                session_store: None,
                machine_id: None,
                workspace_root: None,
                model: None,
                channel_capacity: 256,
                sandbox: None,
                capability_profile: peri_swarm::actor::DeploymentCapabilityProfile::ClusterClosed,
                vaults: Default::default(),
                artifacts: Some(Arc::clone(&artifacts)),
                internal_base_url: Some(internal_base_url),
                artifact_mcp_key: Some(key.clone()),
            },
        ));
        let app_service: Arc<dyn SwarmService> = Arc::new(ProductionSwarmService::with_commands(
            Arc::clone(&store),
            None,
            Arc::clone(&service),
        ));
        let state =
            AppState::new(app_service, Arc::clone(&config)).with_artifacts(Arc::clone(&artifacts));
        let spy = Arc::new(InternalAuthSpy::default());
        let router = build_router(state).layer(axum::middleware::from_fn_with_state(
            Arc::clone(&spy),
            record_internal_authorization,
        ));
        let served = router.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, served).await;
        });

        Self {
            harness: Harness {
                router,
                workspace,
                service,
            },
            key,
            spy,
            _blobs_root: blobs_root,
            _staging: staging,
        }
    }

    async fn api_get(&self, uri: &str) -> (StatusCode, Vec<u8>) {
        let request = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("openai-beta", "agents=v1")
            .body(axum::body::Body::empty())
            .expect("request");
        let response = self
            .harness
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec();
        (status, bytes)
    }

    async fn artifacts(&self, logical_id: &str) -> Vec<Value> {
        let (status, body) = self
            .api_get(&format!("/v1/agents/sessions/{logical_id}/artifacts"))
            .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "artifact list failed: {}",
            String::from_utf8_lossy(&body)
        );
        let value: Value = serde_json::from_slice(&body).expect("artifact list json");
        value["data"].as_array().cloned().unwrap_or_default()
    }
}

async fn wait_for_artifact_count(
    harness: &ArtifactsHarness,
    logical_id: &str,
    count: usize,
    within: Duration,
) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let listed = harness.artifacts(logical_id).await;
        if listed.len() >= count || tokio::time::Instant::now() >= deadline {
            return listed;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_session_idle(
    harness: &ArtifactsHarness,
    logical_id: &str,
    within: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        let (status, body) = harness
            .api_get(&format!("/v1/agents/sessions/{logical_id}"))
            .await;
        if status == StatusCode::OK {
            let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            if value["state"] == json!("idle") {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

async fn wait_for_mcp_projection(service: &AcpSwarmService, logical_id: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let projection = match service.mcp_server_list(logical_id).await {
            Ok(projection) => projection,
            Err(error) => json!({ "error": error.to_string() }),
        };
        if projection["servers"].is_array() || tokio::time::Instant::now() >= deadline {
            return projection;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ── tests ───────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_new_injects_swarm_artifacts_and_uploads_through_the_internal_route() {
    clear_telemetry_env();
    let (model_url, model) =
        start_script_model(vec![(TOOL_NAME, json!({"path": "report.txt"}))]).await;
    let scratch = tempfile::tempdir().expect("tempdir");
    let h = ArtifactsHarness::new(store_path(&scratch), &model_url).await;
    let logical_id = "agent-artifacts-new";

    let (status, body) = h.harness.create_session(logical_id, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");

    let (ready, projection) =
        wait_for_mcp_ready(&h.harness.service, logical_id, SERVER_CONFIG_NAME).await;
    assert!(
        ready,
        "swarm_artifacts never became ready in mcp/list: {projection}"
    );
    let server = projection["servers"]
        .as_array()
        .expect("servers")
        .iter()
        .find(|server| server["name"] == SERVER_CONFIG_NAME)
        .expect("swarm_artifacts projection");
    assert_eq!(server["toolsCount"], json!(1), "{projection}");

    let content = b"artifact uploaded from a session/new host";
    std::fs::write(h.harness.workspace.path().join("report.txt"), content)
        .expect("write upload file");
    let (status, body) = h.harness.submit_turn(logical_id, "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");

    let listed = wait_for_artifact_count(&h, logical_id, 1, Duration::from_secs(30)).await;
    assert_eq!(
        listed.len(),
        1,
        "upload_artifact did not record an artifact: {listed:?}"
    );
    assert_eq!(listed[0]["object"], json!("agent.session.artifact"));
    assert_eq!(listed[0]["path"], json!("report.txt"));
    assert_eq!(listed[0]["size_bytes"], json!(content.len()));
    let artifact_id = listed[0]["id"].as_str().expect("artifact id");
    let (status, bytes) = h
        .api_get(&format!(
            "/v1/agents/sessions/{logical_id}/artifacts/{artifact_id}/content"
        ))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, content);

    assert!(
        wait_for_script_requests(&model, 2, Duration::from_secs(30)).await,
        "the scripted turn never reached its final model request"
    );
    let names = model.first_request_tool_names();
    assert!(
        names.iter().any(|name| name == TOOL_NAME),
        "the built-in system MCP tool must be exposed directly to the model; provider saw {names:?}"
    );
    assert!(
        !names.iter().any(|name| name.contains(SERVER_CONFIG_NAME)),
        "a system MCP direct tool must not register a prefixed alias; provider saw {names:?}"
    );

    let headers = h.spy.headers();
    assert_valid_tokens(&h.key, &headers, logical_id);
    assert!(
        headers.iter().all(|header| header == &headers[0]),
        "one host attach must use one minted token (observed {} requests)",
        headers.len()
    );
    let results = model.tool_results();
    assert!(
        results.iter().any(|result| result.contains("report.txt")),
        "the upload result must come back to the model: {results:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_resume_reinjects_swarm_artifacts_with_a_fresh_token() {
    clear_telemetry_env();
    let (model_url, model) = start_script_model(vec![
        (TOOL_NAME, json!({"path": "first.txt"})),
        (TOOL_NAME, json!({"path": "second.txt"})),
    ])
    .await;
    let scratch = tempfile::tempdir().expect("tempdir");
    let h = ArtifactsHarness::new(store_path(&scratch), &model_url).await;
    let logical_id = "agent-artifacts-resume";
    let id = LogicalId::parse(logical_id).expect("logical id");

    let (status, body) = h.harness.create_session(logical_id, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    let (ready, projection) =
        wait_for_mcp_ready(&h.harness.service, logical_id, SERVER_CONFIG_NAME).await;
    assert!(
        ready,
        "swarm_artifacts never became ready in mcp/list: {projection}"
    );

    let first_content = b"first session/new upload";
    std::fs::write(h.harness.workspace.path().join("first.txt"), first_content)
        .expect("write first file");
    let (status, body) = h.harness.submit_turn(logical_id, "first").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");
    let listed = wait_for_artifact_count(&h, logical_id, 1, Duration::from_secs(30)).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["path"], json!("first.txt"));
    assert!(
        wait_for_script_requests(&model, 2, Duration::from_secs(30)).await,
        "the first turn never reached its final model request"
    );
    assert!(
        wait_for_session_idle(&h, logical_id, Duration::from_secs(30)).await,
        "the first turn never returned to idle"
    );

    let first_headers = h.spy.headers();
    assert_valid_tokens(&h.key, &first_headers, logical_id);
    let first_token = bearer_token(&first_headers[0]).to_owned();
    assert!(
        first_headers
            .iter()
            .all(|header| bearer_token(header) == first_token),
        "one host attach must use one minted token (observed {} requests)",
        first_headers.len()
    );

    // Token 的 `iat` 只到秒；让时间前进一秒，才能用字符串区分“重签”与“复用”。
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let (status, updated) = h
        .harness
        .update_session(logical_id, json!({"agent": {"tools": []}}))
        .await;
    assert_eq!(status, StatusCode::OK, "update failed: {updated}");
    assert!(
        !h.harness.service.is_live(&id),
        "a host-changing session update must retire the old host"
    );

    let second_content = b"resumed session/resume upload";
    std::fs::write(
        h.harness.workspace.path().join("second.txt"),
        second_content,
    )
    .expect("write second file");
    let before_resume = h.spy.headers().len();
    let (status, body) = h.harness.submit_turn(logical_id, "second").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");

    let listed = wait_for_artifact_count(&h, logical_id, 2, Duration::from_secs(30)).await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    let second = listed
        .iter()
        .find(|artifact| artifact["path"] == json!("second.txt"))
        .unwrap_or_else(|| panic!("session/resume upload missing: {listed:?}"));
    assert_eq!(second["size_bytes"], json!(second_content.len()));
    assert!(
        wait_for_script_requests(&model, 4, Duration::from_secs(30)).await,
        "the resumed turn never reached its final model request"
    );

    let resumed_headers = h.spy.headers()[before_resume..].to_vec();
    assert_valid_tokens(&h.key, &resumed_headers, logical_id);
    let resumed_token = bearer_token(&resumed_headers[0]).to_owned();
    assert!(
        resumed_token != first_token,
        "session/resume must inject a freshly minted token"
    );
    assert!(
        resumed_headers
            .iter()
            .all(|header| bearer_token(header) == resumed_token),
        "the resumed host must use its new token for every internal request (observed {} requests)",
        resumed_headers.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_service_without_artifacts_never_injects_the_swarm_artifacts_server() {
    clear_telemetry_env();
    let (model_url, model) = start_script_model(vec![]).await;
    let scratch = tempfile::tempdir().expect("tempdir");
    let harness = Harness::with_model(store_path(&scratch), &model_url);
    let logical_id = "agent-artifacts-off";

    let (status, body) = harness.create_session(logical_id, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");

    let projection = wait_for_mcp_projection(&harness.service, logical_id).await;
    let servers = projection["servers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !servers
            .iter()
            .any(|server| server["name"] == SERVER_CONFIG_NAME),
        "artifacts are not configured, so nothing may be injected: {projection}"
    );

    let (status, body) = harness.submit_turn(logical_id, "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");
    assert!(
        wait_for_script_requests(&model, 1, Duration::from_secs(30)).await,
        "the provider never received the first turn"
    );
    let names = model.first_request_tool_names();
    assert!(
        !names
            .iter()
            .any(|name| name == TOOL_NAME || name.contains(SERVER_CONFIG_NAME)),
        "no artifact tool may exist without configuration; provider saw {names:?}"
    );
}
