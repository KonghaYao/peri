//! Resolve the session workspace location and its frozen execution environment.

use peri_acp_types::plugin::{ConfigSource, McpServerConfig};
use std::collections::HashMap;

use crate::host::AcpServerConfig;

/// 会话是否绑定到远端 / Vault 执行环境。
pub(crate) fn workspace_is_remote(
    host: &AcpServerConfig,
    session_mcp_servers: &HashMap<String, McpServerConfig>,
) -> bool {
    if host.vault_workspace.is_some() {
        return true;
    }
    if session_mcp_servers
        .get("workspace")
        .is_some_and(remote_workspace)
    {
        return true;
    }
    if host
        .mcp_pool
        .as_ref()
        .is_some_and(|pool| pool.workspace_source() == Some(ConfigSource::WorkspaceRemote))
    {
        return true;
    }
    configured_remote_workspace(&host.config_source)
}

fn remote_workspace(config: &McpServerConfig) -> bool {
    config.url.is_some() || matches!(config.source, Some(ConfigSource::WorkspaceRemote))
}

pub(crate) fn configured_remote_workspace(source: &crate::provider::ConfigSource) -> bool {
    source.snapshot().is_some_and(|snapshot| {
        snapshot
            .mcp()
            .mcp_servers
            .get("workspace")
            .is_some_and(remote_workspace)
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
pub(crate) fn frozen_runtime_env(
    host: &AcpServerConfig,
    session_mcp_servers: &HashMap<String, McpServerConfig>,
    cwd: &str,
) -> Option<crate::prompt::PromptRuntimeEnv> {
    if workspace_is_remote(host, session_mcp_servers) {
        tracing::warn!(
            cwd = %cwd,
            "显式远端 Workspace：宿主探测值不是该执行环境，冻结运行环境标记为 unavailable"
        );
        return None;
    }
    Some(crate::prompt::PromptRuntimeEnv::detect(cwd))
}
