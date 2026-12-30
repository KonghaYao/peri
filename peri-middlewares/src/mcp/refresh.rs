//! 单实例 MCP 磁盘刷新服务：按最新 `.mcp.json` 在 per-server control lock 上
//! 复用 reconcile 的单实例关闭/排空/启动语义。

use std::path::PathBuf;
use std::sync::Arc;

use peri_acp_types::mcp_control::{
    McpControlError, McpControlResponse, McpControlStatus, McpReconcileOutcomeKind,
};
use peri_acp_types::plugin::{ConfigSource, McpServerConfig};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::client::{McpClientPool, McpInitStatus};
use super::config::disk::{
    resolve_server_from_disk, validate_server_name, DiskConfigError, ResolvedDiskServer,
};
use super::control::ServerSlot;
use super::task_scope::{McpTaskKey, TaskAdmissionError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpRefreshStatus {
    Connected,
    NeedsAuthorization,
    Disabled,
    Dynamic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpRefreshOutcome {
    pub server: String,
    pub status: McpRefreshStatus,
    pub source: &'static str,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpRefreshError {
    InvalidName(String),
    NotReady,
    PoolClosed,
    NotFound {
        server: String,
    },
    ProtectedSource {
        server: String,
        source: String,
    },
    SystemMcp {
        server: String,
    },
    InvalidConfig {
        path: String,
        reason: String,
    },
    PolicyRelaxation {
        server: String,
        reason: &'static str,
    },
    Busy {
        server: String,
    },
    ShutdownIncomplete {
        server: String,
    },
    StartupFailed {
        server: String,
        reason: String,
    },
    MissingDependencies {
        server: String,
        reason: String,
    },
    Cancelled {
        server: String,
    },
    Internal {
        server: String,
        reason: String,
    },
}

impl std::fmt::Display for McpRefreshError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidName(name) => write!(formatter, "invalid MCP server name: {name}"),
            Self::NotReady => formatter.write_str("MCP pool is not ready"),
            Self::PoolClosed => formatter.write_str("MCP pool is closing"),
            Self::NotFound { server } => write!(formatter, "MCP server was not found: {server}"),
            Self::ProtectedSource { server, source } => {
                write!(
                    formatter,
                    "MCP server source cannot be refreshed: {server} ({source})"
                )
            }
            Self::SystemMcp { server } => {
                write!(formatter, "system MCP server cannot be refreshed: {server}")
            }
            Self::InvalidConfig { path, reason } => {
                write!(formatter, "invalid MCP configuration at {path}: {reason}")
            }
            Self::PolicyRelaxation { server, reason } => {
                write!(
                    formatter,
                    "MCP refresh would relax session policy for {server}: {reason}"
                )
            }
            Self::Busy { server } => {
                write!(formatter, "MCP server operation is in progress: {server}")
            }
            Self::ShutdownIncomplete { server } => {
                write!(formatter, "MCP server cleanup is incomplete: {server}")
            }
            Self::StartupFailed { server, reason } => {
                write!(formatter, "MCP server failed to start: {server}: {reason}")
            }
            Self::MissingDependencies { server, reason } => {
                write!(
                    formatter,
                    "MCP server dependencies are missing: {server}: {reason}"
                )
            }
            Self::Cancelled { server } => {
                write!(formatter, "MCP server refresh was cancelled: {server}")
            }
            Self::Internal { server, reason } => {
                write!(formatter, "MCP server refresh failed: {server}: {reason}")
            }
        }
    }
}

impl std::error::Error for McpRefreshError {}

impl McpRefreshError {
    /// 稳定的错误分类标签，供日志与调用方错误数据使用（不含配置值）。
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InvalidName(_) => "invalid_name",
            Self::NotReady => "not_ready",
            Self::PoolClosed => "pool_closed",
            Self::NotFound { .. } => "not_found",
            Self::ProtectedSource { .. } => "protected_source",
            Self::SystemMcp { .. } => "system_mcp",
            Self::InvalidConfig { .. } => "invalid_config",
            Self::PolicyRelaxation { .. } => "policy_relaxation",
            Self::Busy { .. } => "busy",
            Self::ShutdownIncomplete { .. } => "shutdown_incomplete",
            Self::StartupFailed { .. } => "startup_failed",
            Self::MissingDependencies { .. } => "missing_dependencies",
            Self::Cancelled { .. } => "cancelled",
            Self::Internal { .. } => "internal",
        }
    }
}

impl McpClientPool {
    /// 从磁盘读取指定 server 的最新配置，并在当前 pool 内单实例刷新。
    ///
    /// 调用方取消只结束等待；pool-owned 任务继续完成，池关闭时由 task owner 收尾。
    pub async fn refresh_server_from_disk(
        self: &Arc<Self>,
        session_id: &str,
        server_name: &str,
        cancel: &CancellationToken,
    ) -> Result<McpRefreshOutcome, McpRefreshError> {
        if !self.is_open() {
            return Err(McpRefreshError::PoolClosed);
        }
        if !matches!(*self.init_status.read(), McpInitStatus::Ready { .. }) {
            return Err(McpRefreshError::NotReady);
        }
        if validate_server_name(server_name).is_err() {
            return Err(McpRefreshError::InvalidName(server_name.to_owned()));
        }
        if cancel.is_cancelled() {
            return Err(McpRefreshError::Cancelled {
                server: server_name.to_owned(),
            });
        }

        let slot = self.server_slot(server_name);
        let operation_id = format!("refresh:{server_name}:{}", slot.next_control_attempt());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let pool = Arc::clone(self);
        let task_slot = Arc::clone(&slot);
        let task_session = session_id.to_owned();
        let task_server = server_name.to_owned();
        let task_operation = operation_id.clone();
        let spawned = self.spawn_background(McpTaskKey::Control(operation_id), async move {
            let result = pool
                .run_refresh_from_disk(task_slot, task_session, task_server, task_operation)
                .await;
            let _ = sender.send(result);
        });
        if let Err(error) = spawned {
            return Err(match error {
                TaskAdmissionError::OwnerClosed => McpRefreshError::PoolClosed,
                TaskAdmissionError::DuplicateKey => McpRefreshError::Internal {
                    server: server_name.to_owned(),
                    reason: "refresh task key collision".into(),
                },
            });
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(McpRefreshError::Cancelled {
                server: server_name.to_owned(),
            }),
            result = receiver => match result {
                Ok(result) => result,
                Err(_) => {
                    if self.is_open() {
                        Err(McpRefreshError::Internal {
                            server: server_name.to_owned(),
                            reason: "refresh task ended without a result".into(),
                        })
                    } else {
                        Err(McpRefreshError::PoolClosed)
                    }
                }
            },
        }
    }
}

impl McpClientPool {
    async fn run_refresh_from_disk(
        self: Arc<Self>,
        slot: Arc<ServerSlot>,
        session_id: String,
        server_name: String,
        operation_id: String,
    ) -> Result<McpRefreshOutcome, McpRefreshError> {
        let result = self
            .refresh_server_locked(&slot, &session_id, &server_name, &operation_id)
            .await;
        match &result {
            Ok(outcome) => tracing::info!(
                server = %server_name,
                source = outcome.source,
                status = ?outcome.status,
                generation = outcome.generation,
                "MCP server refreshed from disk"
            ),
            Err(error) => tracing::warn!(
                server = %server_name,
                kind = error.kind(),
                reason = %peri_config::mcp_redact::redact_text(&error.to_string()),
                "MCP server refresh failed"
            ),
        }
        result
    }

    async fn refresh_server_locked(
        self: &Arc<Self>,
        slot: &Arc<ServerSlot>,
        session_id: &str,
        server_name: &str,
        operation_id: &str,
    ) -> Result<McpRefreshOutcome, McpRefreshError> {
        let _control = slot.control_operation.lock().await;
        if !self.is_open() {
            return Err(McpRefreshError::PoolClosed);
        }
        if !matches!(*self.init_status.read(), McpInitStatus::Ready { .. }) {
            return Err(McpRefreshError::NotReady);
        }

        let live_config = self.configs.read().get(server_name).cloned();
        let live_client = self.client(server_name);
        if self.acp_owners.read().contains_key(server_name) {
            return Err(McpRefreshError::ProtectedSource {
                server: server_name.to_owned(),
                source: "acp".into(),
            });
        }
        if let Some(config) = live_config.as_ref() {
            match config.source.as_ref() {
                Some(ConfigSource::Global(_) | ConfigSource::Project(_)) => {}
                Some(other) => {
                    return Err(McpRefreshError::ProtectedSource {
                        server: server_name.to_owned(),
                        source: refresh_source_label(other).into(),
                    })
                }
                None => {
                    return Err(McpRefreshError::ProtectedSource {
                        server: server_name.to_owned(),
                        source: "none".into(),
                    })
                }
            }
            if is_system_mcp_config(config) {
                return Err(McpRefreshError::SystemMcp {
                    server: server_name.to_owned(),
                });
            }
        }
        if let Some(handle) = live_client.as_ref() {
            match handle.source.as_ref() {
                Some(ConfigSource::Global(_) | ConfigSource::Project(_)) => {}
                Some(other) => {
                    return Err(McpRefreshError::ProtectedSource {
                        server: server_name.to_owned(),
                        source: refresh_source_label(other).into(),
                    })
                }
                None => {
                    return Err(McpRefreshError::ProtectedSource {
                        server: server_name.to_owned(),
                        source: "none".into(),
                    })
                }
            }
        }
        if (live_config.is_some() || live_client.is_some())
            && !self.is_visible_to_session(server_name, session_id)
        {
            return Err(McpRefreshError::NotFound {
                server: server_name.to_owned(),
            });
        }

        let (cwd, global_mcp_path) = self.refresh_disk_paths()?;
        let resolved = resolve_server_from_disk(&cwd, &global_mcp_path, server_name)
            .map_err(|error| map_disk_error(server_name, error))?;
        if is_system_mcp_config(&resolved.config) {
            return Err(McpRefreshError::SystemMcp {
                server: server_name.to_owned(),
            });
        }
        if live_config.is_none() && self.has_normalized_name_conflict(server_name) {
            return Err(McpRefreshError::InvalidName(server_name.to_owned()));
        }

        let ResolvedDiskServer {
            config,
            source,
            source_label,
        } = resolved;
        let mut candidate = merge_refresh_policy(server_name, live_config.as_ref(), config)?;
        candidate.source = Some(source);
        let response = Arc::clone(self)
            .apply_upsert_for_refresh(
                Arc::clone(slot),
                session_id.to_owned(),
                server_name.to_owned(),
                operation_id.to_owned(),
                candidate,
            )
            .await
            .map_err(|error| map_reconcile_error(server_name, error))?;
        map_refresh_response(server_name, source_label, response)
    }

    fn refresh_disk_paths(&self) -> Result<(PathBuf, PathBuf), McpRefreshError> {
        if let Some(snapshot) = self.configuration_snapshot.get() {
            let scope = snapshot.scope();
            return Ok((
                scope.cwd.clone(),
                peri_config::mcp::global_mcp_path(&scope.global_settings),
            ));
        }
        let cwd = self
            .execution_cwd
            .get()
            .cloned()
            .ok_or(McpRefreshError::NotReady)?;
        Ok((cwd, peri_config::io::global_mcp_config_path()))
    }

    fn has_normalized_name_conflict(&self, name: &str) -> bool {
        let normalized = super::tool_bridge::sanitize_name_component(name).to_ascii_lowercase();
        self.configs
            .read()
            .keys()
            .chain(self.clients.read().keys())
            .any(|existing| {
                super::tool_bridge::sanitize_name_component(existing).to_ascii_lowercase()
                    == normalized
            })
    }
}

/// 合并刷新候选与当前 live 策略：复制运行时策略并拒绝可见性放宽。
pub(crate) fn merge_refresh_policy(
    server: &str,
    live: Option<&McpServerConfig>,
    mut candidate: McpServerConfig,
) -> Result<McpServerConfig, McpRefreshError> {
    let Some(live) = live else {
        return Ok(candidate);
    };
    if let Some(candidate_tools) = candidate.allowed_tools.as_deref() {
        if live.allowed_tools.as_deref() != Some(candidate_tools) {
            return Err(McpRefreshError::PolicyRelaxation {
                server: server.to_owned(),
                reason: "allowed_tools_change",
            });
        }
    }
    candidate.allowed_tools = live.allowed_tools.clone();
    candidate.workspace_path = live.workspace_path.clone();
    if live.defer_loading != Some(false) && candidate.defer_loading == Some(false) {
        return Err(McpRefreshError::PolicyRelaxation {
            server: server.to_owned(),
            reason: "direct_visibility_widening",
        });
    }
    Ok(candidate)
}

fn is_system_mcp_config(config: &McpServerConfig) -> bool {
    config.system_mcp == Some(true)
        || config.system_mcp_tools.is_some()
        || config.system_mcp_timeout.is_some()
}

fn refresh_source_label(source: &ConfigSource) -> &'static str {
    match source {
        ConfigSource::Project(_) => "project",
        ConfigSource::Global(_) => "global",
        ConfigSource::Plugin => "plugin",
        ConfigSource::Builtin { .. } => "builtin",
        ConfigSource::WorkspaceRemote => "workspace_remote",
        ConfigSource::Acp => "acp",
    }
}

fn map_disk_error(server: &str, error: DiskConfigError) -> McpRefreshError {
    match error {
        DiskConfigError::InvalidName(_) => McpRefreshError::InvalidName(server.to_owned()),
        DiskConfigError::NotFound { .. } => McpRefreshError::NotFound {
            server: server.to_owned(),
        },
        DiskConfigError::InvalidFile { path, reason } => {
            McpRefreshError::InvalidConfig { path, reason }
        }
        DiskConfigError::InvalidServer {
            path,
            server: invalid_server,
            reason,
        } => McpRefreshError::InvalidConfig {
            path,
            reason: format!("server {invalid_server}: {reason}"),
        },
    }
}

fn map_reconcile_error(server: &str, error: McpControlError) -> McpRefreshError {
    let McpControlError { kind, message, .. } = error;
    let reason = || peri_config::mcp_redact::redact_text(&message);
    match kind.as_str() {
        "connection_failed" | "unsupported" => McpRefreshError::StartupFailed {
            server: server.to_owned(),
            reason: reason(),
        },
        "shutdown_incomplete" => McpRefreshError::ShutdownIncomplete {
            server: server.to_owned(),
        },
        "server_busy" => McpRefreshError::Busy {
            server: server.to_owned(),
        },
        "pool_closed" => McpRefreshError::PoolClosed,
        "server_not_found" => McpRefreshError::NotFound {
            server: server.to_owned(),
        },
        "name_conflict" => McpRefreshError::InvalidName(server.to_owned()),
        _ => McpRefreshError::Internal {
            server: server.to_owned(),
            reason: reason(),
        },
    }
}

fn map_refresh_response(
    server: &str,
    source_label: &'static str,
    response: McpControlResponse,
) -> Result<McpRefreshOutcome, McpRefreshError> {
    let Some(apply) = response.apply else {
        return Err(McpRefreshError::Internal {
            server: server.to_owned(),
            reason: "reconcile response missing apply result".into(),
        });
    };
    let generation = apply.generation;
    let outcome = |status| {
        Ok(McpRefreshOutcome {
            server: server.to_owned(),
            status,
            source: source_label,
            generation,
        })
    };
    match apply.outcome {
        McpReconcileOutcomeKind::Disabled => outcome(McpRefreshStatus::Disabled),
        McpReconcileOutcomeKind::DeferredDynamic => outcome(McpRefreshStatus::Dynamic),
        McpReconcileOutcomeKind::MissingDependencies => Err(McpRefreshError::MissingDependencies {
            server: server.to_owned(),
            reason: peri_config::mcp_redact::redact_text(
                apply
                    .detail
                    .as_deref()
                    .unwrap_or("missing MCP dependencies"),
            ),
        }),
        McpReconcileOutcomeKind::Installed | McpReconcileOutcomeKind::Replaced => {
            match response.status {
                McpControlStatus::Connected => outcome(McpRefreshStatus::Connected),
                McpControlStatus::NeedsAuthorization => {
                    outcome(McpRefreshStatus::NeedsAuthorization)
                }
                other => Err(McpRefreshError::Internal {
                    server: server.to_owned(),
                    reason: format!("unexpected MCP refresh status: {other:?}"),
                }),
            }
        }
        other => Err(McpRefreshError::Internal {
            server: server.to_owned(),
            reason: format!("unexpected reconcile outcome: {other:?}"),
        }),
    }
}

#[cfg(test)]
#[path = "refresh_test.rs"]
mod tests;
