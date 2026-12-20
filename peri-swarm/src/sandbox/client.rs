//! HTTP client for the local Rust sandbox service (S8a3a, `peri-sandbox serve`).
//!
//! The service contract consumed here is deliberately small:
//!
//! - `PUT /v1/sandboxes/{sandboxId}` with `{"profile":"default",...}` registers
//!   (or reuses) the deterministic sandbox identity for one logical environment
//!   and returns a view without starting SRT.
//! - `GET /v1/sandboxes/{sandboxId}` observes one known sandbox. It is the only
//!   source of the live state; a `404` means the service lost the environment
//!   and is reported as [`SandboxClientError::NotFound`].
//! - `POST /v1/sandboxes/{sandboxId}/start` starts it, `POST .../stop` stops it
//!   and `PUT .../file`/`GET .../files` own the workspace file surface.
//! - the outer bearer token (when configured) is the only credential this
//!   client holds; the inner sandbox token stays inside the service.
//!
//! The descriptor returned by [`SandboxClient::reserve`] is what the actor turns
//! into `session/new.mcpServers["workspace"]`; the public `mcpUrl` of the
//! sandbox is derived from the configured base URL so the injected entry can
//! only address the sandbox service this deployment was configured with.

use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use futures::Stream;
use serde::Deserialize;
use url::Url;

use crate::domain::{EnvironmentFilesWindow, OFFICIAL_WORKSPACE_ROOT};

mod native;

const RESERVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Read-only health probe used by `check-config --probe`; it must not reserve
/// or start anything, so it gets its own short bound.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
/// Session retrieve can return the persisted view without a live observation.
const RETRIEVE_TIMEOUT: Duration = Duration::from_millis(1500);
/// 文件写入与列表的独立上限：列表要在服务内扫描，不能沿用 retrieve 的短超时。
const FILE_TIMEOUT: Duration = Duration::from_secs(10);
/// 会话删除触发的一次释放只在有限次数内重试；收据必须停在确定结果上。
const CLOSE_ATTEMPTS: u32 = 3;
const CLOSE_RETRY_BACKOFF: Duration = Duration::from_millis(100);

/// Live state reported by the sandbox service.
///
/// The service vocabulary is `reserved | starting | ready | stopped | failed`;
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

/// One service-reported failure. Never carries a token or a URL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxBridgeFailure {
    pub code: String,
    pub message: String,
}

/// Deployment-level sandbox service configuration.
///
/// The token is the **outer** bearer token shared with the Rust service
/// (`PERI_SWARM_BUN_TOKEN` on the service side, kept for compatibility). It is
/// never written to the Swarm store and never rendered by `Debug`.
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
    /// Outer service token used in the injected `Authorization` header.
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
    /// Service state at reservation time (`reserved` for a fresh reservation).
    pub state: SandboxBridgeState,
}

/// One observation of a known logical environment.
///
/// Unlike [`SandboxReservation`] this is a read-only fact: it carries no token
/// and no derived MCP URL. `last_error` is the service's own failure record.
#[derive(Clone, Debug)]
pub struct SandboxObservation {
    pub logical_env_id: String,
    pub sandbox_id: String,
    pub state: SandboxBridgeState,
    pub run_id: Option<String>,
    pub workspace_path: PathBuf,
    pub last_error: Option<SandboxBridgeFailure>,
}

/// One file the service wrote or listed inside the environment workspace.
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
    /// Transport failure or timeout: no observation exists and the service must
    /// be treated as unavailable.
    #[error("sandbox service unavailable: {0}")]
    Unavailable(String),
    /// The service no longer knows this sandbox (`404`).
    #[error("sandbox service has no such environment")]
    NotFound,
    #[error("sandbox service returned HTTP {status}: {code}: {message}")]
    Rejected {
        status: u16,
        code: String,
        message: String,
    },
    #[error("sandbox service returned an invalid reservation: {0}")]
    Invalid(String),
}

impl SandboxClientError {
    fn transport(error: reqwest::Error) -> Self {
        Self::Unavailable(error.without_url().to_string())
    }

    pub(crate) fn warn(&self, operation: &str, environment_id: Option<&str>) {
        // 不记录服务返回的正文或 reqwest 错误内容：可能含凭证或 URL。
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
            "sandbox service request failed"
        );
    }
}

/// Logical environment ids are exactly the service's path/segment pattern.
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

/// Client for the local Rust sandbox service.
#[derive(Clone)]
pub struct SandboxClient {
    config: SandboxClientConfig,
    http: reqwest::Client,
}

impl std::fmt::Debug for SandboxClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SandboxClient")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl SandboxClient {
    #[must_use]
    pub fn new(config: SandboxClientConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(RESERVE_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self { config, http }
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
        self.native_reserve(logical_env_id).await
    }

    /// Read-only reachability check (`GET {base}/healthz`, 3s).
    ///
    /// The service's `/healthz` is unauthenticated and constant; this probe
    /// deliberately sends no bearer and creates no environment. Only the
    /// transport/client setup errors remain, which is why callers can report a
    /// fixed reachable/unreachable fact without service text.
    pub async fn health(&self) -> Result<(), SandboxClientError> {
        let url = Url::parse(&format!(
            "{}/healthz",
            self.config.base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|error| SandboxClientError::Invalid(error.to_string()))?;
        let response = self
            .http
            .get(url)
            .timeout(HEALTH_TIMEOUT)
            .send()
            .await
            .map_err(SandboxClientError::transport)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(SandboxClientError::Rejected {
                status: response.status().as_u16(),
                code: "health_rejected".to_owned(),
                message: String::new(),
            })
        }
    }

    /// Release one logical environment at the service.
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
        if !delete_data {
            return self.close(logical_env_id).await;
        }
        let url = self.native_url(&native::sandbox_id(logical_env_id), "")?;
        self.send(self.http.delete(url)).await?;
        Ok(())
    }

    /// Observe one known logical environment.
    ///
    /// This is the only live-state read: a fresh reservation is `reserved`,
    /// a started one is `ready`, and a closed one is `stopped`. A `404` is
    /// surfaced as [`SandboxClientError::NotFound`] so the caller can report a
    /// failed environment instead of inventing a state.
    pub async fn observe(
        &self,
        logical_env_id: &str,
    ) -> Result<SandboxObservation, SandboxClientError> {
        self.native_observe(
            logical_env_id,
            &native::sandbox_id(logical_env_id),
            RESERVE_TIMEOUT,
        )
        .await
    }

    /// 只接受属于持久绑定的完整观察，用于会话 retrieve。
    pub(crate) async fn observe_detail(
        &self,
        logical_env_id: &str,
        sandbox_id: &str,
        workspace_path: &str,
    ) -> Result<SandboxObservation, SandboxClientError> {
        let observation = self
            .native_observe(logical_env_id, sandbox_id, RETRIEVE_TIMEOUT)
            .await?;
        if observation.workspace_path.as_os_str() != std::ffi::OsStr::new(workspace_path) {
            return Err(SandboxClientError::Invalid(
                "observation does not match the persisted sandbox identity".to_owned(),
            ));
        }
        Ok(observation)
    }

    /// 只停止环境，不请求删除工作区数据。
    pub async fn close(&self, logical_env_id: &str) -> Result<(), SandboxClientError> {
        self.native_stop(&native::sandbox_id(logical_env_id)).await
    }

    /// 删除会话后的释放：有界重试，服务的 `404` 视为已停止。
    ///
    /// 会话行一旦删除，停不掉的沙箱无法再经同一 DELETE 会话重试；调用方
    /// 只有在 `Ok` 后才能声称环境已释放，其余错误必须作为可恢复事实上报。
    pub(crate) async fn close_with_retry(
        &self,
        logical_env_id: &str,
    ) -> Result<(), SandboxClientError> {
        let mut last = None;
        for attempt in 1..=CLOSE_ATTEMPTS {
            match self.close(logical_env_id).await {
                Ok(()) | Err(SandboxClientError::NotFound) => return Ok(()),
                Err(error) => {
                    if attempt < CLOSE_ATTEMPTS {
                        tokio::time::sleep(CLOSE_RETRY_BACKOFF).await;
                    }
                    last = Some(error);
                }
            }
        }
        Err(last.expect("close_with_retry makes at least one attempt"))
    }

    pub(crate) async fn close_best_effort(&self, logical_env_id: &str, operation: &str) {
        if let Err(error) = self.close(logical_env_id).await {
            error.warn(operation, Some(logical_env_id));
        }
    }

    /// 写入（或覆盖）一个环境内文件。
    ///
    /// 线协议：`PUT /v1/sandboxes/{id}/file?path=` 的请求体是原始字节，响应
    /// 使用工作区相对路径。服务负责路径校验、符号链接拒绝与原子替换；网关
    /// 不再跟随或重写路径。
    pub async fn write_file(
        &self,
        logical_env_id: &str,
        path: &str,
        data: &str,
    ) -> Result<SandboxFileEntry, SandboxClientError> {
        self.native_write_file(logical_env_id, path, data).await
    }

    /// 列出环境工作区内的普通文件（不透明游标由服务编码）。
    pub async fn list_files(
        &self,
        logical_env_id: &str,
        window: &EnvironmentFilesWindow,
    ) -> Result<SandboxFilePage, SandboxClientError> {
        self.native_list_files(logical_env_id, window).await
    }

    /// 流式读取环境工作区内的一个文件。
    ///
    /// 线协议：`GET /v1/sandboxes/{id}/file?path=`，`path` 是工作区相对路径
    /// （空或以 `/` 开头由服务拒绝）；响应体是原始字节
    /// （`application/octet-stream`），这里不整体缓冲。
    pub async fn open_file(
        &self,
        logical_env_id: &str,
        path: &str,
    ) -> Result<
        impl Stream<Item = Result<Bytes, SandboxClientError>> + Send + 'static,
        SandboxClientError,
    > {
        self.native_open_file(&native::sandbox_id(logical_env_id), path)
            .await
    }

    /// 用持久绑定中的 `sandbox_id` 打开文件流；调用方已校验环境绑定。
    pub(crate) async fn open_file_in_sandbox(
        &self,
        sandbox_id: &str,
        path: &str,
    ) -> Result<
        impl Stream<Item = Result<Bytes, SandboxClientError>> + Send + 'static,
        SandboxClientError,
    > {
        self.native_open_file(sandbox_id, path).await
    }

    /// 发送已配置认证的请求；仅将服务的资源缺失错误映射为 `NotFound`。
    async fn send(
        &self,
        mut request: reqwest::RequestBuilder,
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
}

#[cfg(test)]
#[path = "client_test.rs"]
mod tests;
