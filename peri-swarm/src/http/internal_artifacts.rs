//! Internal artifact MCP surface: stateless Streamable HTTP JSON-RPC.
//!
//! One route on the root router (`POST /v1/internal/artifacts/mcp`) serves the
//! ACP host's per-session MCP client. It never uses the deployment Bearer guard:
//! a dedicated middleware verifies a per-session artifact token and the handler
//! takes the session only from those verified claims. Requests are pure JSON
//! (no SSE, no `Mcp-Session-Id`); notifications answer `202` with an empty body.
//!
//! `upload_artifact` reads a file from the session workspace and streams it to
//! [`crate::artifacts::ArtifactService::upload`]. `type=none` sessions read a
//! host file under `cwd`; hosted sessions stream a workspace-relative file from
//! the sandbox bound to the session environment without resolving host paths.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Extension, Request, State};
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::stream::{unfold, BoxStream};
use serde_json::{json, Map, Value};
use tokio::io::AsyncReadExt as _;

use super::AppState;
use crate::artifacts::mcp::{ArtifactMcpClaims, TOOL_NAME};
use crate::artifacts::ArtifactUpload;
use crate::domain::{EnvironmentKind, SwarmError};

/// Maximum JSON-RPC body accepted by the internal endpoint (1 MiB).
pub const MAX_MCP_BODY_BYTES: usize = 1024 * 1024;
/// Maximum workspace-relative path length in bytes.
const MAX_PATH_BYTES: usize = 4096;
/// Streaming read chunk for workspace files.
const READ_CHUNK_BYTES: usize = 64 * 1024;

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INVALID_REQUEST: i64 = -32600;
const PARSE_ERROR: i64 = -32700;

/// Authenticate the unique `Authorization: Bearer <token>` header, verify the
/// per-session token and attach the claims for the handler.
pub async fn guard(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    // Non-POST methods are not this route's contract; let the router answer
    // with its stated 405 instead of an authentication error.
    if request.method() != Method::POST {
        return next.run(request).await;
    }
    let Some(token) = bearer_token(request.headers()) else {
        return unauthorized();
    };
    let key = state.config().api_key.artifact_mcp_key();
    match key.verify(token) {
        Ok(claims) => {
            request.extensions_mut().insert(claims);
            next.run(request).await
        }
        Err(error) => {
            tracing::debug!(%error, "internal artifact MCP token rejected");
            unauthorized()
        }
    }
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next().filter(|_| values.next().is_none())?;
    let text = value.to_str().ok()?;
    let (scheme, token) = text.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || token.contains(char::is_whitespace)
    {
        return None;
    }
    Some(token)
}

fn unauthorized() -> Response {
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": {
                "type": "authentication_error",
                "code": "unauthorized",
                "message": "missing or invalid artifact token",
            }
        })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

/// `POST /v1/internal/artifacts/mcp`.
pub async fn mcp(
    State(state): State<AppState>,
    Extension(claims): Extension<ArtifactMcpClaims>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return body_rejection_response(rejection),
    };
    match handle_message(&state, &claims, &body).await {
        Outcome::Accepted => StatusCode::ACCEPTED.into_response(),
        Outcome::Reply(value) => (StatusCode::OK, Json(value)).into_response(),
    }
}

fn body_rejection_response(rejection: BytesRejection) -> Response {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({
                "error": {
                    "type": "invalid_request_error",
                    "code": "request_too_large",
                    "message": "request body exceeds 1 MiB",
                }
            })),
        )
            .into_response();
    }
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": {
                "type": "invalid_request_error",
                "code": "invalid_request",
                "message": "could not read the request body",
            }
        })),
    )
        .into_response()
}

enum Outcome {
    Accepted,
    Reply(Value),
}

async fn handle_message(state: &AppState, claims: &ArtifactMcpClaims, body: &[u8]) -> Outcome {
    let message: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => return Outcome::Reply(error_response(Value::Null, PARSE_ERROR, "Parse error")),
    };
    let Some(object) = message.as_object() else {
        return Outcome::Reply(error_response(
            Value::Null,
            INVALID_REQUEST,
            "Invalid Request",
        ));
    };
    let id_present = object.contains_key("id");
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    if id_present && !(id.is_null() || id.is_string() || id.is_number()) {
        return Outcome::Reply(error_response(
            Value::Null,
            INVALID_REQUEST,
            "Invalid Request",
        ));
    }
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Outcome::Reply(error_response(id, INVALID_REQUEST, "Invalid Request"));
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Outcome::Reply(error_response(id, INVALID_REQUEST, "Invalid Request"));
    };
    if !id_present {
        // Every notification (including `notifications/initialized`) is
        // accepted without a response body.
        return Outcome::Accepted;
    }
    let params = match object.get("params") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => {
            return Outcome::Reply(error_response(id, INVALID_PARAMS, "Invalid params"));
        }
    };
    match dispatch(state, claims, method, params).await {
        Ok(result) => Outcome::Reply(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })),
        Err(error) => Outcome::Reply(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": error.code, "message": error.message},
        })),
    }
}

struct RpcError {
    code: i64,
    message: &'static str,
}

impl RpcError {
    fn invalid_params(message: &'static str) -> Self {
        Self {
            code: INVALID_PARAMS,
            message,
        }
    }
}

fn error_response(id: Value, code: i64, message: &'static str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message},
    })
}

async fn dispatch(
    state: &AppState,
    claims: &ArtifactMcpClaims,
    method: &str,
    params: Option<&Map<String, Value>>,
) -> Result<Value, RpcError> {
    match method {
        "server/discover" => Ok(server_discover()),
        "initialize" => initialize(params),
        "notifications/initialized" => Ok(json!({})),
        "resources/list" => Ok(json!({"resources": []})),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": [tool_definition()]})),
        "tools/call" => call_tool(state, claims, params).await,
        _ => Err(RpcError {
            code: METHOD_NOT_FOUND,
            message: "Method not found",
        }),
    }
}

fn server_discover() -> Value {
    use crate::artifacts::mcp::{PROTOCOL_VERSION, SERVER_INFO_NAME, SERVER_VERSION};
    json!({
        "resultType": "complete",
        "supportedVersions": [PROTOCOL_VERSION],
        "capabilities": {"tools": {}},
        "ttlMs": 0,
        "cacheScope": "private",
        "_meta": {
            "io.modelcontextprotocol/serverInfo": {
                "name": SERVER_INFO_NAME,
                "version": SERVER_VERSION,
            }
        }
    })
}

fn initialize(params: Option<&Map<String, Value>>) -> Result<Value, RpcError> {
    use crate::artifacts::mcp::{PROTOCOL_VERSION, SERVER_INFO_NAME, SERVER_VERSION};
    let protocol_version = match params.and_then(|map| map.get("protocolVersion")) {
        None | Some(Value::Null) => PROTOCOL_VERSION,
        Some(Value::String(version)) => version.as_str(),
        Some(_) => {
            return Err(RpcError::invalid_params("protocolVersion must be a string"));
        }
    };
    Ok(json!({
        "protocolVersion": protocol_version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": SERVER_INFO_NAME, "version": SERVER_VERSION},
    }))
}

fn tool_definition() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Upload a file from the current session workspace as a session artifact.",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["path"],
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Workspace-relative path of the file to upload; absolute paths, backslashes, control characters and `.`/`..` segments are rejected."
                },
                "name": {
                    "type": "string",
                    "description": "Artifact name (1..=255 bytes); defaults to the file basename."
                },
                "source": {
                    "type": "string",
                    "description": "Artifact source label (1..=64 characters); defaults to `upload`."
                },
                "metadata": {
                    "type": "object",
                    "description": "Optional JSON object stored with the artifact (serialized at most 8 KiB)."
                },
                "idempotency_key": {
                    "type": "string",
                    "description": "Optional idempotency key (1..=128 characters); a retry replays the original artifact."
                }
            }
        }
    })
}

struct UploadArguments {
    path: String,
    name: Option<String>,
    source: Option<String>,
    metadata: Map<String, Value>,
    idempotency_key: Option<String>,
}

impl UploadArguments {
    fn parse(arguments: &Map<String, Value>) -> Result<Self, RpcError> {
        const ALLOWED: [&str; 5] = ["path", "name", "source", "metadata", "idempotency_key"];
        for key in arguments.keys() {
            if !ALLOWED.contains(&key.as_str()) {
                return Err(RpcError::invalid_params("unknown tool argument"));
            }
        }
        let Some(path) = arguments.get("path") else {
            return Err(RpcError::invalid_params("missing required argument: path"));
        };
        let Some(path) = path.as_str() else {
            return Err(RpcError::invalid_params("argument `path` must be a string"));
        };
        let name = optional_string(arguments, "name")?;
        let source = optional_string(arguments, "source")?;
        let idempotency_key = optional_string(arguments, "idempotency_key")?;
        let metadata = match arguments.get("metadata") {
            None => Map::new(),
            Some(Value::Object(map)) => map.clone(),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "argument `metadata` must be an object",
                ));
            }
        };
        Ok(Self {
            path: path.to_owned(),
            name,
            source,
            metadata,
            idempotency_key,
        })
    }
}

fn optional_string(
    arguments: &Map<String, Value>,
    name: &'static str,
) -> Result<Option<String>, RpcError> {
    match arguments.get(name) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(RpcError::invalid_params(match name {
            "name" => "argument `name` must be a string",
            "source" => "argument `source` must be a string",
            _ => "argument `idempotency_key` must be a string",
        })),
    }
}

async fn call_tool(
    state: &AppState,
    claims: &ArtifactMcpClaims,
    params: Option<&Map<String, Value>>,
) -> Result<Value, RpcError> {
    let params = params.ok_or_else(|| RpcError::invalid_params("params are required"))?;
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcError::invalid_params("tool name is required"));
    };
    if name != TOOL_NAME {
        return Err(RpcError::invalid_params("unknown tool"));
    }
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(RpcError::invalid_params("arguments must be an object")),
    };
    let request = UploadArguments::parse(&arguments)?;
    match upload_tool(state, claims, request).await {
        Ok(structured) => Ok(tool_success(structured)),
        Err(error) => Ok(tool_error(&error)),
    }
}

fn tool_success(structured: Value) -> Value {
    let text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".to_owned());
    json!({
        "resultType": "complete",
        "isError": false,
        "content": [{"type": "text", "text": text}],
        "structuredContent": structured,
    })
}

fn tool_error(error: &SwarmError) -> Value {
    let code = error.code().as_str();
    let message = error.message();
    json!({
        "resultType": "complete",
        "isError": true,
        "content": [{"type": "text", "text": format!("{code}: {message}")}],
        "structuredContent": {
            "error": {"code": code, "message": message}
        },
    })
}

async fn upload_tool(
    state: &AppState,
    claims: &ArtifactMcpClaims,
    request: UploadArguments,
) -> Result<Value, SwarmError> {
    let UploadArguments {
        path,
        name,
        source,
        metadata,
        idempotency_key,
    } = request;
    let segments = validate_relative_path(&path)?;
    let name = name.unwrap_or_else(|| segments.last().copied().unwrap_or_default().to_owned());
    let upload = ArtifactUpload::new(name, source, metadata, idempotency_key);
    upload.validate()?;
    let service = state
        .artifacts()
        .ok_or_else(|| SwarmError::storage_unavailable("upload_artifact"))?;
    let session = service.session_row(&claims.logical_id).await?;
    // Logical IDs can be reused after deletion. Never open the successor's
    // workspace (local or hosted) on authority of a prior root.
    if session.root_session_id != claims.root_session_id {
        return Err(SwarmError::unknown_agent(claims.logical_id.as_str()));
    }
    let open = async {
        let chunks: BoxStream<'static, Result<Bytes, std::io::Error>> =
            match session.environment.kind {
                EnvironmentKind::None => {
                    let cwd = session.cwd.clone();
                    let file =
                        tokio::task::spawn_blocking(move || open_workspace_file(&cwd, &path))
                            .await
                            .map_err(|error| {
                                tracing::warn!(%error, "workspace file task failed");
                                SwarmError::storage_unavailable("open_workspace_file")
                            })?
                            .map_err(map_fs_error)?;
                    let file = tokio::fs::File::from_std(file);
                    file_chunks(file)
                }
                EnvironmentKind::OpenAiHosted => {
                    let environment_id = session.environment.id.as_deref().ok_or_else(|| {
                        SwarmError::invalid_input("hosted session has no environment binding")
                    })?;
                    // Only the cleaned workspace-relative path crosses into the
                    // sandbox; host path resolution never runs for hosted sessions.
                    state
                        .service()
                        .download_environment_file(environment_id, &path)
                        .await?
                }
            };
        Ok(chunks)
    };
    let outcome = service
        .upload_for_session(&claims.logical_id, &session, &upload, open)
        .await?;
    let mut structured = serde_json::to_value(&outcome.artifact)
        .map_err(|_| SwarmError::storage_unavailable("upload_artifact"))?;
    if let Value::Object(map) = &mut structured {
        map.insert("replayed".to_owned(), Value::Bool(outcome.replayed));
    }
    Ok(structured)
}

fn validate_relative_path(path: &str) -> Result<Vec<&str>, SwarmError> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err(SwarmError::invalid_input(
            "path must be a non-empty workspace-relative path of at most 4096 bytes",
        ));
    }
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(SwarmError::invalid_input(
            "path must be a workspace-relative path without backslashes or control characters",
        ));
    }
    let mut segments = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(SwarmError::invalid_input(
                "path must not contain empty, `.` or `..` segments",
            ));
        }
        segments.push(segment);
    }
    Ok(segments)
}

// The caller has already rejected absolute paths, empty components, "." and
// "..". Keep the opened object through validation and streaming. Never reopen
// an inspected pathname, even when the final component is a regular file.
#[cfg(unix)]
fn open_workspace_file(cwd: &str, relative: &str) -> std::io::Result<std::fs::File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::OpenOptionsExt;

    let directory = libc::O_DIRECTORY | libc::O_NOFOLLOW;
    let mut current = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(directory)
        .open(cwd)?;
    let mut components = relative.split('/').peekable();
    while let Some(component) = components.next() {
        let name = CString::new(component)?;
        let mut flags =
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY;
        if components.peek().is_some() {
            flags |= directory;
        }
        // SAFETY: current and the NUL-terminated single component stay live
        // through openat. No creation flag is set, so no mode is needed.
        let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh descriptor; ownership moves once.
        current = unsafe { std::fs::File::from_raw_fd(fd) };
    }
    regular_file(current)
}

#[cfg(windows)]
fn open_workspace_file(cwd: &str, relative: &str) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    // Disallow delete sharing to pin every directory until the leaf opens.
    // Open reparse points themselves and reject them, including junctions.
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const REPARSE_POINT: u32 = 0x400;
    let mut path = std::path::PathBuf::from(cwd);
    let mut parents = Vec::new();
    let mut parts = relative.split('/');
    loop {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(&path)?;
        let meta = file.metadata()?;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let Some(part) = parts.next() else {
            return regular_file(file);
        };
        if !meta.is_dir() || part.contains(':') || part.ends_with(['.', ' ']) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        parents.push(file);
        path.push(part);
    }
}

#[cfg(not(any(unix, windows)))]
fn open_workspace_file(_: &str, _: &str) -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(any(unix, windows))]
fn regular_file(file: std::fs::File) -> std::io::Result<std::fs::File> {
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

fn map_fs_error(error: std::io::Error) -> SwarmError {
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
            SwarmError::invalid_input("file not found in the session workspace")
        }
        _ => {
            tracing::warn!(error = %error, "workspace path inspection failed");
            SwarmError::invalid_input("file is not accessible in the session workspace")
        }
    }
}

fn file_chunks(file: tokio::fs::File) -> BoxStream<'static, Result<Bytes, std::io::Error>> {
    Box::pin(unfold(file, |mut file| async move {
        let mut buffer = vec![0_u8; READ_CHUNK_BYTES];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((Ok(Bytes::from(buffer)), file))
            }
            Err(error) => Some((Err(error), file)),
        }
    }))
}

/// Re-exported so the router and callers share one route string.
pub const ROUTE_PATH: &str = crate::artifacts::mcp::ROUTE_PATH;

#[cfg(test)]
#[path = "internal_artifacts_test.rs"]
mod tests;
