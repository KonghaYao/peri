//! 会话装配期的 kanban 能力关闭策略与 workspace 远端判定。
//!
//! 这些 helper 只消费装配期的已定格事实（frozen / 配置视图 / 会话 MCP 声明），
//! 不读磁盘、不启动资源；主装配文件只保留装配流程。

use std::collections::{HashMap, HashSet};

use peri_acp_types::beta_flags::BetaFlags;
use peri_acp_types::plugin::{ConfigSource, McpServerConfig};

use crate::host::AcpServerConfig;
use crate::provider::ConfigSource as SettingsConfigSource;

/// 在派生关闭集处应用与冻结期相同的 beta / remote / bare 策略。
///
/// `config_source` 必须是本次**已解析**的会话配置来源；不能用 host startup 的
/// `host.config_source`，否则跨 cwd 的新会话会 frozen 为 remote、环境仍按 local。
/// 返回 `workspace_remote`（供 `HostAssemblyInput` 的防御位复用）。
pub(super) fn apply_kanban_policy(
    disabled_middlewares: &mut HashSet<String>,
    host: &AcpServerConfig,
    config_source: &SettingsConfigSource,
    session_mcp_servers: &HashMap<String, McpServerConfig>,
    bare: bool,
    beta_flags: &BetaFlags,
) -> bool {
    let workspace_remote =
        workspace_is_remote_with_source(host, config_source, session_mcp_servers);
    if bare || workspace_remote {
        disabled_middlewares.insert(crate::session::KANBAN_CAPABILITY.to_string());
    }
    crate::session::apply_kanban_flag_policy_to_disabled(disabled_middlewares, beta_flags);
    workspace_remote
}

/// 测试便捷入口：以 host startup 配置来源判定。生产路径必须用
/// [`workspace_is_remote_with_source`] 传入本次已解析来源。
#[cfg(test)]
pub(crate) fn workspace_is_remote(
    host: &AcpServerConfig,
    session_mcp_servers: &HashMap<String, McpServerConfig>,
) -> bool {
    workspace_is_remote_with_source(host, host.config_source.as_ref(), session_mcp_servers)
}

/// 与 `workspace_is_remote` 同规则，但配置面取**本次已解析**的来源。
///
/// restore / fork 的 cwd 可能不同于 host startup；此时 `host.config_source` 不是该
/// 会话的配置权威，必须传入 `PreparedConfiguration::config_source`。
pub(crate) fn workspace_is_remote_with_source(
    host: &AcpServerConfig,
    config_source: &SettingsConfigSource,
    session_mcp_servers: &HashMap<String, McpServerConfig>,
) -> bool {
    if host.vault_workspace.is_some() {
        return true;
    }
    if matches!(
        session_mcp_servers
            .get("workspace")
            .and_then(|config| config.source.as_ref()),
        Some(ConfigSource::WorkspaceRemote)
    ) {
        return true;
    }
    if host
        .mcp_pool
        .as_ref()
        .is_some_and(|pool| pool.workspace_source() == Some(ConfigSource::WorkspaceRemote))
    {
        return true;
    }
    // 配置来源的 `workspace.url` 在池初始化之前也可见：显式远端 workspace 的
    // 看板不在宿主机上。
    config_source.snapshot().is_some_and(|snapshot| {
        snapshot
            .mcp()
            .mcp_servers
            .get("workspace")
            .is_some_and(|config| {
                config.url.is_some() || matches!(config.source, Some(ConfigSource::WorkspaceRemote))
            })
    })
}

/// 内容准入期的冻结运行环境（H3 / D1）。
///
/// 判定基于**有效 Workspace 来源**（`McpClientPool::workspace_source`：会话声明
/// 含持久 owner 装载的结果，以及部署/全局/项目/插件合并配置与 builtin overlay）
/// 并叠加准备输入的会话声明（initialize 前也可见）：
/// - 显式远端 Workspace（[`peri_acp_types::plugin::ConfigSource::WorkspaceRemote`]）
///   ⇒ `None`：工具在远端执行，计算宿主探测值不是它的运行环境——冻结为
///   unavailable 并显式标记，**不冒充**；
/// - builtin `workspace`（同进程实例）或无 `workspace` 面 ⇒ 计算宿主即选定执行
///   环境：准入期探测一次，随后随冻结持久化（ARC-FROZEN-001）。
///
/// 与 `frozen_runtime_env_with_source` 同规则，配置面取本次已解析的来源。
pub(crate) fn frozen_runtime_env_with_source(
    host: &AcpServerConfig,
    config_source: &SettingsConfigSource,
    session_mcp_servers: &HashMap<String, McpServerConfig>,
    cwd: &str,
) -> Option<crate::prompt::PromptRuntimeEnv> {
    if workspace_is_remote_with_source(host, config_source, session_mcp_servers) {
        tracing::warn!(
            cwd = %cwd,
            "显式远端 Workspace：宿主探测值不是该执行环境，冻结运行环境标记为 unavailable"
        );
        return None;
    }
    Some(crate::prompt::PromptRuntimeEnv::detect(cwd))
}
