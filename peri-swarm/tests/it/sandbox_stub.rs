//! Native `peri-sandbox serve` v1 wire fixture shared by the OpenAI surface tests.
//!
//! The fixture implements exactly what [`peri_swarm::sandbox::SandboxClient`]
//! consumes: deterministic `sbx_` identity, `PUT`/`GET`/`DELETE` on one sandbox,
//! `POST .../start` and `POST .../stop`, the raw-byte file surface and the MCP
//! endpoint the injected `workspace` entry points at. Every view carries the
//! `x-peri-sandbox-workspace` header so the client can validate the workspace
//! path without trusting the response body.
//!
//! The fixture always reports the Unix service layout — `/var/lib/peri-sandbox/
//! sandboxes/{sandbox_id}/workspace` — independent of the host temp directory
//! passed to [`SandboxStub::start`]. The native service only runs on Unix, so
//! its header is always a POSIX absolute path; emitting that layout lets the
//! client's validation be exercised on Windows as well.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use parking_lot::Mutex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const WORKSPACE_HEADER: &str = "x-peri-sandbox-workspace";

/// sandbox id → (official path, content bytes)
type StubFileMap = HashMap<String, Vec<(String, Vec<u8>)>>;

#[derive(Clone, Debug)]
pub struct ReserveCall {
    pub path: String,
    pub body: Value,
    pub authorization: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ObserveCall {
    pub path: String,
    pub authorization: Option<String>,
}

#[derive(Clone, Debug)]
pub struct McpCall {
    pub path: String,
    pub authorization: Option<String>,
    pub method: String,
}

#[derive(Clone, Debug)]
pub struct FileWriteCall {
    pub sandbox_id: String,
    pub path: String,
    pub body: Vec<u8>,
    pub authorization: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FileListCall {
    pub sandbox_id: String,
    pub query: Vec<(String, String)>,
    pub authorization: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FileReadCall {
    pub sandbox_id: String,
    pub path: String,
    pub authorization: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct Sandbox {
    state: String,
    has_started: bool,
}

/// Per-sandbox response corruption used by the identity-validation cases.
#[derive(Clone, Debug, Default)]
pub struct Override {
    pub view_sandbox_id: Option<String>,
    pub workspace: Option<PathBuf>,
    pub omit_workspace_header: bool,
}

pub struct SandboxStub {
    /// Host temp directory supplied by the caller. Retained for call-site
    /// compatibility; the fixture ignores it and always reports the Unix
    /// service layout via [`SandboxStub::workspace_path_for`].
    #[allow(dead_code)]
    pub root: PathBuf,
    sandboxes: Mutex<HashMap<String, Sandbox>>,
    missing: Mutex<HashSet<String>>,
    overrides: Mutex<HashMap<String, Override>>,
    pub reserves: Mutex<Vec<ReserveCall>>,
    pub observes: Mutex<Vec<ObserveCall>>,
    pub deletes: Mutex<Vec<Uri>>,
    pub stops: Mutex<Vec<Uri>>,
    pub close_error: Mutex<Option<StatusCode>>,
    pub observation_error: Mutex<Option<StatusCode>>,
    pub mcp: Mutex<Vec<McpCall>>,
    /// sandbox id → (official path, content bytes)
    pub files: Mutex<StubFileMap>,
    pub file_writes: Mutex<Vec<FileWriteCall>>,
    pub file_lists: Mutex<Vec<FileListCall>>,
    pub file_reads: Mutex<Vec<FileReadCall>>,
    /// Non-success status for `GET .../file` used by the error-mapping cases.
    pub file_download_error: Mutex<Option<StatusCode>>,
}

impl SandboxStub {
    pub fn sandbox_id_for(logical_env_id: &str) -> String {
        let digest = Sha256::digest(format!("peri-sandbox-session:{logical_env_id}"));
        let hex: String = digest[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("sbx_{hex}")
    }

    /// Workspace path as the Unix `peri-sandbox` service reports it.
    pub fn workspace_path_for(sandbox_id: &str) -> PathBuf {
        PathBuf::from(format!(
            "/var/lib/peri-sandbox/sandboxes/{sandbox_id}/workspace"
        ))
    }

    fn workspace(&self, sandbox_id: &str) -> PathBuf {
        Self::workspace_path_for(sandbox_id)
    }

    fn register(&self, sandbox_id: &str) {
        self.sandboxes.lock().insert(
            sandbox_id.to_owned(),
            Sandbox {
                state: "stopped".to_owned(),
                has_started: false,
            },
        );
    }

    /// Overwrite the live state of one environment as the service would report it.
    pub fn set_state(&self, logical_env_id: &str, state: &str) {
        let id = Self::sandbox_id_for(logical_env_id);
        let mut sandboxes = self.sandboxes.lock();
        let sandbox = sandboxes.entry(id).or_default();
        sandbox.state = state.to_owned();
        if matches!(state, "ready" | "starting") {
            sandbox.has_started = true;
        }
    }

    /// Mark whether the sandbox ever started; `stopped` + never started reads as
    /// `reserved`, `stopped` after a start reads as a confirmed exit.
    pub fn set_started(&self, logical_env_id: &str, started: bool) {
        let id = Self::sandbox_id_for(logical_env_id);
        let mut sandboxes = self.sandboxes.lock();
        let sandbox = sandboxes.entry(id).or_default();
        sandbox.state = "stopped".to_owned();
        sandbox.has_started = started;
    }

    /// Forget one sandbox so `GET` answers `404`.
    pub fn lose(&self, logical_env_id: &str) {
        let id = Self::sandbox_id_for(logical_env_id);
        self.missing.lock().insert(id.clone());
        self.sandboxes.lock().remove(&id);
    }

    /// Register one sandbox and seed a workspace file for download cases.
    pub fn seed_file(&self, logical_env_id: &str, path: &str, content: &[u8]) {
        let id = Self::sandbox_id_for(logical_env_id);
        self.register(&id);
        let official = format!("/workspace/{path}");
        let mut files = self.files.lock();
        let entries = files.entry(id).or_default();
        match entries
            .iter_mut()
            .find(|(existing, _)| *existing == official)
        {
            Some(entry) => entry.1 = content.to_vec(),
            None => entries.push((official, content.to_vec())),
        }
    }

    pub fn set_override(&self, logical_env_id: &str, value: Override) {
        self.overrides
            .lock()
            .insert(Self::sandbox_id_for(logical_env_id), value);
    }

    pub fn clear_override(&self, logical_env_id: &str) {
        self.overrides
            .lock()
            .remove(&Self::sandbox_id_for(logical_env_id));
    }

    /// Current fixture state, formatted like the service view.
    pub fn view(&self, logical_env_id: &str) -> Option<Value> {
        let id = Self::sandbox_id_for(logical_env_id);
        let sandboxes = self.sandboxes.lock();
        let sandbox = sandboxes.get(&id)?;
        Some(json!({
            "sandbox_id": id,
            "state": sandbox.state,
            "has_started": sandbox.has_started,
        }))
    }

    pub fn mcp_methods(&self, path: &str) -> Vec<String> {
        self.mcp
            .lock()
            .iter()
            .filter(|call| call.path == path)
            .map(|call| call.method.clone())
            .collect()
    }

    pub fn handshake(&self, path: &str) -> Option<McpCall> {
        self.mcp
            .lock()
            .iter()
            .find(|call| {
                call.path == path
                    && (call.method == "server/discover" || call.method == "initialize")
            })
            .cloned()
    }

    fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
        (
            status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            Json(json!({
                "type": format!("urn:peri:sandbox:problem:{code}"),
                "title": status.canonical_reason().unwrap_or("Error"),
                "status": status.as_u16(),
                "detail": detail,
            })),
        )
            .into_response()
    }

    fn unavailable(&self, id: &str) -> Option<Response> {
        if self.missing.lock().contains(id) || !self.sandboxes.lock().contains_key(id) {
            return Some(Self::problem(
                StatusCode::NOT_FOUND,
                "sandbox-not-found",
                "sandbox does not exist",
            ));
        }
        None
    }

    fn view_response(&self, status: StatusCode, id: &str, host: Option<&str>) -> Response {
        let Some(sandbox) = self.sandboxes.lock().get(id).cloned() else {
            return Self::problem(
                StatusCode::NOT_FOUND,
                "sandbox-not-found",
                "sandbox does not exist",
            );
        };
        let overridden = self.overrides.lock().get(id).cloned().unwrap_or_default();
        let mut headers = HeaderMap::new();
        if !overridden.omit_workspace_header {
            let workspace = overridden.workspace.unwrap_or_else(|| self.workspace(id));
            let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(workspace.to_string_lossy().as_bytes());
            let Ok(value) = HeaderValue::from_str(&encoded) else {
                return Self::problem(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal-error",
                    "workspace header is not visible ASCII",
                );
            };
            headers.insert(WORKSPACE_HEADER, value);
        }
        let mcp_url = (sandbox.state == "ready").then(|| {
            format!(
                "http://{}/v1/sandboxes/{id}/mcp",
                host.unwrap_or("127.0.0.1")
            )
        });
        let body = json!({
            "sandbox_id": overridden.view_sandbox_id.unwrap_or_else(|| id.to_owned()),
            "profile": "default",
            "source": "peri-swarm",
            "state": sandbox.state,
            "has_started": sandbox.has_started,
            "mcp_url": mcp_url,
        });
        (status, headers, Json(body)).into_response()
    }
}

fn authorization(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn host(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
}

async fn create(
    State(stub): State<Arc<SandboxStub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if body["profile"] != json!("default") {
        return SandboxStub::problem(
            StatusCode::BAD_REQUEST,
            "invalid-request",
            "unknown sandbox profile",
        );
    }
    stub.reserves.lock().push(ReserveCall {
        path: format!("/v1/sandboxes/{id}"),
        body,
        authorization: authorization(&headers),
    });
    stub.register(&id);
    stub.view_response(StatusCode::CREATED, &id, host(&headers))
}

async fn describe(
    State(stub): State<Arc<SandboxStub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    stub.observes.lock().push(ObserveCall {
        path: format!("/v1/sandboxes/{id}"),
        authorization: authorization(&headers),
    });
    if let Some(status) = *stub.observation_error.lock() {
        return SandboxStub::problem(status, "sandbox-unavailable", "observation failed");
    }
    if let Some(response) = stub.unavailable(&id) {
        return response;
    }
    stub.view_response(StatusCode::OK, &id, host(&headers))
}

async fn start_handler(
    State(stub): State<Arc<SandboxStub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(response) = stub.unavailable(&id) {
        return response;
    }
    stub.set_native_state(&id, "ready");
    stub.view_response(StatusCode::OK, &id, host(&headers))
}

async fn stop(State(stub): State<Arc<SandboxStub>>, Path(id): Path<String>, uri: Uri) -> Response {
    stub.stops.lock().push(uri);
    if let Some(status) = *stub.close_error.lock() {
        return SandboxStub::problem(status, "sandbox-busy", "stop failed");
    }
    if let Some(response) = stub.unavailable(&id) {
        return response;
    }
    stub.set_native_state(&id, "stopped");
    StatusCode::NO_CONTENT.into_response()
}

async fn delete(
    State(stub): State<Arc<SandboxStub>>,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    stub.deletes.lock().push(uri);
    if let Some(status) = *stub.close_error.lock() {
        return SandboxStub::problem(status, "sandbox-busy", "delete failed");
    }
    if let Some(response) = stub.unavailable(&id) {
        return response;
    }
    stub.sandboxes.lock().remove(&id);
    StatusCode::NO_CONTENT.into_response()
}

async fn upload(
    State(stub): State<Arc<SandboxStub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let path = query.get("path").cloned().unwrap_or_default();
    stub.file_writes.lock().push(FileWriteCall {
        sandbox_id: id.clone(),
        path: path.clone(),
        body: body.to_vec(),
        authorization: authorization(&headers),
    });
    if let Some(response) = stub.unavailable(&id) {
        return response;
    }
    let official = format!("/workspace/{path}");
    let size = body.len() as u64;
    let mut files = stub.files.lock();
    let entries = files.entry(id).or_default();
    match entries
        .iter_mut()
        .find(|(existing, _)| *existing == official)
    {
        Some(entry) => entry.1 = body.to_vec(),
        None => entries.push((official, body.to_vec())),
    }
    Json(json!({ "path": path, "size_bytes": size })).into_response()
}

fn valid_relative_path(path: &str) -> bool {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return false;
    }
    path.split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

async fn download(
    State(stub): State<Arc<SandboxStub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let path = query.get("path").cloned().unwrap_or_default();
    stub.file_reads.lock().push(FileReadCall {
        sandbox_id: id.clone(),
        path: path.clone(),
        authorization: authorization(&headers),
    });
    if let Some(response) = stub.unavailable(&id) {
        return response;
    }
    if let Some(status) = *stub.file_download_error.lock() {
        return SandboxStub::problem(status, "download-failed", "download failed");
    }
    if !valid_relative_path(&path) {
        return SandboxStub::problem(
            StatusCode::BAD_REQUEST,
            "invalid-request",
            "expected a workspace-relative path",
        );
    }
    let official = format!("/workspace/{path}");
    let content = stub.files.lock().get(&id).and_then(|entries| {
        entries
            .iter()
            .find(|(existing, _)| *existing == official)
            .map(|(_, content)| content.clone())
    });
    match content {
        Some(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/octet-stream")],
            bytes,
        )
            .into_response(),
        None => SandboxStub::problem(
            StatusCode::NOT_FOUND,
            "file-not-found",
            "workspace file does not exist",
        ),
    }
}

async fn list(
    State(stub): State<Arc<SandboxStub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    let query = query_pairs(&uri);
    stub.file_lists.lock().push(FileListCall {
        sandbox_id: id.clone(),
        query: query.clone(),
        authorization: authorization(&headers),
    });
    if let Some(response) = stub.unavailable(&id) {
        return response;
    }
    let param = |name: &str| {
        query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let prefix = param("prefix").unwrap_or_default();
    let limit = param("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(20);
    let order = param("order").unwrap_or_else(|| "desc".to_owned());
    let cursor = param("cursor").map(|value| decode_cursor(&value));
    if cursor.is_none() && param("cursor").is_some() {
        return SandboxStub::problem(
            StatusCode::BAD_REQUEST,
            "invalid-request",
            "malformed list cursor",
        );
    }
    let mut entries: Vec<(String, u64)> = stub
        .files
        .lock()
        .get(&id)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(official, content)| {
            let relative = official.strip_prefix("/workspace/")?.to_owned();
            let in_prefix = prefix.is_empty()
                || relative == prefix
                || relative.starts_with(&format!("{prefix}/"));
            in_prefix.then_some((relative, content.len() as u64))
        })
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    if order == "desc" {
        entries.reverse();
    }
    if let Some(Some(after)) = cursor {
        entries.retain(|(path, _)| {
            if order == "asc" {
                path > &after
            } else {
                path < &after
            }
        });
    }
    let has_more = entries.len() > limit;
    entries.truncate(limit);
    let next_cursor = has_more.then(|| {
        let after = entries.last().expect("nonempty limited page").0.clone();
        encode_cursor(&after)
    });
    let items: Vec<Value> = entries
        .into_iter()
        .map(|(path, size)| json!({ "path": path, "size_bytes": size }))
        .collect();
    Json(json!({ "items": items, "next_cursor": next_cursor })).into_response()
}

async fn mcp(
    State(stub): State<Arc<SandboxStub>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let method = message["method"].as_str().unwrap_or_default().to_owned();
    stub.mcp.lock().push(McpCall {
        path: uri.path().to_owned(),
        authorization: authorization(&headers),
        method: method.clone(),
    });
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
                "serverInfo": {"name": "native-workspace-fixture", "version": "1.0.0"}
            }
        }),
        "server/discover" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "resultType": "complete",
                "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}, "resources": {}},
                "serverInfo": {"name": "native-workspace-fixture", "version": "1.0.0"},
                "ttlMs": 0,
                "cacheScope": "private"
            }
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"tools": [{
                "name": "lookup",
                "description": "native workspace lookup",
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

fn query_pairs(uri: &Uri) -> Vec<(String, String)> {
    uri.query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

fn encode_cursor(after: &str) -> String {
    after
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn decode_cursor(value: &str) -> Option<String> {
    if !value.len().is_multiple_of(2) || !value.is_ascii() {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

impl SandboxStub {
    fn set_native_state(&self, id: &str, state: &str) {
        if let Some(sandbox) = self.sandboxes.lock().get_mut(id) {
            sandbox.state = state.to_owned();
            if state == "ready" {
                sandbox.has_started = true;
            }
        }
    }

    /// Start the fixture and return its base URL and shared state.
    pub async fn start(root: PathBuf) -> (String, Arc<SandboxStub>) {
        let stub = Arc::new(SandboxStub {
            root,
            sandboxes: Mutex::new(HashMap::new()),
            missing: Mutex::new(HashSet::new()),
            overrides: Mutex::new(HashMap::new()),
            reserves: Mutex::new(Vec::new()),
            observes: Mutex::new(Vec::new()),
            deletes: Mutex::new(Vec::new()),
            stops: Mutex::new(Vec::new()),
            close_error: Mutex::new(None),
            observation_error: Mutex::new(None),
            mcp: Mutex::new(Vec::new()),
            files: Mutex::new(HashMap::new()),
            file_writes: Mutex::new(Vec::new()),
            file_lists: Mutex::new(Vec::new()),
            file_reads: Mutex::new(Vec::new()),
            file_download_error: Mutex::new(None),
        });
        let router = Router::new()
            .route(
                "/v1/sandboxes/{id}",
                put(create).get(describe).delete(delete),
            )
            .route("/v1/sandboxes/{id}/start", post(start_handler))
            .route("/v1/sandboxes/{id}/stop", post(stop))
            .route("/v1/sandboxes/{id}/files", get(list))
            .route("/v1/sandboxes/{id}/file", get(download).put(upload))
            .route("/v1/sandboxes/{id}/mcp", post(mcp))
            .route("/caller/mcp", post(mcp))
            .with_state(Arc::clone(&stub));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind sandbox fixture");
        let addr = listener.local_addr().expect("sandbox fixture addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}"), stub)
    }
}
