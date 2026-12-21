//! 会话装配期的 board 能力关闭策略与 workspace 远端判定。
//!
//! 这些 helper 只消费装配期的已定格事实（frozen / 配置视图 / 会话 MCP 声明），
//! 运行期只在本地 Board 开启后解析可执行文件，准备专用数据目录。

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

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

/// Only local, verified workspace roots can select a managed server. A project
/// cannot provide an executable or redirect another project's database.
pub(super) async fn board_input(
    root: Option<&Path>,
    local_workspace_enabled: bool,
    closed: &HashSet<String>,
) -> Result<Option<peri_acp_types::plugin::BoardStdio>, super::AcpError> {
    #[cfg(test)]
    if crate::host::workspace::board_consumer_test_hook::active() {
        // 测试桩：不要求真实 vb，也不向 MCP 配置注入 Board stdio 子进程。
        return Ok(None);
    }
    if !local_workspace_enabled || closed.contains(crate::session::BOARD_CAPABILITY) {
        return Ok(None);
    }
    let root = root
        .filter(|path| path.is_absolute())
        .ok_or_else(|| super::AcpError::new(-32010, "Board requires a verified project root"))?;
    let home = dirs::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| super::AcpError::new(-32010, "Board requires an absolute home directory"))?;
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let binary = board_binary(
            std::env::var_os("PERI_BOARD_BIN").as_deref(),
            std::env::var_os("PATH").as_deref(),
        )?;
        binding(&root, &home, binary)
    })
    .await
    .map_err(|_| super::AcpError::new(-32010, "Board preparation interrupted"))?
    .map(Some)
}

const VB: &str = if cfg!(windows) { "vb.exe" } else { "vb" };

fn board_binary(
    override_bin: Option<&OsStr>,
    path: Option<&OsStr>,
) -> Result<PathBuf, super::AcpError> {
    if let Some(bin) = override_bin {
        let bin = Path::new(bin);
        if bin.is_absolute() && executable(bin) {
            return Ok(bin.to_owned());
        }
        return Err(super::AcpError::new(
            -32010,
            "PERI_BOARD_BIN must be an absolute path to an executable. Unset it to use vb on PATH.",
        ));
    }

    // Resolve in the host before spawning. Empty or relative entries could select a workspace file.
    std::env::split_paths(path.unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(VB))
        .find(|bin| executable(bin))
        .ok_or_else(|| super::AcpError::new(
            -32010,
            "Board requires vb on PATH. Install rs-board with `mise use -g github:KonghaYao/rs-board@0.92.0` or disable coordinator-v1.",
        ))
}

fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn binding(
    root: &Path,
    home: &Path,
    binary: PathBuf,
) -> Result<peri_acp_types::plugin::BoardStdio, super::AcpError> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use sha2::{Digest, Sha256};
    let project = Sha256::digest(root.as_os_str().as_encoded_bytes());
    let parent = home.join(".peri/boards");
    let dir = parent.join(URL_SAFE_NO_PAD.encode(project));
    for path in [&parent, &dir] {
        private_dir(path).map_err(|err| {
            super::AcpError::new(
                -32010,
                format!("Cannot prepare private Board directory: {err}"),
            )
        })?;
    }
    Ok(peri_acp_types::plugin::BoardStdio {
        binary,
        dir,
        profile: "peri".to_owned(),
    })
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    use std::fs::DirBuilder;
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path)?;
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() {
        return Err(std::io::Error::other(
            "expected a directory without symlinks",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(std::io::Error::other(
                "expected owner-only permissions on the Board directory",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stub_vb(path: &Path) {
        std::fs::write(path, b"stub").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn board_binary_prefers_explicit_path_and_never_falls_back_on_invalid_override() {
        let binary = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().as_os_str());
        let vb = dir.path().join(VB);
        stub_vb(&vb);
        assert_eq!(board_binary(None, path).unwrap(), vb);
        assert_eq!(
            board_binary(Some(binary.as_os_str()), path).unwrap(),
            binary
        );
        for invalid in [
            Path::new(""),
            Path::new(VB),
            dir.path(),
            &dir.path().join("missing"),
        ] {
            assert!(board_binary(Some(invalid.as_os_str()), path).is_err());
        }
    }

    #[test]
    fn board_binary_searches_absolute_host_directories_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first bin");
        let second = dir.path().join("second");
        let path = std::env::join_paths([
            Path::new(""),
            Path::new("."),
            Path::new("bin"),
            &first,
            &second,
        ])
        .unwrap();
        assert!(board_binary(None, None).is_err());
        assert!(board_binary(None, Some(&path)).is_err());
        for bin in [&second, &first] {
            std::fs::create_dir(bin).unwrap();
            let vb = bin.join(VB);
            stub_vb(&vb);
            assert_eq!(board_binary(None, Some(&path)).unwrap(), vb);
        }
        #[cfg(unix)]
        {
            std::fs::remove_file(first.join(VB)).unwrap();
            std::fs::write(first.join(VB), b"not executable").unwrap();
            assert_eq!(board_binary(None, Some(&path)).unwrap(), second.join(VB));
        }
    }

    #[cfg(unix)]
    #[test]
    fn board_binding_refuses_redirected_data() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let root = home.path().join("project");
        let bind = || binding(&root, home.path(), std::env::current_exe().unwrap());
        let dir = bind().unwrap().dir;
        std::fs::remove_dir(&dir).unwrap();
        std::os::unix::fs::symlink(other.path(), &dir).unwrap();
        assert!(bind().is_err());
    }

    #[tokio::test]
    async fn board_binding_is_stable_across_sessions() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("workspace");
        let binary = std::env::current_exe().unwrap();
        let bind = |path: &Path| binding(path, home.path(), binary.clone()).unwrap();
        let a = bind(&root);
        assert_eq!(bind(&root).dir, a.dir);
        assert_ne!(bind(&root.join("other")).dir, a.dir);
        assert!(a.dir.starts_with(home.path().join(".peri/boards")));
        assert!(board_input(None, false, &HashSet::new())
            .await
            .unwrap()
            .is_none());
        assert!(board_input(None, true, &HashSet::from(["board".into()]))
            .await
            .unwrap()
            .is_none());
    }
}
