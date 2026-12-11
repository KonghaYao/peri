//! One in-process ACP host child: assemble, spawn, negotiate, prompt, cancel, load.
//!
//! This is the **only** module in `peri-swarm` that depends on `peri-acp`,
//! `peri-acp-types`, and `peri-resources` (`design §1.2`). The rest of the crate
//! sees [`ChildConfig`], [`ChildError`], and JSON-shaped replies.
//!
//! Lifecycle contract (`design §7.2-S4`):
//!
//! 1. [`AcpChild::spawn`] assembles a host with every optional capability
//!    closed (`design §0.4-5`: `bare = false` so a future remote `workspace`
//!    injection keeps the non-bare merge path, but builtin MCP, stdio MCP, cron,
//!    plugins, and settings hooks are all off), spawns it over
//!    `mpsc_transport_pair`, negotiates `initialize`, and creates the session
//!    with the caller-reserved root session id (S1).
//! 2. A single reader task drains host notifications into [`ItemLog`] for as
//!    long as the transport is open. Server→client requests are answered with an
//!    explicit refusal: S4 negotiates no client filesystem/terminal/permission
//!    surface, and a silent drop would hang the host.
//! 3. [`AcpChild::shutdown`] closes the client admission, joins the reader and
//!    then consumes [`peri_acp::host::AcpHostHandle::shutdown`]; dropping the
//!    handle would only detach the host task.

mod history;
mod host_open;
mod session_open;
mod spawn_guard;
mod subagents;
mod tasks;

pub(crate) use subagents::{records_from, SubagentReader};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use peri_acp::host::AcpHostHandle;
use peri_acp::provider::ConfigSource;
use peri_acp::transport::mpsc::MpscClientTransport;
use peri_acp::transport::types::{AcpError, IncomingMessage};
use peri_acp::transport::AcpTransport;
use peri_acp_types::session_resources::SessionResources;
pub use peri_acp_types::session_store::SessionStoreDeployment;
use serde_json::{json, Value};
use tokio::sync::{oneshot, watch, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::reader::{ItemLog, PermissionStart};
use crate::domain::{ApprovalDecision, McpToolSpec};
use crate::sandbox::SandboxMcpBinding;

/// `_meta` keys carrying the caller's OpenAI tool declaration on one ACP
/// `mcpServers` entry (S8a2).
///
/// Values are preserved verbatim. `require_approval` is forwarded for the host;
/// `peri.openai.allowed_tools` is parsed by the host
/// (`peri_acp::host::requests::session_mcp_setup`) into an enforced per-server
/// allowlist — see [`META_ALLOWED_TOOLS`] for the historical-row rule.
const META_REQUIRE_APPROVAL: &str = "peri.openai.require_approval";
/// Per-server allowlist carrier. Stored rows keep the caller's original value;
/// the host enforces it (only narrowing is possible). A stored value that the
/// single parser cannot interpret is forwarded as `[]` with a `mcp.tool_policy`
/// warning: fail-closed, and the row itself is never rewritten (idempotent).
const META_ALLOWED_TOOLS: &str = "peri.openai.allowed_tools";
const META_EXTRA: &str = "peri.openai.extra";

/// Explicit carrier for the caller's `defer_loading` on that entry.
///
/// `defer_loading` is a **Peri extension** on MCP tool declarations (the official
/// `AgentToolResourceMcp` has no such field; only `function` tools do), so the
/// host must not infer it from `peri.openai.extra`. The explicit key is the
/// authority: `false` promotes every tool of that server to direct, omitted or
/// `true` keeps the deferred default. `peri.openai.extra` stays byte-faithful
/// (including a copy of the same field) for canonical-JSON round trips.
const META_DEFER_LOADING: &str = "peri.openai.defer_loading";

/// Internal workspace MCP binding (S8a3a). ACP grants this name
/// `WorkspaceRemote`/system-server semantics, so the session waits for the
/// sandbox MCP before the first turn.
pub const WORKSPACE_MCP_SERVER_NAME: &str = "workspace";
/// Marks the internally injected entry; caller entries never carry it.
const META_SWARM_SANDBOX: &str = "peri.swarmSandbox";
/// Sandbox-visible workspace root of the bound environment.
///
/// It is the bridge's `workspacePath` as seen **inside** the sandbox, so the host
/// can point the agent-visible environment block at the directory its tools
/// actually run in. It is never a gateway host path.
const META_WORKSPACE_PATH: &str = "peri.workspacePath";

/// Everything one child needs that the service already validated.
#[derive(Clone)]
pub struct ChildConfig {
    /// Canonical absolute working directory; also the host `startup_cwd`.
    pub cwd: PathBuf,
    /// Peri session store used by the ACP host (threads/history).
    pub session_store: SessionStoreDeployment,
    /// Stable machine UUID for a remote deployment. `Some` only with
    /// [`Self::workspace_root`]; a partial pair is an explicit error, never a
    /// silent fallback to the local SQLite store (S6b).
    pub machine_id: Option<Uuid>,
    /// Absolute, normalized virtual workspace root for the remote deployment.
    pub workspace_root: Option<PathBuf>,
    /// Trusted settings document (tests / future SDK). `None` loads the normal
    /// layered configuration from `cwd`.
    pub settings_json: Option<String>,
    /// Provider model for this session. `None` keeps the configured default.
    pub model: Option<String>,
    pub instructions: Option<String>,
    /// Caller-declared MCP tools (`agent.tools`). Each one becomes an HTTP entry
    /// in `session/new.mcpServers`; approval and tool filtering are recorded in
    /// the entry `_meta`, not enforced here (S8a2).
    pub mcp_tools: Vec<McpToolSpec>,
    /// Internal sandbox workspace binding (S8a3a). When present it becomes the
    /// single `workspace` entry and a caller entry with the same name is
    /// rejected before assembly.
    pub workspace: Option<SandboxMcpBinding>,
    /// Reserved root session id (UUIDv7) handed to `session/new`.
    pub root_session_id: String,
    /// Deployment-owned session-store business handle.
    ///
    /// `Some` means every child of this deployment shares one facade and pool;
    /// the handle is used as-is and the child holds **no** close right. `None`
    /// keeps the per-child open path (local SQLite in this deployment).
    pub session_resources: Option<Arc<dyn SessionResources>>,
}

impl std::fmt::Debug for ChildConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChildConfig")
            .field("cwd", &self.cwd)
            .field("session_store", &self.session_store)
            .field("machine_id", &self.machine_id)
            .field("workspace_root", &self.workspace_root)
            .field("settings_json", &self.settings_json)
            .field("model", &self.model)
            .field("instructions", &self.instructions)
            .field("mcp_tools", &self.mcp_tools)
            .field("workspace", &self.workspace)
            .field("root_session_id", &self.root_session_id)
            .field(
                "shared_session_resources",
                &self.session_resources.is_some(),
            )
            .finish()
    }
}

/// One failure surface for child construction and RPC calls.
#[derive(Clone, Debug, PartialEq)]
pub enum ChildError {
    /// No resolvable provider/credential in the deployment configuration.
    ///
    /// The payload is the credential-free diagnosis (for example
    /// `reason=unknown_profile_slot` with `activeAlias` and `validSlots`);
    /// [`crate::actor::service`] copies it into the HTTP 502 `details`.
    ProviderUnavailable(peri_acp::provider::ProviderFailure),
    /// Local resource construction failed (session store, configuration I/O).
    Local(String),
    /// A JSON-RPC call returned an error; the code is preserved for
    /// [`crate::domain::SwarmError::from_acp_error`].
    Rpc { code: i64, message: String },
    /// The transport is gone (host crashed or already shut down).
    Closed,
}

impl ChildError {
    fn rpc(error: AcpError) -> Self {
        Self::Rpc {
            code: error.code,
            message: error.message,
        }
    }
}

impl std::fmt::Display for ChildError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProviderUnavailable(failure) => {
                write!(
                    formatter,
                    "no LLM provider is configured ({})",
                    failure.reason()
                )
            }
            Self::Local(message) => write!(formatter, "{message}"),
            Self::Rpc { code, message } => write!(formatter, "{message} (code {code})"),
            Self::Closed => write!(formatter, "ACP transport is closed"),
        }
    }
}

/// Session store for one child. Kept here so `peri-acp-types` stays inside the
/// runtime boundary (`design §1.2`).
#[must_use]
pub fn local_session_store(path: Option<PathBuf>) -> SessionStoreDeployment {
    match path {
        Some(path) => SessionStoreDeployment::local_path(path),
        None => SessionStoreDeployment::default_local(),
    }
}

/// Stable shape of the host shutdown report, without re-exporting peri-acp types.
#[derive(Clone, Debug, PartialEq)]
pub struct ChildShutdown {
    pub session_id: String,
    pub complete: bool,
    pub report: &'static str,
}

/// Turn identity for a targeted `session/cancel` (`host/notify.rs`).
#[derive(Clone, Debug, PartialEq)]
pub struct CancelTarget {
    pub request_id: String,
    pub generation: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PromptReply {
    /// `None` means the host answered the attempt without closing the turn
    /// (for example a prompt injected into an idle-suspended turn, or an
    /// attempt superseded before it attached). Such a reply is **not** a turn
    /// terminal: the caller must wait for `peri/agent_event_done`.
    pub stop_reason: Option<String>,
    pub pending_tasks: u32,
}

/// `_meta` value for one stored `allowed_tools` declaration.
///
/// New requests are validated at the HTTP edge, so an uninterpretable value can
/// only come from a row written before enforcement. Hard-failing would brick
/// every attach/recovery path that carries such a row (including callers with no
/// HTTP surface); the value is therefore downgraded to `[]` — the same
/// fail-closed outcome without rewriting the row (idempotent, and
/// `compare_attach` keeps comparing the original value). The server still
/// connects and is still discovered, only its tools become unreachable.
fn forwarded_allowed_tools(tool: &McpToolSpec) -> Option<Value> {
    let value = tool.allowed_tools.as_ref()?;
    match peri_acp_types::mcp_tool_policy::ToolAllowlist::parse(value) {
        Ok(_) => Some(value.clone()),
        Err(error) => {
            tracing::warn!(
                target: "mcp.tool_policy",
                server = %tool.server_label,
                reason = error.reason,
                path = %error.path,
                declared = %truncated_declaration(value),
                "stored allowed_tools cannot be interpreted; forwarding an empty list \
                 (migration: rewrite agent.tools with a supported shape)"
            );
            Some(Value::Array(Vec::new()))
        }
    }
}

/// 日志用的有界声明文本：只截断，不解析、不改写。
fn truncated_declaration(value: &Value) -> String {
    const LIMIT: usize = 256;
    let rendered = value.to_string();
    if rendered.chars().count() <= LIMIT {
        return rendered;
    }
    let mut truncated: String = rendered.chars().take(LIMIT).collect();
    truncated.push('…');
    truncated
}

/// One ACP `mcpServers` entry for a caller-declared MCP tool.
///
/// The transport is always HTTP (the OpenAI Agents API MCP tool shape has no
/// other transport). Headers are forwarded as the caller declared them; the
/// normalized OpenAI fields ride in `_meta` because ACP only defines transport
/// fields for a server entry.
fn mcp_server_entry(tool: &McpToolSpec) -> Value {
    let headers: Vec<Value> = tool
        .headers
        .iter()
        .map(|header| json!({ "name": header.name, "value": header.value }))
        .collect();
    let mut meta = serde_json::Map::new();
    if let Some(value) = &tool.require_approval {
        meta.insert(META_REQUIRE_APPROVAL.to_owned(), value.clone());
    }
    if let Some(value) = forwarded_allowed_tools(tool) {
        meta.insert(META_ALLOWED_TOOLS.to_owned(), value);
    }
    if !tool.extra.is_empty() {
        meta.insert(META_EXTRA.to_owned(), Value::Object(tool.extra.clone()));
    }
    // 显式键是权威；extra 内的同名字段只保留为 canonical 保真，宿主不解析它。
    // 只有 bool 才转发（HTTP 层已拒绝非法类型；旧会话行可能带任意 extra）。
    if let Some(value) = tool.extra.get("defer_loading") {
        if value.is_boolean() {
            meta.insert(META_DEFER_LOADING.to_owned(), value.clone());
        }
    }
    let mut entry = json!({
        "type": "http",
        "name": tool.server_label,
        "url": tool.server_url,
        "headers": headers,
    });
    if !meta.is_empty() {
        entry["_meta"] = Value::Object(meta);
    }
    entry
}

/// One ACP `mcpServers` entry for the internal sandbox workspace.
///
/// The URL is the sandbox service MCP endpoint
/// (`<sandbox-base>/v1/sandboxes/<sandboxId>/mcp`); the `Authorization` value is
/// the deployment's outer sandbox token and is only assembled in memory.
/// `_meta.peri.swarmSandbox` marks the entry as internal.
///
/// `_meta["peri.workspacePath"]` carries the binding's workspace path. That value
/// is the **sandbox-visible** root the service reports; the gateway must never use
/// it as a host directory. The host forwards it to the agent's environment block
/// so the reported working directory matches where the sandbox tools execute.
fn workspace_mcp_entry(binding: &SandboxMcpBinding) -> Value {
    let mut headers = Vec::new();
    if let Some(token) = binding.token.as_deref() {
        headers.push(json!({ "name": "Authorization", "value": format!("Bearer {token}") }));
    }
    let mut entry = json!({
        "type": "http",
        "name": WORKSPACE_MCP_SERVER_NAME,
        "url": binding.mcp_url,
        "headers": headers,
    });
    entry["_meta"] = json!({
        META_SWARM_SANDBOX: true,
        META_WORKSPACE_PATH: binding.workspace_path.display().to_string(),
    });
    entry
}

/// `session/new` parameters for one child.
///
/// The internal workspace entry (if any) comes first, then the caller's
/// declarations in their normalized order. No declaration and no workspace
/// keeps the request byte-identical to S4: the key is omitted rather than sent
/// as an empty array.
fn session_new_params(
    cwd: &str,
    meta: Value,
    workspace: Option<&SandboxMcpBinding>,
    tools: &[McpToolSpec],
) -> Value {
    let mut params = json!({ "cwd": cwd, "_meta": meta });
    let servers = mcp_servers(workspace, tools);
    if !servers.is_empty() {
        params["mcpServers"] = Value::Array(servers);
    }
    params
}

/// `session/load` parameters for a persisted session (S9a4b reattach).
///
/// Initial load is the only ACP entry that restores an existing session into a
/// fresh host; `cwd` and `mcpServers` are the setup fields that make the
/// restored environment executable again (`peri-acp-protocol §2.1`). The
/// session id is the persisted root id, not a new one: reattach must not mint
/// a second identity.
fn session_load_params(
    cwd: &str,
    root_session_id: &str,
    workspace: Option<&SandboxMcpBinding>,
    tools: &[McpToolSpec],
) -> Value {
    let mut params = json!({ "sessionId": root_session_id, "cwd": cwd });
    let servers = mcp_servers(workspace, tools);
    if !servers.is_empty() {
        params["mcpServers"] = Value::Array(servers);
    }
    params
}

fn mcp_servers(workspace: Option<&SandboxMcpBinding>, tools: &[McpToolSpec]) -> Vec<Value> {
    let mut servers: Vec<Value> =
        Vec::with_capacity(tools.len() + usize::from(workspace.is_some()));
    if let Some(binding) = workspace {
        servers.push(workspace_mcp_entry(binding));
    }
    servers.extend(tools.iter().map(mcp_server_entry));
    servers
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionEntry {
    New,
    Load,
    Interrupted,
    RecoverCreating,
}

/// One spawned host + negotiated session + its reader task.
pub struct AcpChild {
    client: Arc<MpscClientTransport>,
    host: AsyncMutex<Option<AcpHostHandle>>,
    reader: AsyncMutex<Option<JoinHandle<()>>>,
    // Installed before ACP can launch a recovered root continuation. The
    // reader acknowledges its terminal only after draining its notifications.
    recovery_terminal: Option<watch::Receiver<bool>>,
    retry_recovery: AsyncMutex<bool>,
    shutdown: AsyncMutex<Option<ChildShutdown>>,
    session_id: String,
    /// Clone of the handle moved into the host assembly. Kept so the actor can
    /// read child-thread metadata without reopening the store.
    session_resources: Option<Arc<dyn SessionResources>>,
}

impl std::fmt::Debug for AcpChild {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcpChild")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl AcpChild {
    /// Test-only child around an in-memory transport.
    ///
    /// Actor-service tests need the ACP delivery boundary (open, closed, or a
    /// server that never answers) without spawning a real host. The child keeps
    /// no host handle; only [`Self::respond_permission`] is exercised.
    #[cfg(test)]
    pub(crate) fn for_test(
        client: Arc<MpscClientTransport>,
        session_id: impl Into<String>,
    ) -> Self {
        Self {
            client,
            host: AsyncMutex::new(None),
            reader: AsyncMutex::new(None),
            recovery_terminal: None,
            retry_recovery: AsyncMutex::new(false),
            shutdown: AsyncMutex::new(None),
            session_id: session_id.into(),
            session_resources: None,
        }
    }

    /// Test-only: a child whose stop was already confirmed. Retirement tests
    /// use it to exercise the `Retired` branch without spawning a host.
    #[cfg(test)]
    pub(crate) fn for_test_complete(
        client: Arc<MpscClientTransport>,
        session_id: impl Into<String>,
    ) -> Self {
        let session_id = session_id.into();
        Self {
            client,
            host: AsyncMutex::new(None),
            reader: AsyncMutex::new(None),
            recovery_terminal: None,
            retry_recovery: AsyncMutex::new(false),
            shutdown: AsyncMutex::new(Some(ChildShutdown {
                session_id: session_id.clone(),
                complete: true,
                report: "complete",
            })),
            session_id,
            session_resources: None,
        }
    }

    /// Test-only: a child whose stop could not be confirmed. The report is
    /// cached so retirement tests observe a stable unconfirmed outcome.
    #[cfg(test)]
    pub(crate) fn for_test_unconfirmed(
        client: Arc<MpscClientTransport>,
        session_id: impl Into<String>,
    ) -> Self {
        let session_id = session_id.into();
        let mut child = Self::for_test(client, session_id);
        child.shutdown = AsyncMutex::new(Some(ChildShutdown {
            session_id: child.session_id.clone(),
            complete: false,
            report: "incomplete",
        }));
        child
    }

    /// Test-only: close the in-memory transport so the next delivery fails.
    #[cfg(test)]
    pub(crate) fn close_transport(&self) {
        self.client.close();
    }

    /// Assemble the host, spawn it, negotiate `initialize`, and create the session.
    ///
    /// `root_session_id` is reserved by the caller and passed through
    /// `_meta["peri.rootSessionId"]`; the host therefore owns the identity the
    /// Swarm row was written with (S1).
    pub async fn spawn(config: ChildConfig, log: Arc<ItemLog>) -> Result<Self, ChildError> {
        Self::build(config, log, SessionEntry::New, None).await
    }

    /// Assemble a host and attach it to the **persisted** session id (S9a4b).
    ///
    /// This is `initialize` → `session/load` with the stored root id, `cwd` and
    /// `mcpServers`. ACP handles eligible durable work under this identity.
    /// Swarm never resubmits the original input, and replayed notifications
    /// are discarded by [`super::projection`].
    pub async fn attach(config: ChildConfig, log: Arc<ItemLog>) -> Result<Self, ChildError> {
        Self::build(config, log, SessionEntry::Load, None).await
    }

    /// Restore a root whose Swarm turn lost its host. Only durable outstanding
    /// messages or working children may initiate ACP recovery.
    pub(super) async fn attach_interrupted(
        config: ChildConfig,
        log: Arc<ItemLog>,
    ) -> Result<Self, ChildError> {
        Self::build(config, log, SessionEntry::Interrupted, None).await
    }

    pub(super) fn recovering(&self) -> bool {
        self.recovery_terminal
            .as_ref()
            .is_some_and(|terminal| !*terminal.borrow())
    }

    /// Only an explicit later submission may retry a recovery which never
    /// produced a terminal. ACP owns deduplication against a live continuation.
    pub(super) async fn wait_for_recovery(&self) -> Result<bool, ChildError> {
        let Some(mut terminal) = self.recovery_terminal.clone() else {
            return Ok(true);
        };
        let mut retry = self.retry_recovery.lock().await;
        if *terminal.borrow() {
            return Ok(true);
        }
        if *retry {
            let response = self
                .client
                .send_request("session/resume", json!({ "sessionId": self.session_id }))
                .await
                .map_err(ChildError::rpc)?;
            check_recovery_result(&response)?;
        }
        let result =
            tokio::time::timeout(Duration::from_secs(5), terminal.wait_for(|done| *done)).await;
        match result {
            Ok(Ok(_)) => Ok(true),
            Ok(Err(_)) => Err(ChildError::Closed),
            Err(_) => {
                *retry = true;
                Ok(false)
            }
        }
    }

    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Test-only observation of the host's MCP directory (`mcp/list`).
    ///
    /// The projection is what the host already serves to OAuth clients:
    /// `{"servers": [{"name", "connectionStatus", "toolsCount", ...}]}`.
    /// It exists so E2E tests can wait for pool readiness instead of sleeping;
    /// no protocol surface is added and no production caller uses it.
    #[doc(hidden)]
    pub async fn mcp_server_list(&self) -> Result<Value, ChildError> {
        // `mcp/list` is session-scoped: the host resolves the session's MCP
        // environment from `sessionId` before reading the pool catalog.
        self.client
            .send_request("mcp/list", json!({ "sessionId": self.session_id }))
            .await
            .map_err(ChildError::rpc)
    }

    /// Session-store facade shared with the host, when this child opened one.
    #[must_use]
    pub(crate) fn session_resources(&self) -> Option<Arc<dyn SessionResources>> {
        self.session_resources.clone()
    }

    async fn initialize(&self) -> Result<(), ChildError> {
        let mut caps = peri_acp_types::PeriCaps::all_enabled();
        // Activity/system-reminder streams have no Swarm projection; requesting
        // them only adds transport traffic (design §6.1 mapping table).
        caps.agent_activity = false;
        caps.system_reminder = false;
        // Token counts only travel on `usage_update._meta`; the gateway
        // persists them per turn, so the capability must be requested.
        caps.token_stats = true;
        // Explicit dependency: a call whose provider reports no usage becomes a
        // `tokensReported=false` receipt, which the projection turns into
        // `model_calls` (so “unknown” is not read as “free”). Requires
        // `token_stats`; both are already on through `all_enabled()`, and stating
        // them here keeps the contract visible if the defaults change.
        caps.usage_coverage = true;
        let response = self
            .client
            .send_request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": { "readTextFile": false, "writeTextFile": false },
                        "terminal": false,
                        "_meta": caps.to_agent_meta(),
                    },
                }),
            )
            .await
            .map_err(ChildError::rpc)?;
        if response
            .get("protocolVersion")
            .and_then(Value::as_u64)
            .is_none()
        {
            return Err(ChildError::Local(
                "initialize returned no protocolVersion".to_owned(),
            ));
        }
        Ok(())
    }

    /// Run one `session/prompt` turn. `request_id` is echoed by the host in
    /// `peri/agent_event_done`, which is what binds the SSE terminal to this call.
    pub async fn prompt(&self, text: &str, request_id: &str) -> Result<PromptReply, ChildError> {
        let response = self
            .client
            .send_request(
                "session/prompt",
                json!({
                    "sessionId": self.session_id,
                    "requestId": request_id,
                    "prompt": [{ "type": "text", "text": text }],
                }),
            )
            .await
            .map_err(ChildError::rpc)?;
        // ACP answers some prompts at *attempt* granularity without a
        // `stopReason` (injected into a suspended turn, superseded attempt).
        // Faking `end_turn` here turns those into a turn terminal and closes a
        // turn whose streams are still live.
        let stop_reason = response
            .get("stopReason")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let pending_tasks = response
            .get("_meta")
            .and_then(|meta| meta.get("peri"))
            .and_then(|peri| peri.get("pendingTasks"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        tracing::debug!(
            session_id = %self.session_id,
            request_id,
            stop_reason = ?stop_reason,
            pending_tasks,
            "session/prompt replied"
        );
        Ok(PromptReply {
            stop_reason,
            pending_tasks,
        })
    }

    /// Answer the still-open `session/request_permission` with its original
    /// JSON-RPC id. The id never leaves the child boundary; the public approval
    /// id is independent of it.
    pub async fn respond_permission(
        &self,
        acp_request_id: &Value,
        decision: ApprovalDecision,
    ) -> Result<(), ChildError> {
        let id: peri_acp::transport::types::RequestId =
            serde_json::from_value(acp_request_id.clone()).map_err(|error| {
                ChildError::Local(format!("approval request id is not a JSON-RPC id: {error}"))
            })?;
        self.client
            .send_response(id, Ok(decision.acp_response()))
            .await
            .map_err(ChildError::rpc)
    }

    /// `session/cancel` notification. Targeted when the turn identity is known:
    /// the host ignores a cancel whose `(requestId, generation)` was superseded
    /// (`host/notify.rs`), so a late cancel cannot stop the next turn.
    pub async fn cancel(&self, target: Option<&CancelTarget>) -> Result<(), ChildError> {
        let mut params = json!({ "sessionId": self.session_id });
        if let Some(target) = target {
            params["requestId"] = json!(target.request_id);
            params["generation"] = json!(target.generation);
        }
        self.client
            .send_notification("session/cancel", params)
            .await
            .map_err(ChildError::rpc)
    }

    /// `session/input/snapshot`: the queue generation used by enqueue/dispatch.
    pub async fn snapshot(&self) -> Result<Value, ChildError> {
        self.client
            .send_request(
                "session/input/snapshot",
                json!({ "sessionId": self.session_id }),
            )
            .await
            .map_err(ChildError::rpc)
    }

    /// `session/input/enqueue` for one user input (`inputId` is a UUID).
    pub async fn enqueue_input(
        &self,
        input_id: &str,
        generation: &str,
        command_id: &str,
        text: &str,
    ) -> Result<Value, ChildError> {
        self.client
            .send_request(
                "session/input/enqueue",
                json!({
                    "sessionId": self.session_id,
                    "generation": generation,
                    "commandId": command_id,
                    "inputId": input_id,
                    "content": text,
                    "originalDraft": text,
                }),
            )
            .await
            .map_err(ChildError::rpc)
    }

    /// `session/input/dispatch` for the inputs already enqueued.
    pub async fn dispatch_inputs(
        &self,
        generation: &str,
        command_id: &str,
        input_ids: &[String],
    ) -> Result<Value, ChildError> {
        self.client
            .send_request(
                "session/input/dispatch",
                json!({
                    "sessionId": self.session_id,
                    "generation": generation,
                    "commandId": command_id,
                    "inputIds": input_ids,
                }),
            )
            .await
            .map_err(ChildError::rpc)
    }

    /// 先关闭入口，再确认 reader 和 ACP host 均已退出。未确认时保留原 owner 供重试。
    pub async fn shutdown(&self) -> ChildShutdown {
        let mut cached = self.shutdown.lock().await;
        if let Some(report) = cached.as_ref() {
            return report.clone();
        }
        let report = self.close_and_drain().await;
        if report.complete {
            *cached = Some(report.clone());
        }
        report
    }

    pub(super) fn close_admission(&self) {
        self.client.close();
    }

    async fn close_and_drain(&self) -> ChildShutdown {
        self.close_admission();
        let reader_stopped = {
            let mut reader = self.reader.lock().await;
            if let Some(task) = reader.as_mut() {
                if tokio::time::timeout(Duration::from_secs(5), task)
                    .await
                    .is_err()
                {
                    tracing::warn!("swarm ACP reader did not stop within 5s");
                    false
                } else {
                    reader.take();
                    true
                }
            } else {
                true
            }
        };
        let mut host = self.host.lock().await;
        let Some(handle) = host.as_mut() else {
            return ChildShutdown {
                session_id: self.session_id.clone(),
                complete: false,
                report: "already_shutdown",
            };
        };
        let (host_stopped, tag) = describe_shutdown(&handle.shutdown().await);
        let complete = reader_stopped && host_stopped;
        if complete {
            host.take();
        }
        ChildShutdown {
            session_id: self.session_id.clone(),
            complete,
            report: if host_stopped && !reader_stopped {
                "reader_incomplete"
            } else {
                tag
            },
        }
    }

    /// On a construction failure: drain the host and return the original error.
    async fn finish(&self, error: Result<(), ChildError>) -> ChildError {
        let report = self.shutdown().await;
        if !report.complete {
            tracing::warn!(
                session_id = %self.session_id,
                report = report.report,
                "swarm ACP child shutdown was incomplete after a construction failure"
            );
        }
        match error {
            Err(error) => error,
            Ok(()) => ChildError::Local("child construction failed".to_owned()),
        }
    }
}

fn check_recovery_result(
    response: &Value,
) -> Result<Option<peri_acp_types::recovery::RecoveryView>, ChildError> {
    use peri_acp_types::recovery::RecoveryView;
    let Some(meta) = response.pointer("/_meta/peri.recovery") else {
        return Ok(None);
    };
    let recovery: RecoveryView = serde_json::from_value(meta.clone())
        .map_err(|error| ChildError::Local(format!("invalid ACP recovery result: {error}")))?;
    if recovery.execution_blocked {
        return Err(ChildError::Local(format!(
            "ACP blocked session recovery: {:?}",
            recovery.error
        )));
    }
    if !recovery.failures.is_empty() || recovery.error.is_some() {
        tracing::warn!(?recovery, "ACP reported session recovery failures");
    }
    Ok(Some(recovery))
}

fn describe_shutdown(report: &peri_acp::host::AcpHostShutdownReport) -> (bool, &'static str) {
    use peri_acp::host::AcpHostShutdownReport;
    match report {
        AcpHostShutdownReport::Complete => (true, "complete"),
        AcpHostShutdownReport::Incomplete => (false, "incomplete"),
        AcpHostShutdownReport::TelemetryFailed(_) => (false, "telemetry_failed"),
        AcpHostShutdownReport::TaskFailed { .. } => (false, "task_failed"),
    }
}

fn build_config_source(config: &ChildConfig) -> Result<Arc<ConfigSource>, ChildError> {
    match config.settings_json.as_deref() {
        Some(settings) => ConfigSource::load_injected_at(
            &config.cwd,
            peri_acp::provider::config_path(),
            settings.to_owned(),
        )
        .map(Arc::new)
        .map_err(|error| ChildError::Local(format!("injected settings rejected: {error}"))),
        None => ConfigSource::load_at(&config.cwd, peri_acp::provider::config_path())
            .map(Arc::new)
            .map_err(|error| ChildError::Local(format!("configuration load failed: {error}"))),
    }
}

/// Maximum notifications handed to the item log as one batch.
///
/// One transaction for a burst turns per-chunk store round trips into
/// per-batch ones; the cap keeps a single transaction short enough that a
/// reconnecting viewer is not held behind a multi-second write.
const READ_BATCH: usize = 128;

/// Grace window before a burst is closed.
///
/// Host stream chunks arrive roughly one per model token interval. Waiting one
/// short interval after an otherwise isolated frame lets the next chunk join the
/// same batch, so live streaming keeps up with the store instead of falling one
/// round trip behind per chunk. A queue that already holds frames is never
/// delayed.
const READ_COALESCE: Duration = Duration::from_millis(60);

/// Drain host notifications into the item log.
///
/// Server→client requests are refused explicitly: S4 advertises no filesystem,
/// terminal, or permission surface (`initialize` sets `fs.*=false`,
/// `terminal=false`), so a request here means a host path outside the S4
/// contract — answering keeps the host from blocking forever.
async fn read_loop(
    client: Arc<MpscClientTransport>,
    log: Arc<ItemLog>,
    root: &str,
    root_done: watch::Sender<bool>,
    recovered_root: oneshot::Receiver<bool>,
) {
    let mut recovered_root = Some(recovered_root);
    while let Some(messages) = client.recv_batch(READ_BATCH, READ_COALESCE).await {
        // Notifications are staged per burst; a host request or the root's
        // terminal is a barrier that must see everything before it (and be seen
        // after it) in host order.
        let mut pending: Vec<(String, Value)> = Vec::new();
        for message in messages {
            match message {
                IncomingMessage::Notification { method, params } => {
                    if method == super::projection::AGENT_EVENT_DONE {
                        // A subagent's done event is its own lifecycle fact; the
                        // turn terminal is the root's.
                        if params.get("sessionId").and_then(Value::as_str) != Some(root) {
                            continue;
                        }
                        pending.push((method, params));
                        log.ingest_batch(std::mem::take(&mut pending)).await;
                        if let Some(expected) = recovered_root.take() {
                            if expected.await.unwrap_or(false) {
                                log.finish_recovered_root().await;
                            }
                            root_done.send_replace(true);
                        }
                        continue;
                    }
                    pending.push((method, params));
                }
                IncomingMessage::Request { id, method, params } => {
                    if !pending.is_empty() {
                        log.ingest_batch(std::mem::take(&mut pending)).await;
                    }
                    if method == "session/request_permission" {
                        let request_id = serde_json::to_value(&id).unwrap_or(Value::Null);
                        match log.begin_permission(&request_id, &params).await {
                            Ok(PermissionStart::Pending) => {
                                // Answered later through `AcpChild::respond_permission`
                                // with this same JSON-RPC id; the reader never blocks.
                            }
                            Ok(PermissionStart::Refuse) => {
                                tracing::warn!(
                                    "swarm approval request has no open turn; refusing the call"
                                );
                                let refusal = Ok(json!({ "outcome": { "outcome": "cancelled" } }));
                                if let Err(error) = client.send_response(id, refusal).await {
                                    tracing::warn!(%error, "swarm approval refusal delivery failed");
                                }
                            }
                            Ok(PermissionStart::AutoApprove) => {
                                if let Err(error) = client
                                    .send_response(id, Ok(ApprovalDecision::Approve.acp_response()))
                                    .await
                                {
                                    tracing::warn!(%error, "swarm auto-approval delivery failed");
                                }
                            }
                            Err(error) => {
                                // The approval fact could not be persisted. Refuse the
                                // call explicitly instead of leaving the host waiting;
                                // this is a gateway failure, not a user rejection.
                                tracing::warn!(
                                    %error,
                                    "swarm approval could not be recorded; refusing the call"
                                );
                                let refusal = Ok(json!({ "outcome": { "outcome": "cancelled" } }));
                                if let Err(error) = client.send_response(id, refusal).await {
                                    tracing::warn!(%error, "swarm approval refusal delivery failed");
                                }
                            }
                        }
                        continue;
                    }
                    let refusal = Err(AcpError::new(
                        -32601,
                        format!("{method} is not supported by the Swarm gateway"),
                    ));
                    if let Err(error) = client.send_response(id, refusal).await {
                        tracing::warn!(%error, "swarm ACP refusal delivery failed");
                    }
                }
                IncomingMessage::Response { .. } => {}
            }
        }
        if !pending.is_empty() {
            log.ingest_batch(pending).await;
        }
    }
}

#[cfg(test)]
#[path = "runtime_test.rs"]
mod tests;
