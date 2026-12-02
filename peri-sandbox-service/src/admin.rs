//! 管理面路由：`GET /healthz`、`POST /v1/sandboxes`、`GET /v1/sandboxes/{id}`。
//!
//! 逐条对照 Bun `swarm/server.ts`：鉴权先于路由（`/v1`、`/sandboxes` 前缀在配置
//! token 时 401），`/healthz` 不鉴权；405 由每条路由自己的 fallback 生成并带
//! `Allow`；未匹配路径回 404 `not_found`。所有响应都是
//! `application/json; charset=utf-8` + `{error:{code,message}}`。
//!
//! S1 只实现 `reserve`/`describe`：`lazy:true` 只写绑定、不建目录、不起进程；
//! 非 lazy `POST`（`ensure`）与 `DELETE`（`close`）属于 S2，分别回
//! `501 not_implemented` 与 `405 Allow: GET`。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{OriginalUri, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{on, MethodFilter};
use axum::Router;
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{json, Value};

use crate::auth::ExpectedToken;
use crate::bindings::{derive_sandbox_id, workspace_path, Binding, BindingsStore};
use crate::errors::{ErrorCode, SwarmError};

/// 所有 JSON 响应（含错误体）固定的 content type。
pub const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";

/// 管理面 body 上限：与 Bun `Bun.serve` 的 `maxRequestBodySize` 同为 12 MiB。
const MAX_MANAGEMENT_BODY_BYTES: usize = 12 * 1024 * 1024;

/// Vault 逻辑环境 id 前缀；TCP 面一律拒绝。
const VAULT_ENV_PREFIX: &str = "env_vlt_";

/// 逻辑环境 id 的固定格式（URL 段与绑定键）。
const LOGICAL_ENV_ID_MAX: usize = 128;

/// `SwarmSandboxView.state`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxState {
    /// 已分配身份，从未启动。
    Reserved,
    /// 正在启动（S2）。
    Starting,
    /// 正在运行（S2）。
    Ready,
    /// 有 `runId` 的历史绑定，当前未运行。
    Stopped,
    /// 启动失败（S2）。
    Failed,
}

/// 失败摘要：只有启动或持久化失败才写入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SandboxFailure {
    /// 稳定错误码。
    pub code: String,
    /// 诊断消息。
    pub message: String,
}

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
    /// 运行中 provider 报告的 `serverInfo.version`；S1 恒为 `null`。
    pub provider_version: Option<String>,
}

/// 路由共享状态。
#[derive(Clone)]
pub struct AdminState {
    root: PathBuf,
    bindings: Arc<BindingsStore>,
    token: Option<ExpectedToken>,
    fallback_host: String,
    now: Arc<dyn Fn() -> String + Send + Sync>,
}

impl std::fmt::Debug for AdminState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdminState")
            .field("root", &self.root)
            .field("token", &self.token)
            .field("fallback_host", &self.fallback_host)
            .finish_non_exhaustive()
    }
}

impl AdminState {
    /// `fallback_host` 只在请求缺少 `Host` 头时用于拼 `mcpUrl` 的 origin。
    #[must_use]
    pub fn new(
        root: PathBuf,
        bindings: Arc<BindingsStore>,
        token: Option<ExpectedToken>,
        fallback_host: String,
    ) -> Self {
        Self {
            root,
            bindings,
            token,
            fallback_host,
            now: Arc::new(rfc3339_now),
        }
    }

    /// 注入时钟（测试用），避免 golden 断言依赖真实时间。
    #[must_use]
    pub fn with_now(mut self, now: impl Fn() -> String + Send + Sync + 'static) -> Self {
        self.now = Arc::new(now);
        self
    }
}

/// RFC3339 + 毫秒 + `Z`，与 JS `Date.toISOString()` 同形。
fn rfc3339_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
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
            // S1 没有 DELETE（close 在 S2）；`Allow` 随切片扩展。
            on(MethodFilter::GET, get_sandbox)
                .on(MethodFilter::HEAD, allow_get_only)
                .fallback(allow_get_only),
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
    match serde_json::to_string(&SandboxEnvelope { sandbox: view }) {
        Ok(body) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)],
            body,
        )
            .into_response(),
        Err(_) => SwarmError::new(
            ErrorCode::InternalError,
            "sandbox projection cannot be serialized",
        )
        .into_response(),
    }
}

/// `/healthz`：常量探针，不鉴权。
async fn healthz() -> Response {
    json_response(StatusCode::OK, json!({"status": "ok"}))
}

/// 兼容 Bun 的 `Allow: GET`（`/healthz` 与 S1 的沙箱投影）。
async fn allow_get_only() -> Response {
    method_not_allowed("GET")
}

/// 兼容 Bun 的 `Allow: POST`。
async fn allow_post_only() -> Response {
    method_not_allowed("POST")
}

async fn route_not_found() -> Response {
    SwarmError::new(ErrorCode::NotFound, "route not found.").into_response()
}

fn method_not_allowed(allow: &'static str) -> Response {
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
    if lazy != Some(true) {
        return SwarmError::new(
            ErrorCode::NotImplemented,
            "only lazy:true reservations are implemented in this build (S2 adds ensure).",
        )
        .into_response();
    }
    let origin = origin_of(&headers, &state.fallback_host);
    match reserve(&state, logical_env_id, &origin).await {
        Ok(view) => sandbox_response(&view),
        Err(error) => error.into_response(),
    }
}

/// `GET /v1/sandboxes/{id}`：从持久绑定投影 `reserved`/`stopped`。
///
/// 路径段从 `OriginalUri` 取原始字节再自行解码：Bun 用 `decodeURIComponent`，
/// 非法转义是 400 `invalid_request`，而 axum 的 `Path` 会把 `%zz` 原样留下。
async fn get_sandbox(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let raw_segment = uri.path().rsplit('/').next().unwrap_or_default();
    let Some(logical_env_id) = decode_uri_component(raw_segment) else {
        return invalid_request("logicalEnvId is not valid URL encoding.");
    };
    if let Err(error) = validate_logical_env_id(&logical_env_id) {
        return error.into_response();
    }
    if is_vault_logical_env_id(&logical_env_id) {
        return vault_refusal().into_response();
    }
    let origin = origin_of(&headers, &state.fallback_host);
    match state.bindings.get(&logical_env_id).await {
        Some(binding) => sandbox_response(&view_of(&logical_env_id, &binding, &origin)),
        None => {
            SwarmError::new(ErrorCode::SandboxNotFound, "sandbox is not running.").into_response()
        }
    }
}

/// 严格版 `decodeURIComponent`：`%XX` 必须是两位 hex，解码后必须是合法 UTF-8。
///
/// 任一条件不满足返回 `None`（Bun 的 `decodeURIComponent` 抛错）。
fn decode_uri_component(raw: &str) -> Option<String> {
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

/// 预留：只分配身份并持久化绑定。
///
/// 与 Bun `manager.reserve` 一致：已有 `reserved` 绑定直接回投影（不刷新
/// `lastUsedAt`）；`stopped` 绑定复用原 `sandboxId`/`workspacePath` 并清空
/// `lastRunId`，从而重新可启动（S2）。`<root>/<sandboxId>` 不创建。
async fn reserve(
    state: &AdminState,
    logical_env_id: &str,
    origin: &str,
) -> Result<SandboxView, SwarmError> {
    let existing = state.bindings.get(logical_env_id).await;
    if let Some(binding) = existing.as_ref() {
        if binding.last_run_id.is_none() {
            return Ok(view_of(logical_env_id, binding, origin));
        }
    }
    let (sandbox_id, workspace) = match existing {
        Some(binding) => (binding.sandbox_id, binding.workspace_path),
        None => {
            let sandbox_id = derive_sandbox_id(logical_env_id);
            let workspace = workspace_path(&state.root, &sandbox_id)?;
            (sandbox_id, workspace)
        }
    };
    let binding = Binding {
        sandbox_id,
        workspace_path: workspace,
        last_run_id: None,
        last_used_at: (state.now)(),
    };
    state
        .bindings
        .record(logical_env_id, binding.clone())
        .await?;
    Ok(view_of(logical_env_id, &binding, origin))
}

fn view_of(logical_env_id: &str, binding: &Binding, origin: &str) -> SandboxView {
    let stopped = binding.last_run_id.is_some();
    SandboxView {
        logical_env_id: logical_env_id.to_owned(),
        sandbox_id: binding.sandbox_id.clone(),
        state: if stopped {
            SandboxState::Stopped
        } else {
            SandboxState::Reserved
        },
        run_id: binding.last_run_id.clone(),
        workspace_path: binding.workspace_path.clone(),
        // 通过 `validate_logical_env_id` 的 id 只含 URL 安全字符，无需百分号编码。
        mcp_url: if stopped {
            None
        } else {
            Some(format!("{origin}/sandboxes/{logical_env_id}/mcp"))
        },
        last_used_at: binding.last_used_at.clone(),
        last_error: None,
        provider_version: None,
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

fn vault_refusal() -> SwarmError {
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
