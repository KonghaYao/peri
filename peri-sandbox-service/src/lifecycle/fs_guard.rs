//! 沙箱宿主目录的创建、信任校验与清理。
//!
//! 逐条对齐 Bun 的三处防护，避免原生 provider 丢失它们：
//!
//! - `instance/workspace.ts::makeDirectories`：`<root>/<sandboxId>/{workspace,home}`
//!   与管理路径不得含符号链接；macOS tmp 若已存在必须是**非符号链接的真实目录**、
//!   属主为当前 uid、`mode & 0o077 == 0`，否则 `conflict: untrusted sandbox tmp`；
//! - `runtime/policy.ts::checkDirectory`：受管理路径逐级拒绝符号链接，根目录本身
//!   也不能是符号链接；
//! - `runtime/policy.ts::removeMacTmp`：停止时先做同样的信任校验再删除，不可信的
//!   目录拒绝删除（由 manager 记录 `stop_incomplete`）。
//!
//! 新目录一律 `0700`（Bun 的 `mkdirSync(..., {mode: 0o700})`）。已存在的目录不改
//! 权限，与 Bun 一致：迁移过来的 workspace 可能仍是旧权限，服务不静默放宽/收紧。

use std::path::Path;

use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::launch::SandboxLayout;
use crate::lifecycle::provider::ProviderKind;

/// 创建/校验一个沙箱的固定布局与 provider 专属 tmp。
pub(crate) fn prepare_layout(
    provider: ProviderKind,
    layout: &SandboxLayout,
) -> Result<(), SwarmError> {
    let root = layout.sandbox_root.parent().ok_or_else(|| {
        start_failed(format!(
            "sandbox root has no parent directory: {}",
            layout.sandbox_root.display()
        ))
    })?;
    check_directory(&layout.sandbox_root, root)?;
    let managed = layout.workspace.starts_with(root);
    if managed {
        check_directory(&layout.workspace, root)?;
    } else if root.starts_with(&layout.workspace)
        || !crate::config::inspect_sandboxes_root(&layout.workspace)?.exists
        || layout.workspace.canonicalize().ok().as_ref() != Some(&layout.workspace)
    {
        return Err(conflict("invalid external workspace".to_owned()));
    }
    check_directory(&layout.home, root)?;
    check_directory(&layout.policy, root)?;

    create_private_dir(&layout.sandbox_root)?;
    if managed {
        create_private_dir(&layout.workspace)?;
    }
    create_private_dir(&layout.home)?;
    create_private_dir(&layout.home.join(".config"))?;
    create_private_dir(&layout.home.join(".git-template"))?;
    if provider == ProviderKind::MacosProcessGroup {
        prepare_macos_tmp(&layout.tmp)?;
    } else {
        // Bun `linux-process-group-provider.ts` 在 spawn 前创建 `home/tmp` 与
        // `home/tmp/claude`（`TMPDIR` / `CLAUDE_CODE_TMPDIR`）。
        create_private_dir(&layout.tmp)?;
        create_private_dir(&layout.tmp.join("claude"))?;
    }
    Ok(())
}

/// manager 在调用 launcher 前只保证 workspace 存在；使用同一套符号链接与 0700 规则。
pub(crate) fn prepare_workspace(
    root: &Path,
    sandbox_root: &Path,
    workspace: &Path,
) -> Result<(), SwarmError> {
    check_directory(sandbox_root, root)?;
    check_directory(workspace, root)?;
    create_private_dir(sandbox_root)?;
    create_private_dir(workspace)
}

/// 创建一个 `0700` 目录；已存在时只确认是真实目录（不跟随符号链接）。
pub(crate) fn create_private_dir(path: &Path) -> Result<(), SwarmError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(untrusted_path(path));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => create_dir_0700(path),
        Err(error) => Err(start_failed(format!(
            "cannot inspect the sandbox directory {}: {error}",
            path.display()
        ))),
    }
}

#[cfg(unix)]
fn create_dir_0700(path: &Path) -> Result<(), SwarmError> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| {
            start_failed(format!(
                "cannot create the sandbox directory {}: {error}",
                path.display()
            ))
        })
}

#[cfg(not(unix))]
fn create_dir_0700(path: &Path) -> Result<(), SwarmError> {
    std::fs::create_dir_all(path).map_err(|error| {
        start_failed(format!(
            "cannot create the sandbox directory {}: {error}",
            path.display()
        ))
    })
}

/// Bun `checkDirectory`：路径必须在 root 内，且到 root 之间任一级都不是符号链接。
pub(crate) fn check_directory(path: &Path, root: &Path) -> Result<(), SwarmError> {
    if path == root || !path.starts_with(root) {
        return Err(conflict("path outside managed root".to_owned()));
    }
    let mut cursor = path.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&cursor) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(conflict(format!(
                    "symlink in managed path: {}",
                    cursor.display()
                )));
            }
            _ => {}
        }
        if cursor == root {
            break;
        }
        if !cursor.pop() {
            return Err(conflict("path outside managed root".to_owned()));
        }
    }
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(conflict("symlink root".to_owned()))
        }
        _ => Ok(()),
    }
}

/// Bun `makeDirectories` 的 macOS tmp 分支：已存在则先校验，再创建 `claude`。
fn prepare_macos_tmp(tmp: &Path) -> Result<(), SwarmError> {
    match std::fs::symlink_metadata(tmp) {
        Ok(_) => validate_trusted_tmp(tmp, current_uid())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            create_private_dir(tmp)?;
            validate_trusted_tmp(tmp, current_uid())?;
        }
        Err(error) => {
            return Err(start_failed(format!(
                "cannot inspect the sandbox tmp {}: {error}",
                tmp.display()
            )));
        }
    }
    let claude = tmp.join("claude");
    match std::fs::symlink_metadata(&claude) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(conflict(format!(
                    "symlink in managed path: {}",
                    claude.display()
                )));
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => create_private_dir(&claude),
        Err(error) => Err(start_failed(format!(
            "cannot inspect the sandbox tmp directory {}: {error}",
            claude.display()
        ))),
    }
}

/// 已存在的 macOS tmp 必须是真实目录、属主为 `owner`、`mode & 0o077 == 0`。
///
/// `owner` 由调用方传入而不是直接读 `geteuid`，便于测试属主分支；生产只传当前 uid。
pub(crate) fn validate_trusted_tmp(tmp: &Path, owner: u32) -> Result<(), SwarmError> {
    let metadata = std::fs::symlink_metadata(tmp).map_err(|error| {
        start_failed(format!(
            "cannot inspect the sandbox tmp {}: {error}",
            tmp.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || metadata.uid() != owner
            || metadata.mode() & 0o077 != 0
        {
            return Err(untrusted_tmp(tmp));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = owner;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(untrusted_tmp(tmp));
        }
    }
    Ok(())
}

/// Bun `removeMacTmp`：只删除通过信任校验的目录；缺失视为已清理。
pub(crate) fn remove_macos_tmp(tmp: &Path) -> Result<(), SwarmError> {
    match std::fs::symlink_metadata(tmp) {
        Ok(_) => validate_trusted_tmp(tmp, current_uid())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(start_failed(format!(
                "cannot inspect the sandbox tmp {}: {error}",
                tmp.display()
            )));
        }
    }
    std::fs::remove_dir_all(tmp).map_err(|error| {
        SwarmError::new(
            ErrorCode::StopIncomplete,
            format!("cannot remove the sandbox tmp {}: {error}", tmp.display()),
        )
    })
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: `geteuid` 无参数、无副作用，总是成功。
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

fn untrusted_tmp(path: &Path) -> SwarmError {
    conflict(format!("untrusted sandbox tmp: {}", path.display()))
}

fn untrusted_path(path: &Path) -> SwarmError {
    conflict(format!(
        "sandbox path must be a real directory: {}",
        path.display()
    ))
}

fn conflict(message: String) -> SwarmError {
    SwarmError::new(ErrorCode::Conflict, message)
}

fn start_failed(message: String) -> SwarmError {
    SwarmError::new(ErrorCode::StartFailed, message)
}

#[cfg(all(test, unix))]
#[path = "fs_guard_test.rs"]
mod tests;
