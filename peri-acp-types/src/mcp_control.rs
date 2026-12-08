//! ACP session MCP control and the current pool catalog contract.
use crate::plugin::McpServerConfig;
use crate::plugin::OAuthConfig;
use crate::tools::BaseTool;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

// Rust 1.99 clippy baseline: boxing these fields would change constructors and
// pattern surfaces across the MCP control call sites.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum McpControlRequest {
    Register {
        session_id: String,
        server_name: String,
        config: McpRegistrationConfig,
    },
    Restart {
        session_id: String,
        server_name: String,
    },
    Stop {
        session_id: String,
        server_name: String,
    },
    /// Apply one committed effective-config outcome to the current-session pool.
    ///
    /// Host-facing after Registry/global persist (§8). Does not write settings.
    /// Retries reuse `operation_id` and must not re-pick a Registry version.
    Reconcile {
        session_id: String,
        server_name: String,
        operation_id: String,
        target: McpReconcileTarget,
    },
}
impl McpControlRequest {
    #[must_use]
    pub fn session_id(&self) -> &str {
        match self {
            Self::Register { session_id, .. }
            | Self::Restart { session_id, .. }
            | Self::Stop { session_id, .. }
            | Self::Reconcile { session_id, .. } => session_id,
        }
    }
    #[must_use]
    pub fn server_name(&self) -> &str {
        match self {
            Self::Register { server_name, .. }
            | Self::Restart { server_name, .. }
            | Self::Stop { server_name, .. }
            | Self::Reconcile { server_name, .. } => server_name,
        }
    }
    pub fn action(&self) -> McpControlAction {
        match self {
            Self::Register { .. } => McpControlAction::Register,
            Self::Restart { .. } => McpControlAction::Restart,
            Self::Stop { .. } => McpControlAction::Stop,
            Self::Reconcile { .. } => McpControlAction::Reconcile,
        }
    }
    pub fn validate(&self) -> Result<(), McpControlError> {
        if self.session_id().trim().is_empty()
            || self.server_name().is_empty()
            || self.server_name().len() > 256
            || self.server_name().chars().any(char::is_control)
        {
            return Err(McpControlError::invalid("invalid session or server name"));
        }
        match self {
            Self::Register {
                server_name,
                config,
                ..
            } => {
                validate_managed_instance_name(server_name)?;
                config.validate()?;
            }
            Self::Reconcile {
                server_name,
                operation_id,
                target,
                ..
            } => {
                if operation_id.trim().is_empty() || operation_id.len() > 128 {
                    return Err(McpControlError::invalid("invalid reconcile operation id"));
                }
                if operation_id.chars().any(char::is_control) {
                    return Err(McpControlError::invalid("invalid reconcile operation id"));
                }
                match target {
                    McpReconcileTarget::Upsert {
                        config,
                        project_shadowed,
                    } => {
                        // Shadowed no-op keeps the live project instance; name may be opaque.
                        if !*project_shadowed {
                            validate_managed_instance_name(server_name)?;
                        }
                        validate_reconcile_config(config)?;
                    }
                    McpReconcileTarget::Remove => {
                        // Uninstall uses the exact live name (may include plugin prefixes).
                    }
                }
            }
            Self::Restart { .. } | Self::Stop { .. } => {}
        }
        Ok(())
    }
}

/// Committed effective outcome for one named instance after persist (§8).
// Rust 1.99 clippy baseline; see the reason on `McpControlRequest`.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum McpReconcileTarget {
    /// Install or replace from the committed effective snapshot.
    Upsert {
        config: McpServerConfig,
        /// Global write succeeded but project still owns the effective instance.
        #[serde(default)]
        project_shadowed: bool,
    },
    /// Effective config no longer contains this instance.
    Remove,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum McpRegistrationConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: HashMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: HashMap<String, String>,
        #[serde(default)]
        oauth: Option<OAuthConfig>,
    },
}
impl McpRegistrationConfig {
    pub fn validate(&self) -> Result<(), McpControlError> {
        match self {
            Self::Stdio { command, args, env } => {
                if command.trim().is_empty()
                    || command.contains('\0')
                    || args.iter().any(|v| v.contains('\0'))
                    || env
                        .iter()
                        .any(|(k, v)| k.is_empty() || k.contains(['\0', '=']) || v.contains('\0'))
                {
                    return Err(McpControlError::invalid("invalid stdio configuration"));
                }
            }
            Self::Http { url, headers, .. } => {
                let parsed = url::Url::parse(url)
                    .map_err(|_| McpControlError::invalid("invalid HTTP URL"))?;
                if !matches!(parsed.scheme(), "http" | "https")
                    || parsed.host_str().is_none()
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                    || parsed.fragment().is_some()
                    || headers.iter().any(|(k, v)| {
                        k.is_empty()
                            || k.contains(['\r', '\n', '\0'])
                            || v.contains(['\r', '\n', '\0'])
                    })
                {
                    return Err(McpControlError::invalid("invalid HTTP configuration"));
                }
            }
        }
        Ok(())
    }
    pub fn into_server_config(self) -> McpServerConfig {
        let mut config = McpServerConfig {
            events: None,
            command: None,
            args: None,
            env: None,
            url: None,
            headers: None,
            oauth: None,
            disabled: None,
            dynamic: false,
            subscriptions: None,
            system_mcp: None,
            system_mcp_tools: None,
            system_mcp_timeout: None,
            defer_loading: None,
            source: None,
            workspace_path: None,
            allowed_tools: None,
            x_registry: None,
        };
        match self {
            Self::Stdio { command, args, env } => {
                config.command = Some(command);
                config.args = Some(args);
                config.env = Some(env);
            }
            Self::Http {
                url,
                headers,
                oauth,
            } => {
                config.url = Some(url);
                config.headers = Some(headers);
                config.oauth = oauth;
            }
        }
        config
    }
}

fn validate_managed_instance_name(server_name: &str) -> Result<(), McpControlError> {
    if !server_name
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return Err(McpControlError::invalid("invalid registration name"));
    }
    if crate::builtin_mcp::v5::is_reserved_server_name_ignore_ascii_case(server_name) {
        return Err(McpControlError::invalid("reserved MCP server name"));
    }
    Ok(())
}

fn validate_reconcile_config(config: &McpServerConfig) -> Result<(), McpControlError> {
    if config.system_mcp == Some(true)
        || config.system_mcp_tools.is_some()
        || config.system_mcp_timeout.is_some()
    {
        return Err(McpControlError::invalid(
            "reconcile cannot introduce system MCP privileges",
        ));
    }
    config
        .validate()
        .map_err(|error| McpControlError::invalid(error.to_string()))?;
    let has_stdio = config
        .command
        .as_ref()
        .is_some_and(|command| !command.trim().is_empty());
    let has_http = config
        .url
        .as_ref()
        .is_some_and(|url| !url.trim().is_empty());
    if has_stdio == has_http {
        return Err(McpControlError::invalid(
            "reconcile config requires exactly one of stdio command or HTTP url",
        ));
    }
    if has_stdio {
        McpRegistrationConfig::Stdio {
            command: config.command.clone().unwrap_or_default(),
            args: config.args.clone().unwrap_or_default(),
            env: config.env.clone().unwrap_or_default(),
        }
        .validate()?;
    } else {
        McpRegistrationConfig::Http {
            url: config.url.clone().unwrap_or_default(),
            headers: config.headers.clone().unwrap_or_default(),
            oauth: config.oauth.clone(),
        }
        .validate()?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpControlAction {
    Register,
    Restart,
    Stop,
    Reconcile,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpControlStatus {
    Connected,
    Stopped,
    NeedsAuthorization,
    /// Present in the pool but not connecting (disabled / dynamic / missing deps / shadowed).
    Idle,
}
/// Runtime apply classification for a reconcile request (§8.2 / §8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum McpReconcileOutcomeKind {
    Installed,
    Replaced,
    Removed,
    DeferredDynamic,
    Disabled,
    MissingDependencies,
    ProjectShadowed,
    AlreadyApplied,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpReconcileApplyResult {
    pub outcome: McpReconcileOutcomeKind,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpControlResponse {
    pub session_id: String,
    pub server_name: String,
    pub action: McpControlAction,
    pub status: McpControlStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply: Option<McpReconcileApplyResult>,
}

impl McpControlResponse {
    #[must_use]
    pub fn basic(
        session_id: impl Into<String>,
        server_name: impl Into<String>,
        action: McpControlAction,
        status: McpControlStatus,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            server_name: server_name.into(),
            action,
            status,
            operation_id: None,
            apply: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct McpControlError {
    pub code: i32,
    pub kind: String,
    pub message: String,
}
impl McpControlError {
    #[must_use]
    pub fn new(code: i32, kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            kind: kind.into(),
            message: message.into(),
        }
    }
    #[must_use]
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(-32602, "invalid_request", message)
    }
    #[must_use]
    pub fn unsupported() -> Self {
        Self::new(-32000, "unsupported", "MCP server control is unavailable")
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerControl {
    pub restart: bool,
    pub stop: bool,
    pub unavailable_reason: Option<String>,
}
impl McpServerControl {
    #[must_use]
    pub fn available() -> Self {
        Self {
            restart: true,
            stop: true,
            unavailable_reason: None,
        }
    }
    #[must_use]
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            restart: false,
            stop: false,
            unavailable_reason: Some(reason.into()),
        }
    }
}
impl Default for McpServerControl {
    fn default() -> Self {
        Self::unavailable("unavailable")
    }
}
/// The session's published MCP tool catalog at one generation.
#[derive(Clone, Default)]
pub struct SessionMcpCatalogSnapshot {
    pub generation: u64,
    pub tools: Vec<Arc<dyn BaseTool>>,
}
/// Reads the published catalog without retaining a mutable registry guard.
pub trait SessionMcpCatalogPort: Send + Sync {
    fn snapshot(&self) -> Arc<SessionMcpCatalogSnapshot>;
}

/// 一条当前会话可见的 dynamic MCP Loader 绑定（plan 9.1 / 9.3）。
///
/// Host 生成插件指引时只消费本投影：Loader 名称由池按受控配置身份计算，
/// 客户端不提交名称、地址或凭证。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicLoaderBinding {
    /// 模型可见的 Loader 工具名（`LoadMCP__...`）。
    pub loader: String,
    /// 受控配置的 server key（不含传输地址与凭证）。
    pub server_key: String,
    /// 插件来源标识（`name@marketplace`）；非插件来源为 `None`。
    pub plugin_source: Option<String>,
}

/// Source identity of one admitted tool in a prepared session catalog.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SessionToolSource {
    /// Core tools and middleware-contributed tools (including meta tools).
    CoreOrMiddleware,
    /// Tools projected from one MCP server, including its dynamic loader.
    Mcp(String),
}

/// Candidate catalog the next Reason would publish, built without committing it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionToolCatalogPreparation {
    /// Pool generation the candidate was built from.
    pub generation: u64,
    /// Admitted tool names grouped by source identity.
    pub admitted: BTreeMap<SessionToolSource, Vec<String>>,
}

impl SessionToolCatalogPreparation {
    /// Admitted tool names for one source; empty when the source contributed none.
    #[must_use]
    pub fn admitted_for(&self, source: &SessionToolSource) -> &[String] {
        self.admitted.get(source).map_or(&[], Vec::as_slice)
    }
}

/// The session catalog rejected the candidate view (filter collision or invalid source).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("session tool catalog cannot be prepared: {reason}")]
pub struct SessionToolCatalogPrepareError {
    pub reason: String,
}

impl SessionToolCatalogPrepareError {
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

/// Read-only preparation port for the catalog the next Reason will use.
///
/// Implementations must reuse the session's candidate construction and tool filter
/// but must not publish the candidate or change the current Act view.
pub trait SessionToolCatalogPreparationPort: Send + Sync {
    fn prepare_next(&self)
        -> Result<SessionToolCatalogPreparation, SessionToolCatalogPrepareError>;
}

#[cfg(test)]
#[path = "mcp_control_test.rs"]
mod tests;
