//! 管理面路由：`GET /healthz`、`POST /v1/sandboxes`、`GET|DELETE /v1/sandboxes/{id}`、
//! `GET|POST /v1/sandboxes/{id}/files`。
//!
//! 逐条对照 Bun `swarm/server.ts`：鉴权先于路由（`/v1`、`/sandboxes` 前缀在配置
//! token 时 401），`/healthz` 不鉴权；405 由每条路由自己的 fallback 生成并带
//! `Allow`；未匹配路径回 404 `not_found`。所有响应都是
//! `application/json; charset=utf-8` + `{error:{code,message}}`。
//!
//! 预留、启动与关闭委托给 [`crate::lifecycle::Manager`]；文件桥读写在
//! [`crate::files`]；本文件只做 HTTP 形状、请求校验与投影。

use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{OriginalUri, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{on, MethodFilter};
use axum::Router;
use serde::Serialize;
use serde_json::{json, Value};

use crate::auth::ExpectedToken;
use crate::errors::{ErrorCode, SwarmError};
use crate::files::FileBridge;
use crate::lifecycle::Manager;
use crate::mcp::cold::ColdSnapshot;
use crate::mcp::proxy::McpProxy;

pub use crate::lifecycle::{SandboxDescription, SandboxFailure, SandboxState};

/// 所有 JSON 响应（含错误体）固定的 content type。
pub const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";

/// 管理面 body 上限：与 Bun `Bun.serve` 的 `maxRequestBodySize` 同为 12 MiB。
const MAX_MANAGEMENT_BODY_BYTES: usize = 12 * 1024 * 1024;

/// Vault 逻辑环境 id 前缀；TCP 面一律拒绝。
const VAULT_ENV_PREFIX: &str = "env_vlt_";

/// 逻辑环境 id 的固定格式（URL 段与绑定键）。
const LOGICAL_ENV_ID_MAX: usize = 128;

/// 管理面的沙箱投影；永不包含内层 token。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxView {
    /// 调用方的逻辑环境 id。
    pub logical_env_id: String,
    /// `sbx_` + 32 hex，按 `logicalEnvId` 派生并稳定复用。
    pub sandbox_id: String,
    /// 预留/运行状态。
    pub state: SandboxState,
    /// 最近一次运行的 run id；从未启动时为 `null`（显式写出）。
    pub run_id: Option<String>,
    /// `<root>/<sandboxId>/workspace`。
    pub workspace_path: String,
    /// MCP 入口；`state=stopped` 时为 `null`。
    pub mcp_url: Option<String>,
    /// 最近一次预留/使用的 RFC3339 时间戳。
    pub last_used_at: String,
    /// 启动/持久化失败摘要；成功与未知为 `null`。
    pub last_error: Option<SandboxFailure>,
    /// 运行中 provider 报告的 `serverInfo.version`；S2 恒为 `null`（S3 探测）。
    pub provider_version: Option<String>,
}

/// 路由共享状态。
#[derive(Clone)]
pub struct AdminState {
    manager: Arc<Manager>,
    token: Option<ExpectedToken>,
    fallback_host: String,
    cold: Arc<ColdSnapshot>,
    /// 文件桥写入的全局准入与每目标队列；生产进程只构造一个 router。
    files: Arc<FileBridge>,
}

impl std::fmt::Debug for AdminState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdminState")
            .field("manager", &self.manager)
            .field("token", &self.token)
            .field("fallback_host", &self.fallback_host)
            .field("cold", &self.cold)
            .finish_non_exhaustive()
    }
}

impl AdminState {
    /// `fallback_host` 只在请求缺少 `Host` 头时用于拼 `mcpUrl` 的 origin。
    #[must_use]
    pub fn new(manager: Arc<Manager>, token: Option<ExpectedToken>, fallback_host: String) -> Self {
        Self::with_cold_snapshot(
            manager,
            token,
            fallback_host,
            Arc::new(ColdSnapshot::empty()),
        )
    }

    /// 使用启动时缓存的冷态快照（`serve` 路径）。
    #[must_use]
    pub fn with_cold_snapshot(
        manager: Arc<Manager>,
        token: Option<ExpectedToken>,
        fallback_host: String,
        cold: Arc<ColdSnapshot>,
    ) -> Self {
        Self {
            manager,
            token,
            fallback_host,
            cold,
            files: Arc::new(FileBridge::default()),
        }
    }

    /// 文件桥（S4）与管理面共用同一 manager：只读根目录、绑定投影与生命周期状态。
    pub(crate) fn manager(&self) -> Arc<Manager> {
        Arc::clone(&self.manager)
    }

    /// 文件桥写入闸门（S5）：全局准入与每目标串行。
    pub(crate) fn file_bridge(&self) -> Arc<FileBridge> {
        Arc::clone(&self.files)
    }
}

/// 构造管理面 Router。
pub fn router(state: AdminState) -> Router {
    Router::new()
        .route(
            "/healthz",
            on(MethodFilter::GET, healthz)
                // axum 会把 HEAD 隐式接到 GET；Bun 只接受 GET。
                .on(MethodFilter::HEAD, allow_get_only)
                .fallback(allow_get_only),
        )
        .route(
            "/v1/sandboxes",
            on(MethodFilter::POST, post_sandboxes).fallback(allow_post_only),
        )
        .route(
            "/v1/sandboxes/{logical_env_id}",
            on(MethodFilter::GET, get_sandbox)
                .on(MethodFilter::DELETE, delete_sandbox)
                .on(MethodFilter::HEAD, allow_get_delete)
                .fallback(allow_get_delete),
        )
        .route(
            "/sandboxes/{logical_env_id}/mcp",
            on(MethodFilter::POST, mcp_proxy)
                .on(MethodFilter::GET, mcp_proxy)
                .on(MethodFilter::DELETE, mcp_proxy)
                .on(MethodFilter::HEAD, allow_mcp_methods)
                .fallback(allow_mcp_methods),
        )
        .route(
            "/v1/sandboxes/{logical_env_id}/files",
            on(MethodFilter::GET, crate::files::list_files)
                .on(MethodFilter::POST, crate::files::write_file)
                .on(MethodFilter::HEAD, crate::files::allow_files)
                .fallback(crate::files::allow_files),
        )
        .fallback(route_not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer,
        ))
        .with_state(state)
}

/// `{sandbox:…}` 响应信封。
///
/// 用结构体而不是 `json!`：`serde_json::Map` 默认按字典序，会打乱 Bun `JSON.stringify`
/// 的字段顺序，golden 对照就失去意义。
#[derive(Serialize)]
struct SandboxEnvelope<'a> {
    sandbox: &'a SandboxView,
}

fn sandbox_response(view: &SandboxView) -> Response {
    serialized_response(StatusCode::OK, &SandboxEnvelope { sandbox: view })
}

/// 以固定 content type 序列化成功响应；文件桥（S4）复用同一形状。
pub(crate) fn serialized_response<T: Serialize>(status: StatusCode, value: &T) -> Response {
    match serde_json::to_string(value) {
        Ok(body) => (status, [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)], body).into_response(),
        Err(_) => SwarmError::new(
            ErrorCode::InternalError,
            "response body cannot be serialized",
        )
        .into_response(),
    }
}

/// `DELETE` 成功体；字段顺序与 Bun 的 `JSON.stringify` 一致。
#[derive(Serialize)]
struct DeleteEnvelope {
    #[serde(rename = "logicalEnvId")]
    logical_env_id: String,
    closed: bool,
    #[serde(rename = "deletedData")]
    deleted_data: bool,
}

/// `/healthz`：常量探针，不鉴权。
async fn healthz() -> Response {
    json_response(StatusCode::OK, json!({"status": "ok"}))
}

/// 兼容 Bun 的 `Allow: GET`（`/healthz`）。
async fn allow_get_only() -> Response {
    method_not_allowed("GET")
}

/// `GET|DELETE /v1/sandboxes/{id}` 的 405 `Allow`。
async fn allow_get_delete() -> Response {
    method_not_allowed("GET, DELETE")
}

/// 兼容 Bun 的 `Allow: POST`。
async fn allow_post_only() -> Response {
    method_not_allowed("POST")
}

/// `/sandboxes/{id}/mcp` 的 405 `Allow`。
async fn allow_mcp_methods() -> Response {
    method_not_allowed("POST, GET, DELETE")
}

/// `POST|GET|DELETE /sandboxes/{id}/mcp`：先方法校验，再解码 id 与 Vault 拒绝。
async fn mcp_proxy(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
    request: Request,
) -> Response {
    let logical_env_id = match decode_mcp_id(&uri) {
        Ok(logical_env_id) => logical_env_id,
        Err(error) => return error.into_response(),
    };
    McpProxy::new(Arc::clone(&state.manager), Arc::clone(&state.cold))
        .handle(&logical_env_id, request)
        .await
}

/// 从 `/sandboxes/{id}/mcp` 取原始 id 段并做严格解码。
fn decode_mcp_id(uri: &axum::http::Uri) -> Result<String, SwarmError> {
    let raw_segment = uri
        .path()
        .strip_prefix("/sandboxes/")
        .and_then(|rest| rest.strip_suffix("/mcp"))
        .ok_or_else(|| SwarmError::new(ErrorCode::NotFound, "route not found."))?;
    let logical_env_id = decode_uri_component(raw_segment).ok_or_else(|| {
        SwarmError::new(
            ErrorCode::InvalidRequest,
            "logicalEnvId is not valid URL encoding.",
        )
    })?;
    validate_logical_env_id(&logical_env_id)?;
    if is_vault_logical_env_id(&logical_env_id) {
        return Err(vault_refusal());
    }
    Ok(logical_env_id)
}

async fn route_not_found() -> Response {
    SwarmError::new(ErrorCode::NotFound, "route not found.").into_response()
}

pub(crate) fn method_not_allowed(allow: &'static str) -> Response {
    let mut response =
        SwarmError::new(ErrorCode::MethodNotAllowed, "method not allowed.").into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static(allow));
    response
}

fn json_response(status: StatusCode, body: Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)],
        body.to_string(),
    )
        .into_response()
}

fn invalid_request(message: &'static str) -> Response {
    SwarmError::new(ErrorCode::InvalidRequest, message).into_response()
}

/// 鉴权先于路由：只有 `/healthz` 不在门禁前缀内。
async fn require_bearer(State(state): State<AdminState>, request: Request, next: Next) -> Response {
    let Some(token) = state.token.as_ref() else {
        return next.run(request).await;
    };
    let path = request.uri().path();
    let guarded = path == "/v1"
        || path.starts_with("/v1/")
        || path == "/sandboxes"
        || path.starts_with("/sandboxes/");
    if guarded {
        let header_value = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok());
        if !token.matches(header_value) {
            return SwarmError::new(ErrorCode::Unauthorized, "missing or invalid bearer token.")
                .into_response();
        }
    }
    next.run(request).await
}

/// `POST /v1/sandboxes`：body 校验顺序与 Bun 一致，`lazy:true` 走 reserve。
async fn post_sandboxes(
    State(state): State<AdminState>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let body = match read_json_body(request).await {
        Ok(body) => body,
        Err(error) => return error.into_response(),
    };
    let Some(object) = body.as_object() else {
        return invalid_request("request body must be a JSON object.");
    };
    let Some(logical_env_id) = object.get("logicalEnvId").and_then(Value::as_str) else {
        return invalid_request("logicalEnvId must be a string.");
    };
    let lazy = match object.get("lazy") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return invalid_request("lazy must be a boolean."),
    };
    if let Err(error) = validate_logical_env_id(logical_env_id) {
        return error.into_response();
    }
    if is_vault_logical_env_id(logical_env_id) {
        return vault_refusal().into_response();
    }
    let origin = origin_of(&headers, &state.fallback_host);
    let result = if lazy == Some(true) {
        state.manager.reserve(logical_env_id).await
    } else {
        state.manager.ensure(logical_env_id).await
    };
    match result {
        Ok(description) => {
            let provider_version = state.manager.provider_version(&description.logical_env_id);
            sandbox_response(&view_of(&description, &origin, provider_version))
        }
        Err(error) => error.into_response(),
    }
}

/// `GET /v1/sandboxes/{id}`：从生命周期投影 `reserved|starting|ready|stopped|failed`。
///
/// 路径段从 `OriginalUri` 取原始字节再自行解码：Bun 用 `decodeURIComponent`，
/// 非法转义是 400 `invalid_request`，而 axum 的 `Path` 会把 `%zz` 原样留下。
async fn get_sandbox(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let logical_env_id = match decode_sandbox_id(&uri) {
        Ok(logical_env_id) => logical_env_id,
        Err(error) => return error.into_response(),
    };
    match state.manager.describe(&logical_env_id).await {
        Some(description) => {
            let origin = origin_of(&headers, &state.fallback_host);
            let provider_version = state.manager.provider_version(&description.logical_env_id);
            sandbox_response(&view_of(&description, &origin, provider_version))
        }
        None => {
            SwarmError::new(ErrorCode::SandboxNotFound, "sandbox is not running.").into_response()
        }
    }
}

/// `DELETE /v1/sandboxes/{id}[?deleteData=true|false]`。
async fn delete_sandbox(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let logical_env_id = match decode_sandbox_id(&uri) {
        Ok(logical_env_id) => logical_env_id,
        Err(error) => return error.into_response(),
    };
    let delete_data = match parse_delete_data(uri.query()) {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    };
    match state.manager.close(&logical_env_id, delete_data).await {
        Ok(outcome) if !outcome.found => {
            SwarmError::new(ErrorCode::SandboxNotFound, "sandbox is not running.").into_response()
        }
        Ok(outcome) => serialized_response(
            StatusCode::OK,
            &DeleteEnvelope {
                logical_env_id,
                closed: outcome.closed,
                deleted_data: outcome.deleted_data,
            },
        ),
        Err(error) => error.into_response(),
    }
}

/// 路径最后一段的严格解码 + 固定 id/vault 校验。
fn decode_sandbox_id(uri: &axum::http::Uri) -> Result<String, SwarmError> {
    let raw_segment = uri.path().rsplit('/').next().unwrap_or_default();
    let logical_env_id = decode_uri_component(raw_segment).ok_or_else(|| {
        SwarmError::new(
            ErrorCode::InvalidRequest,
            "logicalEnvId is not valid URL encoding.",
        )
    })?;
    validate_logical_env_id(&logical_env_id)?;
    if is_vault_logical_env_id(&logical_env_id) {
        return Err(vault_refusal());
    }
    Ok(logical_env_id)
}

/// `deleteData`：缺省 false；只接受 `true`/`false`，其他值 400。
fn parse_delete_data(query: Option<&str>) -> Result<bool, SwarmError> {
    let invalid = || {
        SwarmError::new(
            ErrorCode::InvalidRequest,
            "deleteData must be true or false.",
        )
    };
    let Some(query) = query else {
        return Ok(false);
    };
    for pair in query.split('&') {
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode_form_component(raw_key) != "deleteData" {
            continue;
        }
        return match decode_form_component(raw_value).as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(invalid()),
        };
    }
    Ok(false)
}

/// `URLSearchParams` 风格的宽松解码：非法 `%` 原样保留，`+` 是空格。
pub(crate) fn decode_form_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            b'%' => {
                let high = bytes.get(index + 1).and_then(|byte| hex_value(*byte));
                let low = bytes.get(index + 2).and_then(|byte| hex_value(*byte));
                match (high, low) {
                    (Some(high), Some(low)) => {
                        decoded.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        decoded.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// 严格版 `decodeURIComponent`：`%XX` 必须是两位 hex，解码后必须是合法 UTF-8。
///
/// 任一条件不满足返回 `None`（Bun 的 `decodeURIComponent` 抛错）。文件桥（S4）
/// 用同一解码处理路径段，消息仍由调用方给。
pub(crate) fn decode_uri_component(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            decoded.push(high * 16 + low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

async fn read_json_body(request: Request) -> Result<Value, SwarmError> {
    let invalid = || SwarmError::new(ErrorCode::InvalidRequest, "request body must be JSON.");
    let bytes = to_bytes(request.into_body(), MAX_MANAGEMENT_BODY_BYTES)
        .await
        .map_err(|_| invalid())?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

fn view_of(
    description: &SandboxDescription,
    origin: &str,
    provider_version: Option<String>,
) -> SandboxView {
    let stopped = description.state == SandboxState::Stopped;
    SandboxView {
        logical_env_id: description.logical_env_id.clone(),
        sandbox_id: description.sandbox_id.clone(),
        state: description.state,
        run_id: description.run_id.clone(),
        workspace_path: description.workspace_path.clone(),
        // 通过 `validate_logical_env_id` 的 id 只含 URL 安全字符，无需百分号编码。
        mcp_url: if stopped {
            None
        } else {
            Some(format!(
                "{origin}/sandboxes/{}/mcp",
                description.logical_env_id
            ))
        },
        last_used_at: description.last_used_at.clone(),
        last_error: description.last_error.clone(),
        provider_version,
    }
}

/// `^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$`；消息固定。
pub fn validate_logical_env_id(value: &str) -> Result<(), SwarmError> {
    let bytes = value.as_bytes();
    let valid = (1..=LOGICAL_ENV_ID_MAX).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(SwarmError::new(
            ErrorCode::InvalidLogicalEnvId,
            "logicalEnvId must match [A-Za-z0-9][A-Za-z0-9._-]{0,127}.",
        ))
    }
}

/// Vault 专用环境 id；TCP 面在 reserve/describe 之前拒绝。
#[must_use]
pub fn is_vault_logical_env_id(value: &str) -> bool {
    value.starts_with(VAULT_ENV_PREFIX)
}

pub(crate) fn vault_refusal() -> SwarmError {
    SwarmError::new(
        ErrorCode::VaultRouteUnavailable,
        "vault environments are only reachable over the private vault socket.",
    )
}

/// 请求 origin：Bun 用 `new URL(request.url).origin`，这里取 `Host` 头（明文 TCP）。
fn origin_of(headers: &HeaderMap, fallback_host: &str) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_host);
    format!("http://{host}")
}

#[cfg(test)]
#[path = "admin_test.rs"]
mod tests;
