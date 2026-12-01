//! Official Agents API environments surface (`POST|GET /v1/agents/environments`).
//!
//! The Bun bridge is a local Axum fixture implementing the contract the gateway
//! consumes: lazy reservation, the `GET /v1/sandboxes/{logicalEnvId}` observation
//! and the MCP endpoint an attached session's injected `workspace` entry points
//! at. The assertions cover the official response shape, the durable binding
//! (including the empty `logical_id` sentinel), status projection, pagination,
//! attach through a real `AcpSwarmService`, and the two bridge failure classes.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, Method, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{ItemOrder, SessionsWindow, TurnsWindow};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::sandbox::{BunSandboxClient, SandboxClientConfig};
use peri_swarm::store::{
    InputPut, MemorySwarmStore, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
    SwarmTurnUsageRow,
};

const TOKEN: &str = "test-deployment-key";
const OUTER_TOKEN: &str = "outer-bun-token";
const UNREACHABLE_MODEL: &str = "http://127.0.0.1:9/v1";

// ── Bun bridge fixture ──────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Description {
    sandbox_id: String,
    workspace_path: String,
    state: String,
    run_id: Option<String>,
    last_error: Option<Value>,
}

#[derive(Clone, Debug)]
struct ReserveCall {
    body: Value,
    authorization: Option<String>,
}

#[derive(Clone, Debug)]
struct ObserveCall {
    path: String,
    authorization: Option<String>,
}

#[derive(Clone, Debug)]
struct FileWriteCall {
    logical_env_id: String,
    body: Value,
    authorization: Option<String>,
}

#[derive(Clone, Debug)]
struct FileListCall {
    logical_env_id: String,
    query: Vec<(String, String)>,
    authorization: Option<String>,
}

#[derive(Default)]
struct BunStub {
    reserved: Mutex<HashMap<String, Description>>,
    overrides: Mutex<HashMap<String, Description>>,
    missing: Mutex<HashSet<String>>,
    reserves: Mutex<Vec<ReserveCall>>,
    observes: Mutex<Vec<ObserveCall>>,
    deletes: Mutex<Vec<String>>,
    closes: Mutex<Vec<Uri>>,
    close_error: Mutex<Option<StatusCode>>,
    mcp: Mutex<Vec<String>>,
    /// logical env id → (official path, size in bytes)
    files: Mutex<HashMap<String, Vec<(String, u64)>>>,
    file_writes: Mutex<Vec<FileWriteCall>>,
    file_lists: Mutex<Vec<FileListCall>>,
    root: PathBuf,
}

impl BunStub {
    fn sandbox_id_for(logical_env_id: &str) -> String {
        let digest = Sha256::digest(logical_env_id.as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("sbx_{}", &hex[..32])
    }

    fn description(&self, logical_env_id: &str) -> Description {
        let sandbox_id = Self::sandbox_id_for(logical_env_id);
        Description {
            sandbox_id: sandbox_id.clone(),
            workspace_path: self
                .root
                .join(&sandbox_id)
                .join("workspace")
                .to_string_lossy()
                .into_owned(),
            state: "reserved".to_owned(),
            run_id: None,
            last_error: None,
        }
    }

    fn set_state(&self, logical_env_id: &str, state: &str, last_error: Option<Value>) {
        let mut description = self.description(logical_env_id);
        description.state = state.to_owned();
        description.last_error = last_error;
        self.overrides
            .lock()
            .insert(logical_env_id.to_owned(), description);
    }

    fn lose(&self, logical_env_id: &str) {
        self.missing.lock().insert(logical_env_id.to_owned());
    }

    /// 模拟「启动过、当前没跑」：桥保留 `lastRunId`，状态仍是 `reserved`。
    fn set_run_id(&self, logical_env_id: &str, run_id: Option<&str>) {
        let mut description = self
            .overrides
            .lock()
            .get(logical_env_id)
            .cloned()
            .or_else(|| self.reserved.lock().get(logical_env_id).cloned())
            .unwrap_or_else(|| self.description(logical_env_id));
        description.run_id = run_id.map(str::to_owned);
        self.overrides
            .lock()
            .insert(logical_env_id.to_owned(), description);
    }
}

fn view_of(logical_env_id: &str, description: &Description) -> Value {
    json!({
        "logicalEnvId": logical_env_id,
        "sandboxId": description.sandbox_id,
        "state": description.state,
        "runId": description.run_id,
        "workspacePath": description.workspace_path,
        "mcpUrl": format!("/sandboxes/{logical_env_id}/mcp"),
        "lastUsedAt": "2026-11-28T00:00:00Z",
        "lastError": description.last_error,
        "providerVersion": "0.0.81",
    })
}

async fn reserve(State(stub): State<Arc<BunStub>>, headers: HeaderMap, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    stub.reserves.lock().push(ReserveCall {
        body: body.clone(),
        authorization: headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    });
    let logical_env_id = body["logicalEnvId"].as_str().unwrap_or_default().to_owned();
    let description = stub.description(&logical_env_id);
    stub.reserved
        .lock()
        .insert(logical_env_id.clone(), description.clone());
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        json!({ "sandbox": view_of(&logical_env_id, &description) }).to_string(),
    )
        .into_response()
}

async fn observe(State(stub): State<Arc<BunStub>>, headers: HeaderMap, uri: Uri) -> Response {
    let path = uri.path().to_owned();
    stub.observes.lock().push(ObserveCall {
        path: path.clone(),
        authorization: headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    });
    let logical_env_id = path.rsplit('/').next().unwrap_or_default().to_owned();
    if stub.missing.lock().contains(&logical_env_id) {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            json!({ "error": { "code": "sandbox_not_found", "message": "sandbox is not running." } })
                .to_string(),
        )
            .into_response();
    }
    let description = stub
        .overrides
        .lock()
        .get(&logical_env_id)
        .cloned()
        .or_else(|| stub.reserved.lock().get(&logical_env_id).cloned());
    let Some(description) = description else {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            json!({ "error": { "code": "sandbox_not_found", "message": "sandbox is not running." } })
                .to_string(),
        )
            .into_response();
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        json!({ "sandbox": view_of(&logical_env_id, &description) }).to_string(),
    )
        .into_response()
}

async fn delete_or_close(
    State(stub): State<Arc<BunStub>>,
    Path(env_id): Path<String>,
    uri: Uri,
) -> Response {
    let delete_data = uri
        .query()
        .is_some_and(|query| query.split('&').any(|pair| pair == "deleteData=true"));
    if delete_data {
        stub.deletes.lock().push(
            uri.path_and_query()
                .map_or_else(String::new, |value| value.as_str().to_owned()),
        );
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            json!({"logicalEnvId": "", "closed": true, "deletedData": true}).to_string(),
        )
            .into_response();
    }
    stub.closes.lock().push(uri);
    if let Some(status) = *stub.close_error.lock() {
        return status.into_response();
    }
    if stub.missing.lock().contains(&env_id) || !stub.reserved.lock().contains_key(&env_id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "code": "sandbox_not_found" } })),
        )
            .into_response();
    }
    stub.set_state(&env_id, "stopped", None);
    StatusCode::NO_CONTENT.into_response()
}

fn query_pairs(uri: &Uri) -> Vec<(String, String)> {
    uri.query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

fn bridge_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": { "code": "sandbox_not_found", "message": "sandbox is not running." } })),
    )
        .into_response()
}

/// 桥的 `POST /v1/sandboxes/{id}/files`：记录调用并写入内存 map。
async fn write_file(
    State(stub): State<Arc<BunStub>>,
    Path(logical_env_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    stub.file_writes.lock().push(FileWriteCall {
        logical_env_id: logical_env_id.clone(),
        body: body.clone(),
        authorization: headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    });
    if stub.missing.lock().contains(&logical_env_id)
        || !stub.reserved.lock().contains_key(&logical_env_id)
    {
        return bridge_not_found();
    }
    let path = body["path"].as_str().unwrap_or_default().to_owned();
    let data = body["data"].as_str().unwrap_or_default();
    use base64::Engine as _;
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(data) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": { "code": "invalid_request" } })),
        )
            .into_response();
    };
    let size = decoded.len() as u64;
    let mut files = stub.files.lock();
    let entries = files.entry(logical_env_id).or_default();
    if let Some(entry) = entries.iter_mut().find(|(existing, _)| *existing == path) {
        entry.1 = size;
    } else {
        entries.push((path.clone(), size));
    }
    (
        StatusCode::OK,
        Json(json!({ "file": { "path": path, "sizeBytes": size } })),
    )
        .into_response()
}

/// 桥的 `GET /v1/sandboxes/{id}/files`：同一套 asc/desc、目录过滤与 keyset 分页。
async fn list_files(
    State(stub): State<Arc<BunStub>>,
    Path(logical_env_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let query = query_pairs(&uri);
    stub.file_lists.lock().push(FileListCall {
        logical_env_id: logical_env_id.clone(),
        query: query.clone(),
        authorization: headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    });
    if stub.missing.lock().contains(&logical_env_id)
        || !stub.reserved.lock().contains_key(&logical_env_id)
    {
        return bridge_not_found();
    }
    let param = |name: &str| {
        query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let dir = param("path").unwrap_or_else(|| "/workspace".to_owned());
    let limit = param("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(20);
    let order = param("order").unwrap_or_else(|| "desc".to_owned());
    let offset = match param("page") {
        Some(page) => match page.parse::<usize>() {
            Ok(offset) => offset,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": { "code": "invalid_request" } })),
                )
                    .into_response();
            }
        },
        None => 0,
    };
    let mut entries = stub
        .files
        .lock()
        .get(&logical_env_id)
        .cloned()
        .unwrap_or_default();
    let prefix = format!("{dir}/");
    entries.retain(|(path, _)| dir == "/workspace" || path.starts_with(&prefix));
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    if order == "desc" {
        entries.reverse();
    }
    let total = entries.len();
    let data: Vec<Value> = entries
        .iter()
        .skip(offset)
        .take(limit)
        .map(|(path, size)| json!({ "path": path, "sizeBytes": size }))
        .collect();
    let next_offset = offset + data.len();
    let has_more = next_offset < total;
    (
        StatusCode::OK,
        Json(json!({
            "data": data,
            "hasMore": has_more,
            "next": has_more.then(|| next_offset.to_string()),
        })),
    )
        .into_response()
}

async fn mcp(State(stub): State<Arc<BunStub>>, body: Bytes) -> Response {
    let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let method = message["method"].as_str().unwrap_or_default().to_owned();
    stub.mcp.lock().push(method.clone());
    if message.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let id = message["id"].clone();
    let response = match method.as_str() {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": message["params"]["protocolVersion"]
                    .as_str()
                    .unwrap_or("2026-07-28"),
                "capabilities": {"tools": {}, "resources": {}},
                "serverInfo": {"name": "bun-workspace-fixture", "version": "1.0.0"}
            }
        }),
        "server/discover" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "resultType": "complete",
                "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}, "resources": {}},
                "serverInfo": {"name": "bun-workspace-fixture", "version": "1.0.0"},
                "ttlMs": 0,
                "cacheScope": "private"
            }
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"tools": [{
                "name": "lookup",
                "description": "Bun workspace lookup",
                "inputSchema": {"type": "object", "properties": {}}
            }]}
        }),
        "resources/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"resources": []}}),
        "prompts/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"prompts": []}}),
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": "Method not found"}
        }),
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        response.to_string(),
    )
        .into_response()
}

async fn start_bun_stub(root: PathBuf) -> (String, Arc<BunStub>) {
    let stub = Arc::new(BunStub {
        root,
        ..BunStub::default()
    });
    let router = Router::new()
        .route("/v1/sandboxes", post(reserve))
        .route(
            "/v1/sandboxes/{logicalEnvId}",
            get(observe).delete(delete_or_close),
        )
        .route(
            "/v1/sandboxes/{logicalEnvId}/files",
            post(write_file).get(list_files),
        )
        .route("/sandboxes/{logicalEnvId}/mcp", post(mcp))
        .with_state(Arc::clone(&stub));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind Bun fixture");
    let addr = listener.local_addr().expect("Bun fixture addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), stub)
}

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
    store: Arc<dyn SwarmStore>,
    workspace: tempfile::TempDir,
    _store_dir: tempfile::TempDir,
}

impl Harness {
    fn new(bun: Option<&str>) -> Self {
        Self::build(bun, Arc::new(MemorySwarmStore::new()))
    }

    fn with_store(bun: Option<&str>, store: Arc<dyn SwarmStore>) -> Self {
        Self::build(bun, store)
    }

    fn build(bun: Option<&str>, store: Arc<dyn SwarmStore>) -> Self {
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
        let sandbox = bun.map(|base_url| {
            BunSandboxClient::new(SandboxClientConfig {
                base_url: Url::parse(base_url).expect("Bun URL"),
                token: Some(OUTER_TOKEN.to_owned()),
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
                sandbox,
                vaults: Default::default(),
            },
        ));
        Self {
            router: build_router(AppState::new(service, config)),
            store,
            workspace,
            _store_dir: store_dir,
        }
    }

    async fn request(&self, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("openai-beta", "agents=v1");
        let body = match body {
            Some(body) => {
                builder = builder.header("content-type", "application/json");
                axum::body::Body::from(body.to_string())
            }
            None => axum::body::Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(builder.body(body).expect("request"))
            .await
            .expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn create_environment(&self, body: Value) -> (StatusCode, Value) {
        self.request(Method::POST, "/v1/agents/environments", Some(body))
            .await
    }

    async fn create_default_environment(&self) -> String {
        let (status, value) = self
            .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        value["id"].as_str().expect("environment id").to_owned()
    }

    async fn create_session(&self, logical_id: &str, body: Value) -> (StatusCode, Value) {
        let mut body = body;
        body["logicalId"] = json!(logical_id);
        body["cwd"] = json!(self.workspace.path().to_string_lossy());
        self.request(Method::POST, "/v1/agents/sessions", Some(body))
            .await
    }

    async fn create_file(&self, environment_id: &str, body: Value) -> (StatusCode, Value) {
        self.request(
            Method::POST,
            &format!("/v1/agents/environments/{environment_id}/files"),
            Some(body),
        )
        .await
    }

    async fn list_files(&self, environment_id: &str, query: &str) -> (StatusCode, Value) {
        self.request(
            Method::GET,
            &format!("/v1/agents/environments/{environment_id}/files{query}"),
            None,
        )
        .await
    }
}

/// A store whose binding upsert reports an error either after committing
/// (`store_then_fail`) or without storing anything.
///
/// `create` must reconcile those two cases with `swarm_get_binding`: the first
/// keeps the reservation and succeeds, the second releases it and returns 503.
struct BindingFaultStore {
    inner: MemorySwarmStore,
    store_then_fail: bool,
}

#[async_trait]
impl SwarmStore for BindingFaultStore {
    async fn swarm_upsert_session(&self, row: SwarmSessionRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_session(row).await
    }

    async fn swarm_create_hosted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        require_existing: bool,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_create_hosted_session(row, binding, require_existing)
            .await
    }

    async fn swarm_get_session(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmSessionRow>, StoreError> {
        self.inner.swarm_get_session(logical_id).await
    }

    async fn swarm_update_session(&self, update: SwarmSessionUpdate) -> Result<(), StoreError> {
        self.inner.swarm_update_session(update).await
    }

    async fn swarm_patch_session(&self, patch: SwarmSessionPatch) -> Result<(), StoreError> {
        self.inner.swarm_patch_session(patch).await
    }

    async fn swarm_list_sessions(
        &self,
        window: &SessionsWindow,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_list_sessions(window).await
    }

    async fn swarm_delete_session(&self, logical_id: &str) -> Result<(), StoreError> {
        self.inner.swarm_delete_session(logical_id).await
    }

    async fn swarm_append_item(&self, row: SwarmItemRow) -> Result<(), StoreError> {
        self.inner.swarm_append_item(row).await
    }

    async fn swarm_append_items(
        &self,
        rows: &[SwarmItemRow],
        progress: Option<SwarmSessionUpdate>,
    ) -> Result<(), StoreError> {
        self.inner.swarm_append_items(rows, progress).await
    }

    async fn swarm_items_after(
        &self,
        logical_id: &str,
        after: u64,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner.swarm_items_after(logical_id, after, limit).await
    }

    async fn swarm_items_before(
        &self,
        logical_id: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner
            .swarm_items_before(logical_id, before, limit)
            .await
    }

    async fn swarm_item_page(
        &self,
        logical_id: &str,
        order: ItemOrder,
        after: Option<u64>,
        limit: u32,
    ) -> Result<SwarmItemPage, StoreError> {
        self.inner
            .swarm_item_page(logical_id, order, after, limit)
            .await
    }

    async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError> {
        self.inner.swarm_last_seq(logical_id).await
    }

    async fn swarm_get_item(
        &self,
        logical_id: &str,
        item_id: &str,
    ) -> Result<Option<SwarmItemRow>, StoreError> {
        self.inner.swarm_get_item(logical_id, item_id).await
    }

    async fn swarm_put_input(&self, row: SwarmInputRow) -> Result<InputPut, StoreError> {
        self.inner.swarm_put_input(row).await
    }

    async fn swarm_get_input(
        &self,
        logical_id: &str,
        input_id: &str,
    ) -> Result<Option<SwarmInputRow>, StoreError> {
        self.inner.swarm_get_input(logical_id, input_id).await
    }

    async fn swarm_put_binding(&self, row: SwarmBindingRow) -> Result<(), StoreError> {
        if self.store_then_fail {
            self.inner.swarm_put_binding(row).await?;
        }
        Err(StoreError::Unavailable(
            "binding write outcome lost".to_owned(),
        ))
    }

    async fn swarm_get_binding(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SwarmBindingRow>, StoreError> {
        self.inner.swarm_get_binding(logical_env_id).await
    }

    async fn swarm_environment_in_use(&self, logical_env_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_environment_in_use(logical_env_id).await
    }

    async fn swarm_delete_binding_if_unreferenced(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_delete_binding_if_unreferenced(logical_env_id)
            .await
    }

    async fn swarm_list_bindings(
        &self,
        after: Option<&str>,
        order: ItemOrder,
        limit: u32,
    ) -> Result<Vec<SwarmBindingRow>, StoreError> {
        self.inner.swarm_list_bindings(after, order, limit).await
    }

    async fn swarm_upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_turn(row).await
    }

    async fn swarm_record_turn_usage(
        &self,
        logical_id: &str,
        turn_id: &str,
        created_at: i64,
        started_at: Option<i64>,
        usage: &serde_json::Value,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_record_turn_usage(logical_id, turn_id, created_at, started_at, usage)
            .await
    }

    async fn swarm_get_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_get_turn(logical_id, turn_id).await
    }

    async fn swarm_turn_page(
        &self,
        logical_id: &str,
        window: &TurnsWindow,
    ) -> Result<Vec<SwarmTurnRow>, StoreError> {
        self.inner.swarm_turn_page(logical_id, window).await
    }

    async fn swarm_session_usage_turns(
        &self,
        logical_id: &str,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_session_usage_turns(logical_id, limit)
            .await
    }

    async fn swarm_turn_usage_window(
        &self,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_turn_usage_window(start_at, end_at, limit)
            .await
    }

    async fn swarm_close_open_turns(
        &self,
        logical_id: &str,
        status: peri_swarm::domain::TurnStatus,
        completed_at: i64,
        error: Option<Value>,
    ) -> Result<u64, StoreError> {
        self.inner
            .swarm_close_open_turns(logical_id, status, completed_at, error)
            .await
    }

    async fn swarm_has_open_turn(&self, logical_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_has_open_turn(logical_id).await
    }
}

fn assert_no_private_fields(value: &Value) {
    match value {
        Value::Object(object) => {
            for (key, nested) in object {
                for private in [
                    "workspacePath",
                    "sandboxId",
                    "runId",
                    "mcpUrl",
                    "workspace_path",
                    "sandbox_id",
                    "logicalEnvId",
                ] {
                    assert_ne!(key, private, "official response leaked {private}: {value}");
                }
                assert_no_private_fields(nested);
            }
        }
        Value::Array(values) => {
            for nested in values {
                assert_no_private_fields(nested);
            }
        }
        _ => {}
    }
}

// ── tests ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn create_environment_returns_the_official_shape_and_persists_the_identity() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let environment = &value;
    let env_id = environment["id"].as_str().expect("environment id");
    assert_eq!(environment["object"], json!("agent.environment"));
    assert_eq!(environment["type"], json!("openai_hosted"));
    assert_eq!(environment["status"], json!("pending"));
    assert_eq!(environment["files"], json!([]));
    assert_eq!(environment["plugins"], json!([]));
    assert_eq!(environment["skills"], json!([]));
    assert!(environment.get("error").is_none(), "{environment}");
    assert_no_private_fields(&value);

    let suffix = env_id.strip_prefix("env_").expect("env_ prefix");
    Uuid::parse_str(suffix).expect("environment id is a UUID");

    let reserves = stub.reserves.lock().clone();
    assert_eq!(reserves.len(), 1, "{reserves:?}");
    assert_eq!(reserves[0].body["logicalEnvId"], json!(env_id));
    assert_eq!(reserves[0].body["lazy"], json!(true));
    assert_eq!(
        reserves[0].authorization,
        Some(format!("Bearer {OUTER_TOKEN}"))
    );

    let binding = harness
        .store
        .swarm_get_binding(env_id)
        .await
        .expect("get binding")
        .expect("binding row");
    assert_eq!(binding.logical_id, "");
    assert_eq!(binding.sandbox_id, BunStub::sandbox_id_for(env_id));
    assert_eq!(
        binding.workspace_path,
        root.path()
            .join(&binding.sandbox_id)
            .join("workspace")
            .to_string_lossy()
            .into_owned()
    );
    assert_eq!(
        binding.sandbox_root,
        PathBuf::from(&binding.workspace_path)
            .parent()
            .expect("parent")
            .to_string_lossy()
            .into_owned()
    );
    assert!(!binding.last_used_at.is_empty());
}

#[tokio::test]
async fn a_committed_binding_survives_a_lost_write_acknowledgement() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let store = Arc::new(BindingFaultStore {
        inner: MemorySwarmStore::new(),
        store_then_fail: true,
    });
    let harness = Harness::with_store(Some(&bun_url), store.clone());

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let env_id = value["id"].as_str().expect("environment id");
    assert!(
        store
            .inner
            .swarm_get_binding(env_id)
            .await
            .expect("get binding")
            .is_some(),
        "the row committed before the error"
    );
    assert!(
        stub.deletes.lock().is_empty(),
        "a committed binding must keep its reservation"
    );
}

#[tokio::test]
async fn a_binding_that_never_committed_releases_the_reservation() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let store = Arc::new(BindingFaultStore {
        inner: MemorySwarmStore::new(),
        store_then_fail: false,
    });
    let harness = Harness::with_store(Some(&bun_url), store.clone());

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{value}");
    assert_eq!(value["error"]["code"], json!("upstream_unavailable"));

    let deletes = stub.deletes.lock().clone();
    assert_eq!(deletes.len(), 1, "{deletes:?}");
    assert!(
        deletes[0].starts_with("/v1/sandboxes/env_"),
        "{}",
        deletes[0]
    );
    assert!(deletes[0].ends_with("?deleteData=true"), "{}", deletes[0]);
    assert!(
        store
            .inner
            .swarm_list_bindings(None, ItemOrder::Asc, 10)
            .await
            .expect("list bindings")
            .is_empty(),
        "nothing was stored"
    );
}

#[tokio::test]
async fn empty_official_collections_are_no_ops() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .create_environment(json!({
            "environment": {
                "type": "openai_hosted",
                "files": [],
                "setup_commands": [],
                "packages": [],
                "network": {},
                "env": {},
                "skills": [],
                "plugins": [],
                "vault_ids": [],
                "capability_directories": [],
                "desktop": {},
                "environment_template_id": null,
                "container_size": null
            }
        }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(stub.reserves.lock().len(), 1);
}

#[tokio::test]
async fn populated_official_fields_are_refused_with_the_field_path() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let fields = [
        ("files", json!(["a.txt"])),
        ("setup_commands", json!(["npm install"])),
        ("packages", json!(["ripgrep"])),
        ("network", json!({ "allow": ["example.com"] })),
        ("env", json!({ "KEY": "value" })),
        ("skills", json!([{ "name": "skill" }])),
        ("plugins", json!([{ "name": "plugin" }])),
        ("vault_ids", json!(["vault_1"])),
        ("capability_directories", json!(["/caps"])),
        ("desktop", json!({ "width": 1280 })),
        ("environment_template_id", json!("tpl_1")),
        ("container_size", json!("large")),
    ];
    for (field, value) in fields {
        let (status, body) = harness
            .create_environment(json!({
                "environment": { "type": "openai_hosted", field: value }
            }))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {body}");
        assert_eq!(
            body["error"]["code"],
            json!("unsupported_environment_field")
        );
        assert_eq!(
            body["error"]["details"]["param"],
            json!(format!("environment.{field}"))
        );
    }
    assert_eq!(stub.reserves.lock().len(), 0, "no reservation leaked");

    let (status, body) = harness
        .create_environment(json!({
            "environment": { "type": "openai_hosted", "unknown": true }
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("unknown_field"));
    assert_eq!(
        body["error"]["details"]["field"],
        json!("environment.unknown")
    );

    let (status, body) = harness
        .create_environment(json!({
            "environment": { "type": "openai_hosted" },
            "extra": true
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("unknown_field"));
}

#[tokio::test]
async fn a_self_hosted_environment_is_refused() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "self_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_environment"));
    assert_eq!(value["error"]["details"]["received"], json!("self_hosted"));
    assert_eq!(stub.reserves.lock().len(), 0);
}

#[tokio::test]
async fn an_unknown_environment_is_404() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, _stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments/env_missing", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(value["error"]["code"], json!("unknown_environment"));
    assert_eq!(value["error"]["details"]["received"], json!("env_missing"));
}

#[tokio::test]
async fn retrieve_projects_the_bridge_state() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let reserved = harness.create_default_environment().await;
    let ready = harness.create_default_environment().await;
    let stopped = harness.create_default_environment().await;
    let failed = harness.create_default_environment().await;
    stub.set_state(&ready, "ready", None);
    stub.set_state(&stopped, "stopped", None);
    stub.set_state(
        &failed,
        "failed",
        Some(json!({
            "code": "start_failed",
            "message": "EACCES: permission denied, mkdir '/var/lib/peri-sandbox/s/sbx_secret/workspace'"
        })),
    );

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{reserved}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("pending"));
    assert!(value.get("error").is_none(), "{value}");

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{ready}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("ready"));
    assert_no_private_fields(&value);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{stopped}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("suspended"));

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{failed}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("failed"));
    assert_eq!(value["error"]["code"], json!("start_failed"));
    // The bridge message carries a workspace path; the public projection keeps
    // the code and replaces the text with a fixed reason.
    assert_eq!(
        value["error"]["message"],
        json!("sandbox provider reported a failure")
    );
    assert!(
        !value.to_string().contains("/var/lib/peri-sandbox"),
        "{value}"
    );

    let observes = stub.observes.lock().clone();
    assert!(observes.len() >= 4);
    assert!(observes
        .iter()
        .all(|call| call.authorization == Some(format!("Bearer {OUTER_TOKEN}"))));
    for call in &observes {
        let (prefix, observed_id) = call.path.rsplit_once('/').expect("observation path");
        assert_eq!(prefix, "/v1/sandboxes");
        assert!(
            [
                reserved.as_str(),
                ready.as_str(),
                stopped.as_str(),
                failed.as_str()
            ]
            .contains(&observed_id),
            "unexpected observation {observed_id}"
        );
    }
}

#[tokio::test]
async fn list_paginates_in_the_requested_order() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, _stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let mut created = Vec::new();
    for _ in 0..3 {
        created.push(harness.create_default_environment().await);
    }
    created.sort();

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?limit=2&order=asc",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["object"], json!("list"));
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, created[..2]);
    assert_eq!(value["first_id"], json!(created[0]));
    assert_eq!(value["last_id"], json!(created[1]));
    assert_eq!(value["has_more"], json!(true));
    assert_no_private_fields(&value);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!(
                "/v1/agents/environments?limit=2&order=asc&after={}",
                created[1]
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, created[2..]);
    assert_eq!(value["has_more"], json!(false));

    let mut descending = created.clone();
    descending.reverse();
    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?limit=2&order=desc",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let ids: Vec<&str> = value["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, descending[..2]);
}

#[tokio::test]
async fn list_accepts_the_official_hosting_filter_and_rejects_a_bad_window() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, _stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?type=openai_hosted",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["object"], json!("list"));

    let (status, value) = harness
        .request(
            Method::GET,
            "/v1/agents/environments?type=self_hosted",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_environment"));

    for query in ["limit=0", "limit=101", "order=sideways", "cursor=abc"] {
        let (status, value) = harness
            .request(
                Method::GET,
                &format!("/v1/agents/environments?{query}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {value}");
        assert_eq!(value["error"]["code"], json!("invalid_query"), "{query}");
    }
}

#[tokio::test]
async fn a_prewarmed_environment_attaches_to_a_session() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let env_id = harness.create_default_environment().await;
    let (status, value) = harness
        .create_session(
            "agent-attach",
            json!({
                "environment": {
                    "type": "openai_hosted",
                    "environment_id": env_id
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(value["environment"]["id"], json!(env_id));

    let binding = harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .expect("get binding")
        .expect("binding row");
    assert_eq!(binding.logical_id, "agent-attach");
    assert_eq!(stub.reserves.lock().len(), 2, "create + attach reserve");
}

#[tokio::test]
async fn a_lost_bridge_environment_is_failed_with_sandbox_not_found() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let env_id = harness.create_default_environment().await;
    stub.lose(&env_id);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("failed"));
    assert_eq!(value["error"]["code"], json!("sandbox_not_found"));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments?limit=10", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["data"][0]["status"], json!("failed"));
    assert_eq!(
        value["data"][0]["error"]["code"],
        json!("sandbox_not_found")
    );
}

#[tokio::test]
async fn an_unreachable_bridge_is_503_for_retrieve_list_and_delete() {
    let harness = Harness::new(Some("http://127.0.0.1:9"));
    let env_id = format!("env_{}", Uuid::now_v7());
    let binding = peri_swarm::store::SwarmBindingRow {
        logical_env_id: env_id.clone(),
        logical_id: String::new(),
        sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
        workspace_path: "/tmp/sandboxes/sbx_test/workspace".to_owned(),
        sandbox_root: "/tmp/sandboxes/sbx_test".to_owned(),
        settings_profile: None,
        token_file: None,
        last_run_id: None,
        last_used_at: "2026-11-28T00:00:00Z".to_owned(),
    };
    harness
        .store
        .swarm_put_binding(binding)
        .await
        .expect("seed binding");

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("sandbox_bridge_unavailable"));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments?limit=10", None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("sandbox_bridge_unavailable"));

    let (status, value) = harness
        .request(
            Method::DELETE,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], "sandbox_bridge_unavailable");
    assert!(harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .unwrap()
        .is_some());
}

#[path = "openai_environments_delete_test.rs"]
mod delete_tests;

#[tokio::test]
async fn a_reserved_environment_that_has_run_projects_as_suspended() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let never_started = harness.create_default_environment().await;
    let reclaimed = harness.create_default_environment().await;
    // 桥的空闲回收只重置 reservation 的 state，`lastRunId` 保留。
    stub.set_state(&reclaimed, "reserved", None);
    stub.set_run_id(&reclaimed, Some("run_018f"));

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{never_started}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("pending"));

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{reclaimed}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value["status"],
        json!("suspended"),
        "reserved + runId 是「启动过且已回收」，不是「未启动」: {value}"
    );
    assert!(
        value.get("error").is_none(),
        "回收不是失败，不能伪造 error: {value}"
    );
    assert_no_private_fields(&value);
}

#[tokio::test]
async fn inline_files_are_written_through_the_bridge_and_listed_back() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
    let env_id = harness.create_default_environment().await;

    let (status, value) = harness
        .create_file(
            &env_id,
            json!({
                "type": "inline",
                "path": "/workspace/a.txt",
                "data": "aGVsbG8=",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value,
        json!({
            "environment_id": env_id,
            "object": "agent.environment.file",
            "path": "/workspace/a.txt",
            "size_bytes": 5,
        })
    );
    assert_no_private_fields(&value);

    let (status, value) = harness
        .create_file(
            &env_id,
            json!({
                "type": "inline",
                "path": "/workspace/b.txt",
                "data": "d29ybGQ=",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (status, value) = harness
        .create_file(
            &env_id,
            json!({
                "type": "inline",
                "path": "/workspace/notes/c.txt",
                "data": "",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["size_bytes"], json!(0), "空文件也是合法写入");

    let writes = stub.file_writes.lock().clone();
    assert_eq!(writes.len(), 3);
    assert_eq!(writes[0].logical_env_id, env_id);
    assert_eq!(writes[0].body["path"], json!("/workspace/a.txt"));
    assert_eq!(
        writes[0].body["data"],
        json!("aGVsbG8="),
        "线协议保持调用方的标准 base64 原文"
    );
    assert_eq!(
        writes[0].authorization,
        Some(format!("Bearer {OUTER_TOKEN}")),
        "文件面沿用外层 Bearer"
    );

    // 默认 desc + limit 20；这里显式 limit=2 验证排序与 has_more。
    let (status, page) = harness.list_files(&env_id, "?limit=2").await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let paths: Vec<&str> = page["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|entry| entry["path"].as_str().expect("path"))
        .collect();
    assert_eq!(
        paths,
        ["/workspace/notes/c.txt", "/workspace/b.txt"],
        "默认 order=desc: {page}"
    );
    assert_eq!(page["has_more"], json!(true));
    let next = page["next"].as_str().expect("next cursor").to_owned();

    let (status, page) = harness
        .list_files(&env_id, &format!("?limit=2&page={next}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let paths: Vec<&str> = page["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|entry| entry["path"].as_str().expect("path"))
        .collect();
    assert_eq!(paths, ["/workspace/a.txt"], "第二页不重不漏: {page}");
    assert_eq!(page["has_more"], json!(false));
    assert_eq!(page["next"], Value::Null);

    let (status, page) = harness
        .list_files(&env_id, "?limit=10&order=asc&path=/workspace/notes")
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["data"],
        json!([{
            "environment_id": env_id,
            "object": "agent.environment.file",
            "path": "/workspace/notes/c.txt",
            "size_bytes": 0,
        }]),
        "path 过滤只返回该目录下的条目"
    );

    let lists = stub.file_lists.lock().clone();
    assert_eq!(lists.len(), 3);
    assert_eq!(lists[0].logical_env_id, env_id);
    let first = &lists[0].query;
    assert!(first.contains(&("path".to_owned(), "/workspace".to_owned())));
    assert!(first.contains(&("limit".to_owned(), "2".to_owned())));
    assert!(first.contains(&("order".to_owned(), "desc".to_owned())));
    assert!(!first.iter().any(|(key, _)| key == "page"), "{first:?}");
    let second = &lists[1].query;
    assert!(
        second.contains(&("page".to_owned(), next.clone())),
        "page 原样透传给桥: {second:?}"
    );
    let third = &lists[2].query;
    assert!(third.contains(&("path".to_owned(), "/workspace/notes".to_owned())));
    assert!(third.contains(&("order".to_owned(), "asc".to_owned())));
    assert!(lists
        .iter()
        .all(|call| call.authorization == Some(format!("Bearer {OUTER_TOKEN}"))));
}

#[tokio::test]
async fn a_file_id_upload_is_a_422_that_names_the_contract_gap() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
    let env_id = harness.create_default_environment().await;

    let (status, value) = harness
        .create_file(
            &env_id,
            json!({
                "type": "file_id",
                "file_id": "file_123",
                "path": "/workspace/a.txt",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_contract"));
    assert_eq!(value["error"]["details"]["field"], json!("type"));
    assert_eq!(
        value["error"]["details"]["resource"],
        json!("environments.files")
    );
    assert_eq!(
        value["error"]["details"]["reason"],
        json!("files_api_unavailable")
    );
    assert!(stub.file_writes.lock().is_empty());
}

#[tokio::test]
async fn invalid_file_paths_are_refused_before_the_bridge() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
    let env_id = harness.create_default_environment().await;

    for path in [
        "/workspace",
        "/workspace/../etc/passwd",
        "/workspace/a//b",
        "/workspace/a/./b",
        "/workspace/a\\b",
        "/workspace/.codex/x",
        "/workspace/.managed-agents/x",
        "/workspace/.managed-agents-1/x",
        "/workspace/outputs",
        "/etc/passwd",
    ] {
        let (status, value) = harness
            .create_file(
                &env_id,
                json!({ "type": "inline", "path": path, "data": "" }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {value}");
        assert_eq!(value["error"]["code"], json!("invalid_request"), "{path}");
        assert_eq!(value["error"]["details"]["field"], json!("path"), "{path}");
    }
    assert!(stub.file_writes.lock().is_empty(), "非法路径不得到达桥");
    assert!(
        stub.files.lock().values().all(|entries| entries.is_empty()),
        "非法路径不会留下文件"
    );
}

#[tokio::test]
async fn an_unknown_environment_is_404_before_the_bridge_on_the_file_surface() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));

    let (status, value) = harness
        .create_file(
            "env_missing",
            json!({ "type": "inline", "path": "/workspace/a.txt", "data": "" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(value["error"]["code"], json!("unknown_environment"));
    assert_eq!(value["error"]["details"]["received"], json!("env_missing"));

    let (status, value) = harness.list_files("env_missing", "").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(value["error"]["code"], json!("unknown_environment"));
    assert!(stub.file_writes.lock().is_empty());
    assert!(stub.file_lists.lock().is_empty());
}

#[tokio::test]
async fn a_lost_bridge_environment_is_404_on_the_file_surface() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
    let env_id = harness.create_default_environment().await;
    stub.lose(&env_id);

    for (status, value) in [
        harness
            .create_file(
                &env_id,
                json!({ "type": "inline", "path": "/workspace/a.txt", "data": "" }),
            )
            .await,
        harness.list_files(&env_id, "").await,
    ] {
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        assert_eq!(value["error"]["code"], json!("unknown_environment"));
        assert_eq!(value["error"]["details"]["field"], json!("environment_id"));
        assert_eq!(
            value["error"]["details"]["reason"],
            json!("sandbox_not_found")
        );
        assert_eq!(value["error"]["details"]["received"], json!(env_id));
    }
}

#[tokio::test]
async fn an_unreachable_bridge_is_503_on_the_file_surface() {
    let harness = Harness::new(Some("http://127.0.0.1:9"));
    let env_id = format!("env_{}", Uuid::now_v7());
    harness
        .store
        .swarm_put_binding(peri_swarm::store::SwarmBindingRow {
            logical_env_id: env_id.clone(),
            logical_id: String::new(),
            sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
            workspace_path: "/tmp/sandboxes/sbx_test/workspace".to_owned(),
            sandbox_root: "/tmp/sandboxes/sbx_test".to_owned(),
            settings_profile: None,
            token_file: None,
            last_run_id: None,
            last_used_at: "2026-11-28T00:00:00Z".to_owned(),
        })
        .await
        .expect("seed binding");

    for (status, value) in [
        harness
            .create_file(
                &env_id,
                json!({ "type": "inline", "path": "/workspace/a.txt", "data": "" }),
            )
            .await,
        harness.list_files(&env_id, "").await,
    ] {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
        assert_eq!(value["error"]["code"], json!("sandbox_bridge_unavailable"));
        // 传输层分类取决于主机代理（拒连 vs 代理 5xx），只锁定「不可用」事实。
        assert!(
            matches!(
                value["error"]["details"]["reason"].as_str(),
                Some("unreachable" | "rejected" | "invalid_response")
            ),
            "{value}"
        );
    }
}

#[tokio::test]
async fn inline_data_above_four_mebibytes_is_413() {
    use base64::Engine as _;
    let root = tempfile::tempdir().expect("sandbox root");
    let (bun_url, stub) = start_bun_stub(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&bun_url));
    let env_id = harness.create_default_environment().await;
    let oversized = base64::engine::general_purpose::STANDARD.encode(vec![
        0u8;
        peri_swarm::domain::MAX_ENVIRONMENT_FILE_BYTES
            + 1
    ]);

    let (status, value) = harness
        .create_file(
            &env_id,
            json!({ "type": "inline", "path": "/workspace/big.bin", "data": oversized }),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{value}");
    assert_eq!(value["error"]["code"], json!("request_too_large"));
    assert_eq!(value["error"]["details"]["field"], json!("data"));
    assert!(stub.file_writes.lock().is_empty());
}
