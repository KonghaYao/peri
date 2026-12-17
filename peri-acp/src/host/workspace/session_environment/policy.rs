//! 会话装配期的 board 能力关闭策略与 workspace 远端判定。
//!
//! 这些 helper 只消费装配期的已定格事实（frozen / 配置视图 / 会话 MCP 声明），
//! 不读磁盘、不启动资源；主装配文件只保留装配流程。

use std::collections::{HashMap, HashSet};

use peri_acp_types::beta_flags::BetaFlags;
use peri_acp_types::plugin::{ConfigSource, McpServerConfig};

use crate::host::AcpServerConfig;

/// 在派生关闭集处应用与冻结期相同的 beta / remote / bare 策略。
///
/// 返回 `workspace_remote`（供 `HostAssemblyInput` 的防御位复用）。
pub(super) fn apply_board_policy(
    disabled_middlewares: &mut HashSet<String>,
    host: &AcpServerConfig,
    configuration: &crate::provider::ConfigSource,
    session_mcp_servers: &HashMap<String, McpServerConfig>,
    bare: bool,
    beta_flags: &BetaFlags,
) -> bool {
    let workspace_remote = workspace_is_remote(host, session_mcp_servers)
        || configured_remote_workspace(configuration);
    if bare || workspace_remote {
        disabled_middlewares.insert(crate::session::BOARD_CAPABILITY.to_string());
    }
    crate::session::apply_board_flag_policy_to_disabled(disabled_middlewares, beta_flags);
    workspace_remote
}

/// 会话是否绑定到远端 / Vault 执行环境。
///
/// 与 [`frozen_runtime_env`] 共用同一判定：这类环境没有宿主本地 workspace root，
/// board 必须在冻结期关闭，不能把宿主路径当看板根。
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
    // 配置来源的 `workspace.url` 在池初始化之前也可见：显式远端 workspace 的
    // 看板不在宿主机上。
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

/// Never infer ownership from a process CWD or a remote mount.
pub(super) fn board_input(
    root: Option<&std::path::Path>,
    session_id: &str,
    local_workspace_enabled: bool,
    closed: &std::collections::BTreeSet<String>,
) -> Result<Option<peri_mcp_board::BoardInstanceInput>, super::AcpError> {
    if !local_workspace_enabled || closed.contains(crate::session::BOARD_CAPABILITY) {
        return Ok(None);
    }
    let root = root
        .filter(|path| path.is_absolute())
        .ok_or_else(|| super::AcpError::new(-32010, "Board requires a verified project root"))?;
    Ok(Some(peri_mcp_board::BoardInstanceInput::new(
        root.to_path_buf(),
        session_id.to_owned(),
    )))
}
