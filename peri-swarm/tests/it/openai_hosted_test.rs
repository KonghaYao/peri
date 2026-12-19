//! S8a3a: `environment.type=openai_hosted` binds a native workspace.
//!
//! The native sandbox service is a local Axum fixture that implements exactly
//! the contract the actor consumes: deterministic `sbx_` registration (`PUT
//! /v1/sandboxes/{sandboxId}`) and the MCP endpoint the injected `workspace`
//! entry points at. The fake never launches a worker; the assertions cover
//! the reserve request, the `swarm_bindings` row, the injected
//! `session/new.mcpServers` entry (observed as the workspace MCP handshake),
//! caller MCP preservation, and the diagnostics for an unbound environment or a
//! missing service.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{header, Method, Request, StatusCode};
use axum::routing::put;
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

use crate::sandbox_stub::SandboxStub;
use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::sandbox::{SandboxClient, SandboxClientConfig};
use peri_swarm::service::{ProductionSwarmService, SwarmService};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};

const TOKEN: &str = "test-deployment-key";
const OUTER_TOKEN: &str = "outer-sandbox-token";
const UNREACHABLE_MODEL: &str = "http://127.0.0.1:9/v1";

// ── harness ─────────────────────────────────────────────────────────────────

fn settings_json(base_url: &str) -> String {
    json!({
        "config": {
            "active_alias": "sonnet",
            "providers": [{
                "id": "local-stub",
                "type": "openai",
                "apiKey": "test-key-not-a-credential",
                "baseUrl": base_url,
            }],
            "profiles": {
                "sonnet": { "provider": "local-stub", "model": "stub-model" }
            }
        }
    })
    .to_string()
}

fn clear_telemetry_env() {
    for key in [
        "LANGFUSE_PUBLIC_KEY",
        "LANGFUSE_SECRET_KEY",
        "LANGFUSE_HOST",
        "LANGFUSE_BASE_URL",
        "LANGFUSE_USER_ID",
        "LANGFUSE_TRACE_SAMPLING",
    ] {
        std::env::remove_var(key);
    }
}

struct Harness {
    router: Router,
    service: Arc<AcpSwarmService>,
    store: Arc<MemorySwarmStore>,
    workspace: tempfile::TempDir,
    _store_dir: tempfile::TempDir,
}

impl Harness {
    fn new(sandbox_url: Option<(&str, Option<&str>)>) -> Self {
        clear_telemetry_env();
        let workspace = tempfile::tempdir().expect("workspace");
        let store_dir = tempfile::tempdir().expect("store dir");
        let env = HashMap::from([
            (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
            (
                WORKSPACE_ROOT_ENV.to_owned(),
                workspace.path().to_string_lossy().into_owned(),
            ),
        ]);
        let config =
            Arc::new(SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config"));
        let store = Arc::new(MemorySwarmStore::new());
        let sandbox = sandbox_url.map(|(base_url, token)| {
            SandboxClient::new(SandboxClientConfig {
                base_url: Url::parse(base_url).expect("sandbox URL"),
                token: token.map(str::to_owned),
            })
        });
        let service = Arc::new(AcpSwarmService::new(
            store.clone(),
            ActorServiceConfig {
                settings_json: Some(settings_json(UNREACHABLE_MODEL)),
                session_store_path: Some(store_dir.path().join("threads.db")),
                session_store: None,
                machine_id: None,
                workspace_root: None,
                model: None,
                channel_capacity: 256,
                sandbox: sandbox.clone(),
                capability_profile: peri_swarm::actor::DeploymentCapabilityProfile::ClusterClosed,
                vaults: Default::default(),
                artifacts: None,
                internal_base_url: None,
                artifact_mcp_key: None,
            },
        ));
        let served: Arc<dyn SwarmService> = Arc::new(ProductionSwarmService::with_commands(
            store.clone(),
            sandbox,
            Arc::clone(&service),
        ));
        Self {
            router: build_router(AppState::new(served, config)),
            service,
            store,
            workspace,
            _store_dir: store_dir,
        }
    }

    async fn create_session(&self, logical_id: &str, body: Value) -> (StatusCode, Value) {
        let mut body = body;
        body["logicalId"] = json!(logical_id);
        body["cwd"] = json!(self.workspace.path().to_string_lossy());
        let request = Request::builder()
            .method(Method::POST)
            .uri("/v1/agents/sessions")
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("content-type", "application/json")
            .header("openai-beta", "agents=v1")
            .body(axum::body::Body::from(body.to_string()))
            .expect("request");
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("create response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("create body");
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn create_hosted(&self, logical_id: &str) -> String {
        let (status, value) = self
            .create_session(
                logical_id,
                json!({ "environment": { "type": "openai_hosted" } }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        value["environment"]["id"].as_str().unwrap().to_owned()
    }

    async fn get_session(&self, logical_id: &str) -> (StatusCode, Value) {
        self.request(Method::GET, &format!("/v1/agents/sessions/{logical_id}"))
            .await
    }

    async fn request(&self, method: Method, path: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {TOKEN}"))
            .body(axum::body::Body::empty())
            .expect("request");
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("get response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("get body");
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }
}

async fn wait_for<F>(stub: &SandboxStub, within: Duration, predicate: F) -> bool
where
    F: Fn(&SandboxStub) -> bool,
{
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        if predicate(stub) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

// ── tests ───────────────────────────────────────────────────────────────────

/// [回归测试] 创建只预留环境，不再显式调用 Sandbox `/start`。
#[tokio::test]
async fn an_anonymous_hosted_session_reserves_a_native_workspace() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));

    let (status, value) = harness
        .create_session(
            "agent-hosted",
            json!({
                "environment": { "type": "openai_hosted" },
                "tools": [{
                    "type": "mcp",
                    "server_label": "deepwiki",
                    "server_url": format!("{sandbox_url}/caller/mcp"),
                }]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");

    let env_id = value["environment"]["id"]
        .as_str()
        .expect("environment id")
        .to_owned();
    assert_eq!(value["environment"]["type"], json!("openai_hosted"));
    let suffix = env_id.strip_prefix("env_").expect("env_ prefix");
    Uuid::parse_str(suffix).expect("anonymous environment id is a UUID");

    let reserves = stub.reserves.lock().clone();
    assert_eq!(reserves.len(), 1, "{reserves:?}");
    assert_eq!(
        reserves[0].path,
        format!("/v1/sandboxes/{}", SandboxStub::sandbox_id_for(&env_id))
    );
    assert_eq!(reserves[0].body["profile"], json!("default"));
    assert_eq!(
        reserves[0].authorization,
        Some(format!("Bearer {OUTER_TOKEN}"))
    );

    let binding = harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .expect("get binding")
        .expect("binding row");
    assert_eq!(binding.logical_env_id, env_id);
    assert_eq!(binding.logical_id, "agent-hosted");
    assert_eq!(binding.sandbox_id, SandboxStub::sandbox_id_for(&env_id));
    assert_eq!(
        binding.workspace_path,
        SandboxStub::workspace_path_for(&binding.sandbox_id)
            .to_string_lossy()
            .into_owned()
    );
    assert_eq!(binding.last_run_id, None);

    // The session projection exposes the booked workspace so a client can read
    // tool output without guessing the service-internal layout.
    assert_eq!(value["sandbox"]["logicalEnvId"], json!(env_id));
    assert_eq!(value["sandbox"]["sandboxId"], json!(binding.sandbox_id));
    assert_eq!(
        value["sandbox"]["workspacePath"],
        json!(binding.workspace_path)
    );
    assert_eq!(value["sandbox"]["state"], Value::Null);

    // C：公开 `cwd` 是工具实际执行目录，与 `sandbox.workspacePath` 是同一事实。
    assert_eq!(
        value["cwd"], value["sandbox"]["workspacePath"],
        "hosted 会话的公开 cwd 必须是沙箱工作区: {value}"
    );
    assert_eq!(
        binding.workspace_path,
        value["cwd"].as_str().expect("public cwd")
    );

    let stored = harness
        .store
        .swarm_get_session("agent-hosted")
        .await
        .expect("get stored row")
        .expect("stored row");
    assert_ne!(
        stored.cwd,
        value["cwd"].as_str().expect("public cwd"),
        "持久行 cwd 仍是网关运行目录，不是公开投影"
    );

    let (status, fetched) = harness.get_session("agent-hosted").await;
    assert_eq!(status, StatusCode::OK, "{fetched}");
    assert_eq!(fetched["sandbox"]["state"], "cold");
    assert_eq!(fetched["sandbox"]["sandboxId"], json!(binding.sandbox_id));
    assert_eq!(
        fetched["sandbox"]["workspacePath"],
        json!(binding.workspace_path)
    );
    assert_eq!(
        fetched["cwd"], fetched["sandbox"]["workspacePath"],
        "retrieve 的 cwd 与 workspacePath 必须一致: {fetched}"
    );

    let (status, page) = harness
        .request(Method::GET, "/v1/agents/sessions?limit=100")
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let listed = page["data"]
        .as_array()
        .expect("session page")
        .iter()
        .find(|session| session["id"] == json!("agent-hosted"))
        .expect("listed hosted session");
    assert_eq!(listed["cwd"], listed["sandbox"]["workspacePath"]);
    assert_eq!(listed["cwd"], value["cwd"], "三个投影同一 cwd: {listed}");

    let workspace_path = format!("/v1/sandboxes/{}/mcp", binding.sandbox_id);
    // The gateway issues `tools/list` right after each handshake; waiting only
    // for the handshake races with that follow-up call on slow (Windows) hosts.
    assert!(
        wait_for(&stub, Duration::from_secs(5), |stub| {
            stub.handshake(&workspace_path).is_some()
                && stub.handshake("/caller/mcp").is_some()
                && stub
                    .mcp_methods(&workspace_path)
                    .iter()
                    .any(|method| method == "tools/list")
                && stub
                    .mcp_methods("/caller/mcp")
                    .iter()
                    .any(|method| method == "tools/list")
        })
        .await,
        "MCP handshake or tools/list missing: {:?}",
        stub.mcp.lock()
    );
    let handshake = stub
        .handshake(&workspace_path)
        .expect("workspace handshake");
    assert_eq!(
        handshake.authorization,
        Some(format!("Bearer {OUTER_TOKEN}"))
    );
    assert!(stub
        .mcp_methods(&workspace_path)
        .iter()
        .any(|method| method == "tools/list"));
    let caller = stub.handshake("/caller/mcp").expect("caller handshake");
    assert_eq!(caller.authorization, None);
    assert!(stub
        .mcp_methods("/caller/mcp")
        .iter()
        .any(|method| method == "tools/list"));
}

#[tokio::test]
async fn an_explicit_environment_id_reuses_the_same_sandbox_binding() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));

    let (status, first) = harness
        .create_session(
            "agent-first",
            json!({ "environment": { "type": "openai_hosted" } }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    let env_id = first["environment"]["id"]
        .as_str()
        .expect("environment id")
        .to_owned();
    let first_binding = harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .expect("get binding")
        .expect("binding row");

    let (status, second) = harness
        .create_session(
            "agent-second",
            json!({ "environment": { "type": "openai_hosted", "environment_id": env_id } }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{second}");
    assert_eq!(second["environment"]["id"], json!(env_id));

    let reserves = stub.reserves.lock().clone();
    assert_eq!(reserves.len(), 1, "已登记环境只核对原绑定，不重新登记");
    let reused = harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .expect("get binding")
        .expect("binding row");
    assert_eq!(reused.sandbox_id, first_binding.sandbox_id);
    assert_eq!(reused.workspace_path, first_binding.workspace_path);
    assert_eq!(reused.logical_id, "agent-second");
}

#[tokio::test]
async fn an_unknown_environment_id_is_diagnosable_and_never_reaches_the_service() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));

    let (status, value) = harness
        .create_session(
            "agent-unknown",
            json!({
                "environment": {
                    "type": "openai_hosted",
                    "environment_id": "env_missing"
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(value["error"]["code"], json!("invalid_input"));
    assert_eq!(
        value["error"]["details"]["field"],
        json!("environment.environment_id")
    );
    assert_eq!(value["error"]["details"]["reason"], json!("not_bound"));
    assert_eq!(stub.reserves.lock().len(), 0);
}

#[tokio::test]
async fn caller_reserved_labels_are_rejected_before_reservation() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));

    for (index, label) in [
        "workspace",
        "Workspace",
        "WORKSPACE",
        "peri",
        "Peri",
        "PERI",
        "swarm_artifacts",
        "Swarm_Artifacts",
        "SWARM_ARTIFACTS",
    ]
    .iter()
    .enumerate()
    {
        let logical_id = format!("agent-reserved-hosted-{index}");
        let (status, value) = harness
            .create_session(
                &logical_id,
                json!({
                    "environment": { "type": "openai_hosted" },
                    "tools": [{
                        "type": "mcp",
                        "server_label": label,
                        "server_url": format!("{sandbox_url}/caller/mcp"),
                    }]
                }),
            )
            .await;
        assert!(
            status.is_client_error(),
            "{label} must be rejected as 4xx: {status} {value}"
        );
        assert_eq!(status, StatusCode::CONFLICT, "{label}: {value}");
        assert_eq!(
            value["error"]["code"],
            json!("identity_conflict"),
            "{label}: {value}"
        );
        assert_eq!(
            value["error"]["details"]["field"],
            json!("tools[0].server_label"),
            "{label}: {value}"
        );
        assert_eq!(
            value["error"]["details"]["serverLabel"],
            json!(label),
            "{label}: {value}"
        );
        assert_eq!(
            value["error"]["details"]["reason"],
            json!("reserved_server_label"),
            "{label}: {value}"
        );
        assert!(
            !value["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("workspace"),
            "the error must not name the internal workspace binding: {value}"
        );
        assert_eq!(
            stub.reserves.lock().len(),
            0,
            "{label} must be rejected before the sandbox is reserved"
        );
    }
}

#[tokio::test]
async fn a_hosted_session_without_a_sandbox_service_fails_diagnosably() {
    let harness = Harness::new(None);
    let (status, value) = harness
        .create_session(
            "agent-no-bridge",
            json!({ "environment": { "type": "openai_hosted" } }),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("upstream_unavailable"));
    assert_eq!(
        value["error"]["details"]["operation"],
        json!("sandbox_bridge_unconfigured")
    );
}

#[tokio::test]
async fn a_none_environment_never_calls_the_sandbox_service() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some((&sandbox_url, Some(OUTER_TOKEN))));

    let (status, value) = harness
        .create_session("agent-none", json!({ "environment": { "type": "none" } }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(
        value["environment"],
        json!({ "type": "none" }),
        "a `none` environment carries no id: {value}"
    );
    // C：没有沙箱绑定时公开 cwd 回落持久行的网关运行目录。
    assert_eq!(value["sandbox"], Value::Null);
    let stored = harness
        .store
        .swarm_get_session("agent-none")
        .await
        .expect("get stored row")
        .expect("stored row");
    assert_eq!(
        value["cwd"].as_str(),
        Some(stored.cwd.as_str()),
        "`none` 环境的 cwd 就是网关运行目录: {value}"
    );
    let (status, fetched) = harness.get_session("agent-none").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["sandbox"], Value::Null);
    assert_eq!(fetched["cwd"], value["cwd"]);
    assert!(stub.observes.lock().is_empty());

    let (status, deleted) = harness.delete_session("agent-none").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["deleted"], true);
    assert!(stub.stops.lock().is_empty());
    assert!(stub.reserves.lock().is_empty());
    assert!(stub.mcp.lock().is_empty());
}

#[path = "openai_hosted_lifecycle_test.rs"]
mod lifecycle_tests;

#[tokio::test]
async fn a_sandbox_service_rejection_is_mapped_to_upstream_unavailable() {
    let reject = Router::new().route(
        "/v1/sandboxes/{id}",
        put(|| async {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "application/problem+json")],
                json!({
                    "type": "urn:peri:sandbox:problem:bindings_invalid",
                    "title": "Internal Server Error",
                    "status": 500,
                    "detail": "disk"
                })
                .to_string(),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind rejecting sandbox service");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, reject).await;
    });
    let harness = Harness::new(Some((&format!("http://{addr}"), None)));

    let (status, value) = harness
        .create_session(
            "agent-rejected",
            json!({ "environment": { "type": "openai_hosted" } }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{value}");
    assert_eq!(value["error"]["code"], json!("upstream_unavailable"));
    assert_eq!(
        value["error"]["details"]["operation"],
        json!("sandbox_reserve")
    );
    assert_eq!(
        value["error"]["details"]["upstreamCode"],
        json!("bindings_invalid")
    );
}
