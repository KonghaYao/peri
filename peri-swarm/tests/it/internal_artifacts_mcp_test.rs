//! Internal artifact MCP endpoint: per-session token auth, stateless JSON-RPC
//! protocol and the `upload_artifact` tool over a real in-memory store and a
//! temporary filesystem blob backend.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use peri_swarm::artifacts::mcp::{
    ArtifactMcpKey, ArtifactMcpToken, PROTOCOL_VERSION, ROUTE_PATH, SERVER_INFO_NAME,
    SERVER_VERSION, TOKEN_TTL_SECS, TOOL_NAME,
};
use peri_swarm::artifacts::{ArtifactBlobStore, ArtifactOptions, ArtifactService, OpenDalBlobs};
use peri_swarm::config::{
    ArtifactsBackend, ArtifactsConfig, FsArtifactsConfig, SwarmConfig, API_KEY_ENV,
    WORKSPACE_ROOT_ENV,
};
use peri_swarm::domain::official::unix_now;
use peri_swarm::domain::{EnvironmentRef, LogicalId, SessionAgentAttributes, SessionState};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, SwarmService};
use peri_swarm::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

const DEPLOYMENT_KEY: &str = "test-deployment-key";

struct Harness {
    router: Router,
    store: Arc<MemorySwarmStore>,
    key: ArtifactMcpKey,
    deployment_key: String,
    workspace: TempDir,
    blobs_root: TempDir,
    staging: TempDir,
}

fn harness_with_max_bytes(max_file_bytes: u64) -> Harness {
    harness_with_service(max_file_bytes, |store| {
        Arc::new(InMemorySwarmService::new(
            Arc::clone(&store) as Arc<dyn SwarmStore>,
            ServiceConfig::default(),
        ))
    })
}

fn harness_with_service(
    max_file_bytes: u64,
    build_service: impl FnOnce(Arc<MemorySwarmStore>) -> Arc<dyn SwarmService>,
) -> Harness {
    let workspace = tempfile::tempdir().expect("workspace");
    let blobs_root = tempfile::tempdir().expect("blob root");
    let staging = tempfile::tempdir().expect("staging");
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), DEPLOYMENT_KEY.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config =
        Arc::new(SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config"));
    let key = config.api_key.artifact_mcp_key();
    let store = Arc::new(MemorySwarmStore::new());
    let service = build_service(Arc::clone(&store));
    let artifacts_config = ArtifactsConfig {
        backend: ArtifactsBackend::Fs(FsArtifactsConfig {
            root: blobs_root.path().to_path_buf(),
        }),
        staging_dir: staging.path().to_path_buf(),
        max_file_bytes,
        read_concurrency: 4,
        io_timeout: Duration::from_secs(5),
    };
    let blobs = Arc::new(OpenDalBlobs::from_config(&artifacts_config).expect("blob backend"));
    let artifacts = Arc::new(ArtifactService::new(
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        blobs as Arc<dyn ArtifactBlobStore>,
        ArtifactOptions::from_config(&artifacts_config),
    ));
    let state = AppState::new(service, config).with_artifacts(artifacts);
    Harness {
        router: build_router(state),
        store,
        key,
        deployment_key: DEPLOYMENT_KEY.to_owned(),
        workspace,
        blobs_root,
        staging,
    }
}

fn harness() -> Harness {
    harness_with_max_bytes(1024 * 1024)
}

fn session_row(logical_id: &str, cwd: &str, environment: EnvironmentRef) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: logical_id.to_owned(),
        root_session_id: format!("root-{logical_id}"),
        actor_key: format!("agent/{logical_id}"),
        cwd: cwd.to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: SessionAgentAttributes::default(),
        environment,
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

/// Seed a `type=none` session whose workspace is a fresh directory under the
/// harness workspace root. Returns the session cwd path.
async fn seed_none_session(h: &Harness, logical_id: &str) -> std::path::PathBuf {
    let cwd = h.workspace.path().join(logical_id);
    std::fs::create_dir_all(&cwd).expect("session cwd");
    let cwd_text = cwd.to_string_lossy().into_owned();
    h.store
        .swarm_upsert_session(session_row(logical_id, &cwd_text, EnvironmentRef::none()))
        .await
        .expect("seed session");
    cwd
}

fn logical_id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

fn token_for(h: &Harness, session: &str) -> ArtifactMcpToken {
    h.key.mint(&logical_id(session), &format!("root-{session}"))
}

struct Raw {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Raw {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "expected JSON body, got {}: {error}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .unwrap_or_else(|| panic!("missing header {name}"))
            .to_str()
            .expect("header text")
    }
}

async fn request_raw(
    router: &Router,
    method: Method,
    uri: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> Raw {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    let response = router
        .clone()
        .oneshot(builder.body(Body::from(body)).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    Raw {
        status,
        headers,
        body,
    }
}

async fn post_mcp(h: &Harness, token: Option<&str>, message: &Value) -> Raw {
    let mut headers = vec![("content-type", "application/json".to_owned())];
    if let Some(token) = token {
        headers.push(("authorization", format!("Bearer {token}")));
    }
    request_raw(
        &h.router,
        Method::POST,
        ROUTE_PATH,
        &headers,
        message.to_string().into_bytes(),
    )
    .await
}

async fn post_mcp_bytes(h: &Harness, token: &str, body: Vec<u8>) -> Raw {
    request_raw(
        &h.router,
        Method::POST,
        ROUTE_PATH,
        &[
            ("content-type", "application/json".to_owned()),
            ("authorization", format!("Bearer {token}")),
        ],
        body,
    )
    .await
}

async fn rpc(h: &Harness, token: &str, method: &str, params: Value) -> Raw {
    post_mcp(
        h,
        Some(token),
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        }),
    )
    .await
}

async fn tool_call(h: &Harness, token: &str, arguments: Value) -> Raw {
    rpc(
        h,
        token,
        "tools/call",
        json!({"name": TOOL_NAME, "arguments": arguments}),
    )
    .await
}

async fn rest_get(h: &Harness, uri: &str) -> (StatusCode, Vec<u8>) {
    let response = request_raw(
        &h.router,
        Method::GET,
        uri,
        &[("authorization", format!("Bearer {}", h.deployment_key))],
        Vec::new(),
    )
    .await;
    (response.status, response.body)
}

fn assert_no_leak(response: &Raw, h: &Harness, extra_secret: Option<&str>) {
    let body = response.text();
    let mut secrets = vec![
        h.workspace.path().to_string_lossy().into_owned(),
        h.blobs_root.path().to_string_lossy().into_owned(),
        h.staging.path().to_string_lossy().into_owned(),
        h.deployment_key.clone(),
    ];
    if let Some(secret) = extra_secret {
        secrets.push(secret.to_owned());
    }
    for secret in secrets {
        if secret.is_empty() {
            continue;
        }
        assert!(!body.contains(&secret), "body leaked {secret:?}: {body}");
        for (_, value) in response.headers.iter() {
            let value = value.to_str().unwrap_or_default();
            assert!(
                !value.contains(&secret),
                "header leaked {secret:?}: {value}"
            );
        }
    }
}

fn assert_rpc_error(response: &Raw, code: i64) {
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let body = response.json();
    assert_eq!(body["jsonrpc"], json!("2.0"));
    assert_eq!(body["error"]["code"], json!(code), "{body}");
    assert!(body.get("result").is_none(), "{body}");
}

fn assert_tool_error(response: &Raw, code: &str) -> Value {
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let body = response.json();
    let result = &body["result"];
    assert_eq!(result["resultType"], json!("complete"), "{body}");
    assert_eq!(result["isError"], json!(true), "{body}");
    assert_eq!(
        result["structuredContent"]["error"]["code"],
        json!(code),
        "{body}"
    );
    assert!(result["structuredContent"]["error"]["message"]
        .as_str()
        .is_some_and(|message| !message.is_empty()));
    let text = result["content"][0]["text"].as_str().expect("text content");
    assert!(text.contains(code), "{text}");
    assert_eq!(result["content"][0]["type"], json!("text"));
    body
}

// ── protocol and discovery ─────────────────────────────────────────────────

#[tokio::test]
async fn discover_and_initialize_report_the_stateless_server() {
    let h = harness();
    seed_none_session(&h, "agent-a").await;
    let token = token_for(&h, "agent-a");

    let discover = rpc(&h, token.as_str(), "server/discover", json!({})).await;
    assert_eq!(discover.status, StatusCode::OK);
    assert_eq!(discover.header("content-type"), "application/json");
    assert!(discover.headers.get("mcp-session-id").is_none());
    let body = discover.json();
    assert_eq!(body["jsonrpc"], json!("2.0"));
    assert_eq!(body["id"], json!(1));
    assert_eq!(
        body["result"],
        json!({
            "resultType": "complete",
            "supportedVersions": [PROTOCOL_VERSION],
            "capabilities": {"tools": {}},
            "ttlMs": 0,
            "cacheScope": "private",
            "_meta": {
                "io.modelcontextprotocol/serverInfo": {
                    "name": SERVER_INFO_NAME,
                    "version": SERVER_VERSION
                }
            }
        })
    );
    assert!(body["result"].get("serverInfo").is_none());

    let initialize = rpc(
        &h,
        token.as_str(),
        "initialize",
        json!({"protocolVersion": "2025-11-25", "clientInfo": {"name": "test", "version": "1"}}),
    )
    .await;
    assert_eq!(initialize.status, StatusCode::OK);
    assert!(initialize.headers.get("mcp-session-id").is_none());
    let body = initialize.json();
    assert_eq!(
        body["result"],
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER_INFO_NAME, "version": SERVER_VERSION},
        })
    );

    let defaulted = rpc(&h, token.as_str(), "initialize", json!({})).await;
    assert_eq!(
        defaulted.json()["result"]["protocolVersion"],
        json!(PROTOCOL_VERSION)
    );
    let bad_version = rpc(
        &h,
        token.as_str(),
        "initialize",
        json!({"protocolVersion": 7}),
    )
    .await;
    assert_rpc_error(&bad_version, -32602);
}

#[tokio::test]
async fn notifications_are_accepted_with_an_empty_body() {
    let h = harness();
    seed_none_session(&h, "agent-a").await;
    let token = token_for(&h, "agent-a");

    for message in [
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 1}}),
        json!({"jsonrpc": "2.0", "method": "unknown/notification"}),
    ] {
        let response = post_mcp(&h, Some(token.as_str()), &message).await;
        assert_eq!(response.status, StatusCode::ACCEPTED, "{message}");
        assert!(response.body.is_empty(), "{message}: {}", response.text());
        assert_no_leak(&response, &h, Some(token.as_str()));
    }
}

#[tokio::test]
async fn resources_tools_and_ping_report_the_expected_shapes() {
    let h = harness();
    seed_none_session(&h, "agent-a").await;
    let token = token_for(&h, "agent-a");

    let resources = rpc(&h, token.as_str(), "resources/list", json!({})).await;
    assert_eq!(resources.json()["result"], json!({"resources": []}));

    let ping = rpc(&h, token.as_str(), "ping", json!({})).await;
    assert_eq!(ping.json()["result"], json!({}));

    let tools = rpc(&h, token.as_str(), "tools/list", json!({})).await;
    let result = tools.json()["result"].clone();
    assert!(result.get("nextCursor").is_none(), "{result}");
    let list = result["tools"].as_array().expect("tools array");
    assert_eq!(list.len(), 1);
    let tool = &list[0];
    assert_eq!(tool["name"], json!(TOOL_NAME));
    assert!(tool["description"]
        .as_str()
        .is_some_and(|text| text.contains("session workspace")));
    let schema = &tool["inputSchema"];
    assert_eq!(schema["type"], json!("object"));
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["required"], json!(["path"]));
    let properties = schema["properties"].as_object().expect("properties");
    let mut keys: Vec<&str> = properties.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec!["idempotency_key", "metadata", "name", "path", "source"]
    );
    assert_eq!(properties["path"]["type"], json!("string"));
    assert_eq!(properties["name"]["type"], json!("string"));
    assert_eq!(properties["source"]["type"], json!("string"));
    assert_eq!(properties["metadata"]["type"], json!("object"));
    assert_eq!(properties["idempotency_key"]["type"], json!("string"));
    assert!(schema.get("session_id").is_none());
    assert!(properties.get("session_id").is_none());
    assert!(properties.get("content").is_none());
}

#[tokio::test]
async fn unknown_methods_and_malformed_messages_map_to_jsonrpc_errors() {
    let h = harness();
    seed_none_session(&h, "agent-a").await;
    let token = token_for(&h, "agent-a");

    let unknown = rpc(&h, token.as_str(), "tools/unknown", json!({})).await;
    assert_rpc_error(&unknown, -32601);

    let malformed = post_mcp_bytes(&h, token.as_str(), b"{not json".to_vec()).await;
    assert_rpc_error(&malformed, -32700);
    assert_eq!(malformed.json()["id"], json!(null));

    let array = post_mcp_bytes(&h, token.as_str(), b"[]".to_vec()).await;
    assert_rpc_error(&array, -32600);

    for message in [
        json!({"jsonrpc": "1.0", "id": 1, "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 1}),
        json!({"jsonrpc": "2.0", "id": {}, "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": []}),
    ] {
        let response = post_mcp(&h, Some(token.as_str()), &message).await;
        let expected = if message["params"].is_array() {
            -32602
        } else {
            -32600
        };
        assert_rpc_error(&response, expected);
    }

    // The tool name and the argument list are strict JSON-RPC parameter errors.
    let wrong_tool = rpc(
        &h,
        token.as_str(),
        "tools/call",
        json!({"name": "other_tool", "arguments": {"path": "a.txt"}}),
    )
    .await;
    assert_rpc_error(&wrong_tool, -32602);
    for arguments in [
        json!({}),
        json!({"path": 7}),
        json!({"path": "a.txt", "name": 7}),
        json!({"path": "a.txt", "source": 7}),
        json!({"path": "a.txt", "metadata": "nope"}),
        json!({"path": "a.txt", "idempotency_key": 7}),
        json!({"path": "a.txt", "session_id": "agent-b"}),
        json!({"path": "a.txt", "logical_id": "agent-b"}),
        json!({"path": "a.txt", "content": "hello"}),
    ] {
        let response = tool_call(&h, token.as_str(), arguments.clone()).await;
        assert_rpc_error(&response, -32602);
    }
}

#[tokio::test]
async fn route_methods_and_unknown_internal_paths_keep_their_contract() {
    let h = harness();
    seed_none_session(&h, "agent-a").await;

    // GET on the MCP path is method-not-allowed, with or without a token.
    let get = request_raw(&h.router, Method::GET, ROUTE_PATH, &[], Vec::new()).await;
    assert_eq!(get.status, StatusCode::METHOD_NOT_ALLOWED);
    let get_with_token = request_raw(
        &h.router,
        Method::GET,
        ROUTE_PATH,
        &[(
            "authorization",
            format!("Bearer {}", token_for(&h, "agent-a").as_str()),
        )],
        Vec::new(),
    )
    .await;
    assert_eq!(get_with_token.status, StatusCode::METHOD_NOT_ALLOWED);

    // Unknown `/v1/internal/...` routes remain 404 on the root fallback.
    for uri in ["/v1/internal/unknown", "/v1/internal/artifacts/other"] {
        let response = request_raw(
            &h.router,
            Method::POST,
            uri,
            &[("authorization", format!("Bearer {TOKEN_PLACEHOLDER}"))],
            Vec::new(),
        )
        .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{uri}");
    }
}

const TOKEN_PLACEHOLDER: &str = "not-a-real-token";

#[tokio::test]
async fn authorization_requires_one_valid_session_token() {
    let h = harness();
    seed_none_session(&h, "agent-a").await;
    let token = token_for(&h, "agent-a");
    let message = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});

    let missing = post_mcp(&h, None, &message).await;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(missing.header("www-authenticate"), "Bearer");
    assert_eq!(missing.json()["error"]["code"], json!("unauthorized"));

    // The deployment API key is not an artifact token.
    let deployment = post_mcp(&h, Some(&h.deployment_key), &message).await;
    assert_eq!(deployment.status, StatusCode::UNAUTHORIZED);
    assert_no_leak(&deployment, &h, None);

    let expired = h.key.mint_at(
        &logical_id("agent-a"),
        "root-agent-a",
        unix_now() - TOKEN_TTL_SECS - 1,
    );
    let expired_response = post_mcp(&h, Some(expired.as_str()), &message).await;
    assert_eq!(expired_response.status, StatusCode::UNAUTHORIZED);
    assert_no_leak(&expired_response, &h, Some(expired.as_str()));

    let tampered = format!("{}x", token.as_str());
    let tampered_response = post_mcp(&h, Some(&tampered), &message).await;
    assert_eq!(tampered_response.status, StatusCode::UNAUTHORIZED);
    assert_no_leak(&tampered_response, &h, Some(&tampered));

    // Duplicate Authorization headers are rejected.
    let duplicate = request_raw(
        &h.router,
        Method::POST,
        ROUTE_PATH,
        &[
            ("content-type", "application/json".to_owned()),
            ("authorization", format!("Bearer {}", token.as_str())),
            ("authorization", format!("Bearer {}", token.as_str())),
        ],
        message.to_string().into_bytes(),
    )
    .await;
    assert_eq!(duplicate.status, StatusCode::UNAUTHORIZED);

    let basic = request_raw(
        &h.router,
        Method::POST,
        ROUTE_PATH,
        &[
            ("content-type", "application/json".to_owned()),
            ("authorization", format!("Basic {}", token.as_str())),
        ],
        message.to_string().into_bytes(),
    )
    .await;
    assert_eq!(basic.status, StatusCode::UNAUTHORIZED);

    // The same request succeeds with a valid token.
    let ok = post_mcp(&h, Some(token.as_str()), &message).await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(ok.json()["result"], json!({}));
}

#[tokio::test]
async fn oversized_bodies_are_rejected_before_json_rpc_handling() {
    let h = harness();
    seed_none_session(&h, "agent-a").await;
    let token = token_for(&h, "agent-a");
    let mut body = vec![b' '; peri_swarm::http::MAX_MCP_BODY_BYTES + 1];
    body[0] = b'{';
    body[1] = b'}';
    let response = post_mcp_bytes(&h, token.as_str(), body).await;
    assert_eq!(response.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(response.json()["error"]["code"], json!("request_too_large"));
}

// ── upload_artifact end to end ─────────────────────────────────────────────

#[path = "internal_artifacts_mcp_test/upload.rs"]
mod upload;

#[path = "internal_artifacts_mcp_test/hosted.rs"]
mod hosted;
