//! 主动（deep）诊断：仅针对用户选定的实例（设计 §9.2-6）。

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::plugin::McpServerConfig;

use super::admission::ordinary_skip_reason;
use super::deps::{scope_from_source, EnvPresence, ProcessEnv};
use super::static_diag::diagnose_instance_static;
use super::tree::{
    DiagnosticMode, DiagnosticNode, DiagnosticReport, DiagnosticStatus,
};
use crate::mcp::client::{ClientStatus, McpClientPool};

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Deep 探测结果（不含秘密值、不调用业务工具）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepProbeOutcome {
    /// 复用已有健康连接（非本次新建）。
    ReusedHealthy { tool_count: usize },
    /// 本次受控探测成功，且已回收临时连接。
    ProbedOk { tool_count: usize },
    /// 探测失败（脱敏说明）。
    ProbedFailed { message: String },
    /// 跳过（缺依赖 / 策略限制等）。
    Skipped { reason: String },
    /// 禁用实例：禁止自动启动。
    Disabled,
    /// 无法判定。
    Unknown { message: String },
}

/// 主动连接探测端口。实现方可对接现有 pool 策略。
#[async_trait]
pub trait DeepProbe: Send + Sync {
    async fn probe(&self, name: &str, config: &McpServerConfig) -> DeepProbeOutcome;
}

/// 仅观察 pool 当前状态，不新建连接。
pub struct ObservingDeepProbe {
    pub pool: Arc<McpClientPool>,
}

#[async_trait]
impl DeepProbe for ObservingDeepProbe {
    async fn probe(&self, name: &str, config: &McpServerConfig) -> DeepProbeOutcome {
        if config.disabled.unwrap_or(false) {
            return DeepProbeOutcome::Disabled;
        }
        match self.pool.client(name).map(|h| h.status.clone()) {
            Some(ClientStatus::Connected) => {
                let tool_count = self
                    .pool
                    .client(name)
                    .map(|h| h.tools.len())
                    .unwrap_or(0);
                DeepProbeOutcome::ReusedHealthy { tool_count }
            }
            Some(ClientStatus::Skipped(reason)) => DeepProbeOutcome::Skipped { reason },
            Some(ClientStatus::Disabled) => DeepProbeOutcome::Disabled,
            Some(ClientStatus::Failed(message)) => DeepProbeOutcome::ProbedFailed { message },
            Some(ClientStatus::Disconnected) => DeepProbeOutcome::Unknown {
                message: "instance is disconnected; observing probe does not reconnect".to_string(),
            },
            Some(ClientStatus::Uninitialized) | None => DeepProbeOutcome::Unknown {
                message: "no live connection; observing probe does not start instances".to_string(),
            },
        }
    }
}

/// 在现有 pool 策略下尝试受控连接；探测后回收**本次**新建的连接。
///
/// - 已 Connected：只观察，不拆掉。
/// - disabled：不启动。
/// - 其余：`reconnect` → 记录结果 → `close_server_connection` 并清除 stopped，避免留下禁用态。
pub struct PoolDeepProbe {
    pub pool: Arc<McpClientPool>,
}

#[async_trait]
impl DeepProbe for PoolDeepProbe {
    async fn probe(&self, name: &str, config: &McpServerConfig) -> DeepProbeOutcome {
        if config.disabled.unwrap_or(false) {
            return DeepProbeOutcome::Disabled;
        }
        if let Some(ClientStatus::Connected) = self.pool.client(name).map(|h| h.status.clone()) {
            let tool_count = self
                .pool
                .client(name)
                .map(|h| h.tools.len())
                .unwrap_or(0);
            return DeepProbeOutcome::ReusedHealthy { tool_count };
        }

        let was_connected = false;
        match self.pool.reconnect(name, None).await {
            Ok(()) => {
                let status = self.pool.client(name).map(|h| h.status.clone());
                let tool_count = self
                    .pool
                    .client(name)
                    .map(|h| h.tools.len())
                    .unwrap_or(0);
                let outcome = match status {
                    Some(ClientStatus::Connected) => DeepProbeOutcome::ProbedOk { tool_count },
                    Some(ClientStatus::Skipped(reason)) => DeepProbeOutcome::Skipped { reason },
                    Some(ClientStatus::Failed(message)) => {
                        DeepProbeOutcome::ProbedFailed { message }
                    }
                    other => DeepProbeOutcome::Unknown {
                        message: format!("unexpected post-connect status: {other:?}"),
                    },
                };
                if !was_connected {
                    reclaim_temporary_connection(&self.pool, name).await;
                }
                outcome
            }
            Err(error) => {
                reclaim_temporary_connection(&self.pool, name).await;
                DeepProbeOutcome::ProbedFailed {
                    message: redact_pool_error(&error.to_string()),
                }
            }
        }
    }
}

async fn reclaim_temporary_connection(pool: &Arc<McpClientPool>, name: &str) {
    let _ = pool.close_server_connection(name, true).await;
    // close 会标记 stopped；主动诊断回收后允许后续正常启动，且不留下 disabled。
    pool.server_slot(name)
        .stopped
        .store(false, std::sync::atomic::Ordering::Release);
    pool.clients.write().remove(name);
    pool.system_readiness.clear_evidence(name);
    pool.bump_catalog_generation();
}

fn redact_pool_error(raw: &str) -> String {
    // 错误链可能夹带路径；截断并去掉明显的 `=value` 片段。
    let mut out = String::new();
    for part in raw.split_whitespace() {
        if part.contains('=') && part.len() > 8 {
            if let Some((k, _)) = part.split_once('=') {
                out.push_str(k);
                out.push_str("=<redacted>");
            } else {
                out.push_str("<redacted>");
            }
        } else {
            out.push_str(part);
        }
        out.push(' ');
    }
    out.chars().take(200).collect::<String>().trim().to_string()
}

/// 对选定实例做主动诊断；未列出的实例不探测。
///
/// 每个目标先跑静态树，再附加 deep 连接节点。缺必需依赖时不发起连接。
pub async fn diagnose_deep(
    servers: &BTreeMap<String, McpServerConfig>,
    targets: &[String],
    env: &dyn EnvPresence,
    probe: &dyn DeepProbe,
) -> DiagnosticReport {
    let observed_at = now_rfc3339();
    let mut roots = Vec::new();
    for name in targets {
        let Some(config) = servers.get(name) else {
            roots.push(DiagnosticNode::leaf(
                format!("instance.{name}"),
                Some(name.as_str()),
                None,
                DiagnosticStatus::Fail,
                true,
                format!("instance `{name}` not found in provided config map"),
                None,
                &observed_at,
                DiagnosticMode::Deep,
            ));
            continue;
        };

        let mut root = diagnose_instance_static(name, config, env, &observed_at);
        root.mode = DiagnosticMode::Deep;
        // 替换静态 connection 子节点为 deep 结果。
        root.children.retain(|c| c.id != "connection");
        root.children
            .push(deep_connection_node(name, config, env, probe, &observed_at).await);
        // 重新聚合
        let blocking = root.children.iter().any(|c| c.blocking);
        let status = if root.children.iter().any(|c| c.status == DiagnosticStatus::Fail) {
            DiagnosticStatus::Fail
        } else if root.children.iter().any(|c| c.status == DiagnosticStatus::Warn) {
            DiagnosticStatus::Warn
        } else if root
            .children
            .iter()
            .any(|c| c.status == DiagnosticStatus::Unknown)
        {
            DiagnosticStatus::Unknown
        } else if root.children.iter().any(|c| c.status == DiagnosticStatus::Skip) {
            DiagnosticStatus::Skip
        } else {
            DiagnosticStatus::Pass
        };
        root.blocking = blocking;
        root.status = status;
        roots.push(root);
    }

    DiagnosticReport {
        mode: DiagnosticMode::Deep,
        observed_at,
        roots,
    }
}

async fn deep_connection_node(
    name: &str,
    config: &McpServerConfig,
    env: &dyn EnvPresence,
    probe: &dyn DeepProbe,
    observed_at: &str,
) -> DiagnosticNode {
    let scope = scope_from_source(config.source.as_ref());
    let mode = DiagnosticMode::Deep;

    if config.disabled.unwrap_or(false) {
        return DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Skip,
            false,
            "disabled instances are not auto-started by deep diagnose".to_string(),
            None,
            observed_at,
            mode,
        );
    }

    if let Some(reason) = ordinary_skip_reason(config, env) {
        return DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Skip,
            false,
            format!("deep connect skipped: {reason}"),
            Some("Fix required dependencies, then re-run deep diagnose".to_string()),
            observed_at,
            mode,
        );
    }

    // system_mcp 仍允许探测，但不改变其启动契约。
    match probe.probe(name, config).await {
        DeepProbeOutcome::ReusedHealthy { tool_count } => DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Pass,
            false,
            format!("reused healthy connection ({tool_count} tools)"),
            None,
            observed_at,
            mode,
        ),
        DeepProbeOutcome::ProbedOk { tool_count } => DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Pass,
            false,
            format!("deep probe connected ({tool_count} tools) and reclaimed"),
            None,
            observed_at,
            mode,
        ),
        DeepProbeOutcome::ProbedFailed { message } => DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Fail,
            true,
            format!("deep probe failed: {message}"),
            Some("Inspect host network/runtime, then retry deep diagnose".to_string()),
            observed_at,
            mode,
        ),
        DeepProbeOutcome::Skipped { reason } => DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Skip,
            false,
            reason,
            None,
            observed_at,
            mode,
        ),
        DeepProbeOutcome::Disabled => DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Skip,
            false,
            "instance is disabled".to_string(),
            None,
            observed_at,
            mode,
        ),
        DeepProbeOutcome::Unknown { message } => DiagnosticNode::leaf(
            "connection",
            Some(name),
            Some(scope),
            DiagnosticStatus::Unknown,
            false,
            message,
            None,
            observed_at,
            mode,
        ),
    }
}

/// 便捷：使用进程环境做静态诊断。
pub fn diagnose_static_process_env(
    servers: &BTreeMap<String, McpServerConfig>,
) -> DiagnosticReport {
    super::static_diag::diagnose_static(servers, &ProcessEnv)
}
