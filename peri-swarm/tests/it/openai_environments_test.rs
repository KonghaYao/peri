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

pub(super) fn settings_json(base_url: &str) -> String {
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

mod cases;
#[path = "openai_environments_delete_test.rs"]
mod delete_tests;
