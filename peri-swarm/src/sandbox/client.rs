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

const RESERVE_TIMEOUT: Duration = Duration::from_secs(10);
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
    #[serde(default)]
    run_id: Option<String>,
    workspace_path: String,
    #[serde(default)]
    last_used_at: Option<String>,
    /// Present on the bridge's `GET` projection; `null` for a healthy entry.
    #[serde(default)]
    last_error: Option<SandboxFailureView>,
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

/// Client for the local Bun sandbox service.
#[derive(Clone)]
pub struct BunSandboxClient {
    config: SandboxClientConfig,
    http: reqwest::Client,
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
        let bytes = self.send(request).await?;
        let parsed: ReserveResponse = serde_json::from_slice(&bytes)
            .map_err(|error| SandboxClientError::Invalid(error.to_string()))?;
        self.validate_reservation(logical_env_id, parsed.sandbox)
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
        if !is_valid_logical_env_id(logical_env_id) {
            return Err(SandboxClientError::Invalid(format!(
                "logicalEnvId does not match [A-Za-z0-9][A-Za-z0-9._-]{{0,127}}: {logical_env_id}"
            )));
        }
        let url = format!(
            "{}/v1/sandboxes/{logical_env_id}?deleteData={delete_data}",
            self.config.base_url.as_str().trim_end_matches('/')
        );
        self.send(self.http.delete(url)).await?;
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
        if !is_valid_logical_env_id(logical_env_id) {
            return Err(SandboxClientError::Invalid(format!(
                "logicalEnvId does not match [A-Za-z0-9][A-Za-z0-9._-]{{0,127}}: {logical_env_id}"
            )));
        }
        let url = format!(
            "{}/v1/sandboxes/{logical_env_id}",
            self.config.base_url.as_str().trim_end_matches('/')
        );
        let bytes = self.send(self.http.get(url)).await?;
        let parsed: ReserveResponse = serde_json::from_slice(&bytes)
            .map_err(|error| SandboxClientError::Invalid(error.to_string()))?;
        let view = parsed.sandbox;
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
        Ok(SandboxObservation {
            logical_env_id: logical_env_id.to_owned(),
            sandbox_id: view.sandbox_id,
            state: SandboxBridgeState::parse(view.state.as_deref()),
            run_id: view.run_id,
            workspace_path: PathBuf::from(view.workspace_path),
            last_error: view.last_error.map(|error| SandboxBridgeFailure {
                code: error.code,
                message: error.message,
            }),
        })
    }

    /// Send one authenticated request and classify the bridge response.
    ///
    /// A transport error is [`SandboxClientError::Unavailable`] because no
    /// observation exists. A `404` is the bridge's explicit "no such
    /// environment". Every other non-success response keeps the bridge's
    /// machine code and stays [`SandboxClientError::Rejected`], including a
    /// `5xx` whose envelope names the failed step.
    async fn send(
        &self,
        mut request: reqwest::RequestBuilder,
    ) -> Result<Vec<u8>, SandboxClientError> {
        if let Some(token) = self.config.token.as_deref() {
            request = request.bearer_auth(token);
        }
        let response = request
            .send()
            .await
            .map_err(|error| SandboxClientError::Unavailable(error.to_string()))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| SandboxClientError::Unavailable(error.to_string()))?;
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(SandboxClientError::NotFound);
        }
        if !status.is_success() {
            let (code, message) = serde_json::from_slice::<ErrorEnvelope>(&bytes).map_or_else(
                |_| {
                    (
                        "unknown".to_owned(),
                        "sandbox bridge rejected the request".to_owned(),
                    )
                },
                |envelope| (envelope.error.code, envelope.error.message),
            );
            return Err(SandboxClientError::Rejected {
                status: status.as_u16(),
                code,
                message,
            });
        }
        Ok(bytes.to_vec())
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
            run_id: view.run_id,
            last_used_at: view.last_used_at,
            state,
        })
    }
}

#[cfg(test)]
#[path = "client_test.rs"]
mod tests;
