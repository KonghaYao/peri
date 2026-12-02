//! HTTP client for the local Bun swarm sandbox service (S8a3a).
//!
//! The service contract consumed here is deliberately small:
//!
//! - `POST /v1/sandboxes` with `{"logicalEnvId": "...", "lazy": true}` returns
//!   `{"sandbox": {sandboxId, workspacePath, state, runId, ...}}` and never
//!   starts SRT. `state` is `reserved` for a fresh reservation and `ready` when
//!   the environment was already running.
//! - `GET /v1/sandboxes/{logicalEnvId}` observes one known environment. It is
//!   the only source of the live state; a `404` means the bridge lost the
//!   environment and is reported as [`SandboxClientError::NotFound`].
//! - the outer bearer token (when configured) is the only credential this
//!   client holds; the inner sandbox token stays inside the Bun process.
//!
//! The descriptor returned by [`BunSandboxClient::reserve`] is what the actor
//! turns into `session/new.mcpServers["workspace"]`; the public `mcpUrl` of the
//! sandbox is derived from the configured base URL so the injected entry can
//! only address the Bun bridge this deployment was configured with.

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use url::Url;

use crate::domain::{EnvironmentFilesWindow, OFFICIAL_WORKSPACE_ROOT};

mod native;

#[path = "seed.rs"]
mod seed;
pub(crate) use seed::SeededReservation;

const RESERVE_TIMEOUT: Duration = Duration::from_secs(10);
const RETRIEVE_TIMEOUT: Duration = Duration::from_millis(1500);
/// 文件写入与列表的独立上限：列表要在桥内扫描，不能沿用 retrieve 的短超时。
const FILE_TIMEOUT: Duration = Duration::from_secs(10);
const SANDBOX_ID_HEX_LEN: usize = 32;

/// Live state reported by the Bun bridge.
///
/// The bridge vocabulary is `reserved | starting | ready | stopped | failed`;
/// `stopping` is accepted defensively because a close is observable between
/// states. An unknown value is kept as [`SandboxBridgeState::Unknown`] instead
/// of being guessed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SandboxBridgeState {
    Reserved,
    Starting,
    Ready,
    Stopping,
    Stopped,
    Failed,
    Unknown,
}

impl SandboxBridgeState {
    #[must_use]
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("reserved") => Self::Reserved,
            Some("starting") => Self::Starting,
            Some("ready") => Self::Ready,
            Some("stopping") => Self::Stopping,
            Some("stopped") => Self::Stopped,
            Some("failed") => Self::Failed,
            _ => Self::Unknown,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

/// One bridge-reported failure. Never carries a token or a URL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxBridgeFailure {
    pub code: String,
    pub message: String,
}

/// Deployment-level Bun bridge configuration.
///
/// The token is the **outer** bearer token shared with the Bun service
/// (`PERI_SWARM_BUN_TOKEN` on the Bun side). It is never written to the Swarm
/// store and never rendered by `Debug`.
#[derive(Clone, Eq, PartialEq)]
pub struct SandboxClientConfig {
    pub base_url: Url,
    pub token: Option<String>,
}

impl std::fmt::Debug for SandboxClientConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SandboxClientConfig")
            .field("base_url", &self.base_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// One reserved environment as seen by the actor.
#[derive(Clone)]
pub struct SandboxMcpBinding {
    pub logical_env_id: String,
    pub sandbox_id: String,
    pub workspace_path: PathBuf,
    pub mcp_url: String,
    /// Outer Bun token used in the injected `Authorization` header.
    pub token: Option<String>,
}

impl std::fmt::Debug for SandboxMcpBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SandboxMcpBinding")
            .field("logical_env_id", &self.logical_env_id)
            .field("sandbox_id", &self.sandbox_id)
            .field("workspace_path", &self.workspace_path)
            .field("mcp_url", &self.mcp_url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Persisted identity plus the routing metadata of one reservation.
#[derive(Debug)]
pub struct SandboxReservation {
    pub binding: SandboxMcpBinding,
    pub run_id: Option<String>,
    pub last_used_at: Option<String>,
    /// Bridge state at reservation time (`reserved` for a lazy reservation).
    pub state: SandboxBridgeState,
}

/// One observation of a known logical environment.
///
/// Unlike [`SandboxReservation`] this is a read-only fact: it carries no token
/// and no derived MCP URL. `last_error` is the bridge's own failure record.
#[derive(Clone, Debug)]
pub struct SandboxObservation {
    pub logical_env_id: String,
    pub sandbox_id: String,
    pub state: SandboxBridgeState,
    pub run_id: Option<String>,
    pub workspace_path: PathBuf,
    pub last_error: Option<SandboxBridgeFailure>,
}

/// One file the bridge wrote or listed inside the environment workspace.
///
/// `path` is the official logical namespace (`/workspace/...`), never the
/// physical path under `workspacePath`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxFileEntry {
    pub path: String,
    pub size_bytes: u64,
}

/// One `TokenPage`-shaped page from `GET /v1/sandboxes/{id}/files`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxFilePage {
    pub data: Vec<SandboxFileEntry>,
    pub has_more: bool,
    pub next: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxClientError {
    /// Transport failure or timeout: no observation exists and the bridge must
    /// be treated as unavailable.
    #[error("sandbox bridge unavailable: {0}")]
    Unavailable(String),
    /// The bridge no longer knows this logical environment (`404`).
    #[error("sandbox bridge has no such environment")]
    NotFound,
    #[error("sandbox bridge returned HTTP {status}: {code}: {message}")]
    Rejected {
        status: u16,
        code: String,
        message: String,
    },
    #[error("sandbox bridge returned an invalid reservation: {0}")]
    Invalid(String),
}

impl SandboxClientError {
    fn transport(error: reqwest::Error) -> Self {
        Self::Unavailable(error.without_url().to_string())
    }

    pub(crate) fn warn(&self, operation: &str, environment_id: Option<&str>) {
        // 不记录桥返回的正文或 reqwest 错误内容：可能含凭证或 URL。
        let (reason, upstream_status) = match self {
            Self::Unavailable(_) => ("unreachable", None),
            Self::NotFound => ("not_found", Some(404)),
            Self::Rejected { status, .. } => ("rejected", Some(*status)),
            Self::Invalid(_) => ("invalid_response", None),
        };
        let environment_id = environment_id.filter(|id| is_valid_logical_env_id(id));
        tracing::warn!(
            operation,
            environment_id,
            reason,
            upstream_status,
            "sandbox bridge request failed"
        );
    }
}

/// Logical environment ids are exactly the Bun service's path/segment pattern.
#[must_use]
pub fn is_valid_logical_env_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    let Some(first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || bytes.len() > 128 {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn is_sandbox_id(value: &str) -> bool {
    value.strip_prefix("sbx_").is_some_and(|hex| {
        hex.len() == SANDBOX_ID_HEX_LEN
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SandboxView {
    logical_env_id: String,
    sandbox_id: String,
    #[serde(default)]
    state: Option<String>,
    // 外层区分键缺失和显式 null；只有会话 retrieve 要求该键存在。
    #[serde(default, deserialize_with = "present_run_id")]
    run_id: Option<Option<String>>,
    workspace_path: String,
    #[serde(default)]
    last_used_at: Option<String>,
    /// Present on the bridge's `GET` projection; `null` for a healthy entry.
    #[serde(default)]
    last_error: Option<SandboxFailureView>,
}

fn present_run_id<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct SandboxFailureView {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct ReserveResponse {
    sandbox: SandboxView,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

/// 桥的 files 线协议视图（§1.2 冻结形状）。字段名沿用桥的 camelCase。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SandboxFileView {
    path: String,
    size_bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SandboxFilePageView {
    data: Vec<SandboxFileView>,
    has_more: bool,
    #[serde(default)]
    next: Option<String>,
}

#[derive(Deserialize)]
struct SandboxFileEnvelope {
    file: SandboxFileView,
}

/// Client for the local Bun sandbox service.
#[derive(Clone)]
pub struct BunSandboxClient {
    config: SandboxClientConfig,
    http: reqwest::Client,
    seed_http: Option<reqwest::Client>,
    native_v1: bool,
}

impl std::fmt::Debug for BunSandboxClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BunSandboxClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl BunSandboxClient {
    #[must_use]
    pub fn new(config: SandboxClientConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(RESERVE_TIMEOUT)
            .build()
            .unwrap_or_default();
        let seed_http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok();
        Self {
            config,
            http,
            seed_http,
            native_v1: false,
        }
    }

    pub(crate) fn with_native_v1(mut self, enabled: bool) -> Self {
        self.native_v1 = enabled;
        self
    }

    pub(crate) fn is_native_v1(&self) -> bool {
        self.native_v1
    }

    #[must_use]
    pub fn config(&self) -> &SandboxClientConfig {
        &self.config
    }

    /// Reserve (or reuse) one logical environment without starting SRT.
    pub async fn reserve(
        &self,
        logical_env_id: &str,
    ) -> Result<SandboxReservation, SandboxClientError> {
        if self.native_v1 {
            return self.native_reserve(logical_env_id).await;
        }
        if !is_valid_logical_env_id(logical_env_id) {
            return Err(SandboxClientError::Invalid(format!(
                "logicalEnvId does not match [A-Za-z0-9][A-Za-z0-9._-]{{0,127}}: {logical_env_id}"
            )));
        }
        let url = format!(
            "{}/v1/sandboxes",
            self.config.base_url.as_str().trim_end_matches('/')
        );
        let request = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(json!({ "logicalEnvId": logical_env_id, "lazy": true }).to_string());
        let view = self.read_sandbox(request, false).await?;
        self.validate_reservation(logical_env_id, view)
    }

    /// Release one logical environment at the bridge.
    ///
    /// `delete_data` also removes the sandbox workspace. The create flow uses
    /// it to compensate a reservation whose binding row could not be written:
    /// the caller never learns the generated id, so nothing else could release
    /// that reservation later.
    pub async fn delete(
        &self,
        logical_env_id: &str,
        delete_data: bool,
    ) -> Result<(), SandboxClientError> {
        if self.native_v1 {
            if !delete_data {
                return self.close(logical_env_id).await;
            }
            let url = self.native_url(&native::sandbox_id(logical_env_id), "")?;
            self.send(self.http.delete(url), true).await?;
            return Ok(());
        }
        if !is_valid_logical_env_id(logical_env_id) {
            return Err(SandboxClientError::Invalid(format!(
                "logicalEnvId does not match [A-Za-z0-9][A-Za-z0-9._-]{{0,127}}: {logical_env_id}"
            )));
        }
        let url = format!(
            "{}/v1/sandboxes/{logical_env_id}?deleteData={delete_data}",
            self.config.base_url.as_str().trim_end_matches('/')
        );
        self.send(self.http.delete(url), true).await?;
        Ok(())
    }

    /// Observe one known logical environment.
    ///
    /// This is the only live-state read: a reserved environment is `reserved`,
    /// a started one is `ready`, and a closed one is `stopped`. A `404` is
    /// surfaced as [`SandboxClientError::NotFound`] so the caller can report a
    /// failed environment instead of inventing a state.
    pub async fn observe(
        &self,
        logical_env_id: &str,
    ) -> Result<SandboxObservation, SandboxClientError> {
        self.observe_request(logical_env_id, None).await
    }

    /// 只接受属于持久绑定的完整观察，用于会话 retrieve。
    pub(crate) async fn observe_detail(
        &self,
        logical_env_id: &str,
        sandbox_id: &str,
        workspace_path: &str,
    ) -> Result<SandboxObservation, SandboxClientError> {
        self.observe_request(logical_env_id, Some((sandbox_id, workspace_path)))
            .await
    }

    async fn observe_request(
        &self,
        logical_env_id: &str,
        expected_identity: Option<(&str, &str)>,
    ) -> Result<SandboxObservation, SandboxClientError> {
        if self.native_v1 {
            let id = expected_identity.map_or_else(
                || native::sandbox_id(logical_env_id),
                |(id, _)| id.to_owned(),
            );
            return self.native_observe(logical_env_id, &id).await;
        }
        let mut request = self.http.get(self.environment_url(logical_env_id)?);
        if expected_identity.is_some() {
            request = request.timeout(RETRIEVE_TIMEOUT);
        }
        let view = self
            .read_sandbox(request, expected_identity.is_some())
            .await?;
        if view.logical_env_id != logical_env_id {
            return Err(SandboxClientError::Invalid(format!(
                "observation returned logicalEnvId {} instead of {logical_env_id}",
                view.logical_env_id
            )));
        }
        if !is_sandbox_id(&view.sandbox_id) {
            return Err(SandboxClientError::Invalid(format!(
                "observation returned an invalid sandboxId: {}",
                view.sandbox_id
            )));
        }
        if let Some((sandbox_id, workspace_path)) = expected_identity {
            if view.sandbox_id != sandbox_id || view.workspace_path != workspace_path {
                return Err(SandboxClientError::Invalid(
                    "observation does not match the persisted sandbox identity".to_owned(),
                ));
            }
            if view.run_id.is_none() {
                return Err(SandboxClientError::Invalid(
                    "observation is missing runId".to_owned(),
                ));
            }
        }
        Ok(SandboxObservation {
            logical_env_id: logical_env_id.to_owned(),
            sandbox_id: view.sandbox_id,
            state: SandboxBridgeState::parse(view.state.as_deref()),
            run_id: view.run_id.flatten(),
            workspace_path: PathBuf::from(view.workspace_path),
            last_error: view.last_error.map(|error| SandboxBridgeFailure {
                code: error.code,
                message: error.message,
            }),
        })
    }

    /// 只停止环境，不请求删除工作区数据。
    pub async fn close(&self, logical_env_id: &str) -> Result<(), SandboxClientError> {
        if self.native_v1 {
            return self.native_stop(&native::sandbox_id(logical_env_id)).await;
        }
        let request = self
            .http
            .delete(self.environment_url(logical_env_id)?)
            .timeout(Duration::from_secs(2));
        self.send(request, true).await.map(|_| ())
    }

    pub(crate) async fn close_best_effort(&self, logical_env_id: &str, operation: &str) {
        if let Err(error) = self.close(logical_env_id).await {
            error.warn(operation, Some(logical_env_id));
        }
    }

    /// 写入（或覆盖）一个环境内文件。
    ///
    /// 线协议见设计 §1.2：`POST /v1/sandboxes/{id}/files` 的请求与响应都用
    /// 官方逻辑路径（`/workspace/...`）。桥负责路径校验、符号链接拒绝与原子
    /// 替换；网关不再跟随或重写路径。
    pub async fn write_file(
        &self,
        logical_env_id: &str,
        path: &str,
        data: &str,
    ) -> Result<SandboxFileEntry, SandboxClientError> {
        if self.native_v1 {
            return self.native_write_file(logical_env_id, path, data).await;
        }
        let request = self
            .http
            .post(self.files_url(logical_env_id)?)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .timeout(FILE_TIMEOUT)
            .body(json!({ "path": path, "data": data }).to_string());
        let bytes = self
            .send(request, true)
            .await?
            .bytes()
            .await
            .map_err(SandboxClientError::transport)?;
        let envelope = serde_json::from_slice::<SandboxFileEnvelope>(&bytes)
            .map_err(|error| SandboxClientError::Invalid(error.to_string()))?;
        if envelope.file.path != path {
            return Err(SandboxClientError::Invalid(format!(
                "file write returned path {} instead of {path}",
                envelope.file.path
            )));
        }
        Ok(SandboxFileEntry {
            path: envelope.file.path,
            size_bytes: envelope.file.size_bytes,
        })
    }

    /// 列出环境工作区内的普通文件（不透明游标由桥编码）。
    pub async fn list_files(
        &self,
        logical_env_id: &str,
        window: &EnvironmentFilesWindow,
    ) -> Result<SandboxFilePage, SandboxClientError> {
        if self.native_v1 {
            return self.native_list_files(logical_env_id, window).await;
        }
        let mut url = self.files_url(logical_env_id)?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair(
                "path",
                window.path.as_deref().unwrap_or(OFFICIAL_WORKSPACE_ROOT),
            );
            query.append_pair("limit", &window.limit.to_string());
            query.append_pair("order", window.order.as_str());
            if let Some(page) = window.page.as_deref() {
                query.append_pair("page", page);
            }
        }
        let request = self.http.get(url).timeout(FILE_TIMEOUT);
        let bytes = self
            .send(request, true)
            .await?
            .bytes()
            .await
            .map_err(SandboxClientError::transport)?;
        let page = serde_json::from_slice::<SandboxFilePageView>(&bytes)
            .map_err(|error| SandboxClientError::Invalid(error.to_string()))?;
        Ok(SandboxFilePage {
            data: page
                .data
                .into_iter()
                .map(|file| SandboxFileEntry {
                    path: file.path,
                    size_bytes: file.size_bytes,
                })
                .collect(),
            has_more: page.has_more,
            next: page.next,
        })
    }

    fn files_url(&self, logical_env_id: &str) -> Result<Url, SandboxClientError> {
        let mut url = self.environment_url(logical_env_id)?;
        let path = format!("{}/files", url.path().trim_end_matches('/'));
        url.set_path(&path);
        Ok(url)
    }

    fn environment_url(&self, logical_env_id: &str) -> Result<Url, SandboxClientError> {
        if !is_valid_logical_env_id(logical_env_id) {
            return Err(SandboxClientError::Invalid(
                "logicalEnvId does not match [A-Za-z0-9][A-Za-z0-9._-]{0,127}".to_owned(),
            ));
        }
        let mut url = self.config.base_url.clone();
        let path = format!(
            "{}/v1/sandboxes/{logical_env_id}",
            url.path().trim_end_matches('/')
        );
        url.set_path(&path);
        url.set_query(None);
        url.set_fragment(None);
        Ok(url)
    }

    async fn read_sandbox(
        &self,
        request: reqwest::RequestBuilder,
        require_not_found_code: bool,
    ) -> Result<SandboxView, SandboxClientError> {
        let bytes = self
            .send(request, require_not_found_code)
            .await?
            .bytes()
            .await
            .map_err(SandboxClientError::transport)?;
        serde_json::from_slice::<ReserveResponse>(&bytes)
            .map(|parsed| parsed.sandbox)
            .map_err(|error| SandboxClientError::Invalid(error.to_string()))
    }

    /// 发送已配置认证的请求；retrieve 和 close 需要桥的错误码来确认 404。
    async fn send(
        &self,
        mut request: reqwest::RequestBuilder,
        require_not_found_code: bool,
    ) -> Result<reqwest::Response, SandboxClientError> {
        if let Some(token) = self.config.token.as_deref() {
            request = request.bearer_auth(token);
        }
        let response = request
            .send()
            .await
            .map_err(SandboxClientError::transport)?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        if status == reqwest::StatusCode::NOT_FOUND && !require_not_found_code {
            return Err(SandboxClientError::NotFound);
        }
        let bytes = response
            .bytes()
            .await
            .map_err(SandboxClientError::transport)?;
        let (code, message) = serde_json::from_slice::<ErrorEnvelope>(&bytes).map_or_else(
            |_| native::read_problem(&bytes),
            |envelope| (envelope.error.code, envelope.error.message),
        );
        if status == reqwest::StatusCode::NOT_FOUND
            && matches!(code.as_str(), "sandbox_not_found" | "sandbox-not-found")
        {
            return Err(SandboxClientError::NotFound);
        }
        Err(SandboxClientError::Rejected {
            status: status.as_u16(),
            code,
            message,
        })
    }

    fn validate_reservation(
        &self,
        logical_env_id: &str,
        view: SandboxView,
    ) -> Result<SandboxReservation, SandboxClientError> {
        if view.logical_env_id != logical_env_id {
            return Err(SandboxClientError::Invalid(format!(
                "reservation returned logicalEnvId {} instead of {logical_env_id}",
                view.logical_env_id
            )));
        }
        if !is_sandbox_id(&view.sandbox_id) {
            return Err(SandboxClientError::Invalid(format!(
                "reservation returned an invalid sandboxId: {}",
                view.sandbox_id
            )));
        }
        if matches!(view.state.as_deref(), Some("failed")) {
            return Err(SandboxClientError::Rejected {
                status: 502,
                code: "sandbox_start_failed".to_owned(),
                message: "sandbox bridge reports a failed environment".to_owned(),
            });
        }
        let state = SandboxBridgeState::parse(view.state.as_deref());
        let mcp_url = format!(
            "{}/sandboxes/{logical_env_id}/mcp",
            self.config.base_url.as_str().trim_end_matches('/')
        );
        Url::parse(&mcp_url).map_err(|error| SandboxClientError::Invalid(error.to_string()))?;
        Ok(SandboxReservation {
            binding: SandboxMcpBinding {
                logical_env_id: logical_env_id.to_owned(),
                sandbox_id: view.sandbox_id,
                workspace_path: PathBuf::from(view.workspace_path),
                mcp_url,
                token: self.config.token.clone(),
            },
            run_id: view.run_id.flatten(),
            last_used_at: view.last_used_at,
            state,
        })
    }
}

#[cfg(test)]
#[path = "client_test.rs"]
mod tests;
