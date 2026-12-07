//! 启动准入：普通实例缺必需依赖时跳过连接，不写 `disabled`（设计 §9.2-3）。

use peri_acp_types::plugin::McpServerConfig;

use super::deps::{analyze_dependencies, EnvPresence};

/// 准入判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionDecision {
    /// 可继续既有连接路径。
    Allow,
    /// 普通实例跳过启动；`reason` 仅含依赖名等脱敏说明。
    Skip { reason: String },
    /// `system_mcp`：Doctor 不软跳过，保持原有启动契约。
    SystemKeepExisting,
}

/// 对单个原始配置做准入判定（展开前分析）。
pub fn admission_decision(
    config: &McpServerConfig,
    env: &dyn EnvPresence,
) -> AdmissionDecision {
    if config.disabled.unwrap_or(false) || config.dynamic {
        // disabled / dynamic 由既有路径处理。
        return AdmissionDecision::Allow;
    }
    if config.system_mcp == Some(true) {
        return AdmissionDecision::SystemKeepExisting;
    }
    let analysis = analyze_dependencies(config, env);
    match analysis.blocking_skip_reason() {
        Some(reason) => AdmissionDecision::Skip { reason },
        None => AdmissionDecision::Allow,
    }
}

/// 若应跳过普通实例启动则返回脱敏原因。
pub fn ordinary_skip_reason(
    config: &McpServerConfig,
    env: &dyn EnvPresence,
) -> Option<String> {
    match admission_decision(config, env) {
        AdmissionDecision::Skip { reason } => Some(reason),
        _ => None,
    }
}
