//! `/workspace` 逻辑路径规则，逐条对齐 Bun `swarm/files.ts`。
//!
//! 写入规则（S5 也会用）来自 `validateWorkspacePath`：`/workspace` 起、无
//! `\`/NUL/空段/`.`/`..`、首段保留 `.codex`/`.managed-agents*`（只折叠 ASCII
//! 大写）、禁止 `/workspace/outputs`、UTF-16 长度与组件数上限。
//!
//! Bun 的 `path.length` 是 JS 字符串长度，即 **UTF-16 code unit** 数；这里同样按
//! UTF-16 计数，避免补充平面字符让上限提前触发。

use crate::errors::{ErrorCode, SwarmError};

/// 逻辑工作区根；永不作为物理路径返回给调用方。
pub(crate) const WORKSPACE_ROOT: &str = "/workspace";
/// 逻辑路径的 UTF-16 长度上限（Bun `MAX_WORKSPACE_PATH_LENGTH`）。
pub(crate) const MAX_WORKSPACE_PATH_LENGTH: usize = 4096;
/// `/workspace` 之后的最大组件数（Bun `MAX_WORKSPACE_SEGMENTS`）。
pub(crate) const MAX_WORKSPACE_SEGMENTS: usize = 128;

const INVALID_PATH: &str = "path must be a plain file path under /workspace.";
pub(crate) const DEPTH_LIMIT: &str = "a workspace path exceeds the maximum component budget.";
pub(crate) const NAME_LIMIT: &str = "a workspace path component exceeds the platform name limit.";
pub(crate) const NOT_DIRECTORY: &str = "path must be a directory inside /workspace.";
pub(crate) const UNMANAGED_LAYOUT: &str = "workspace layout is not a managed directory.";
pub(crate) const ROOT_NOT_DIRECTORY: &str = "workspace root is not a real directory.";

/// UTF-16 code unit 数；Bun 的字符串长度语义。
#[must_use]
pub(crate) fn utf16_len(value: &str) -> usize {
    value.chars().map(char::len_utf16).sum()
}

fn invalid_path() -> SwarmError {
    SwarmError::new(ErrorCode::InvalidFilePath, INVALID_PATH)
}

/// 校验请求里的过滤目录，返回 `/workspace` 之后的组件（`/workspace` 本身为空）。
///
/// `allow_root` 只对列表请求开放；写入路径（S5）传 `false`。
pub(crate) fn validate_workspace_path(
    path: &str,
    allow_root: bool,
) -> Result<Vec<String>, SwarmError> {
    if path.is_empty() || utf16_len(path) > MAX_WORKSPACE_PATH_LENGTH {
        return Err(invalid_path());
    }
    if path.contains('\\') || path.contains('\0') {
        return Err(invalid_path());
    }
    if path == WORKSPACE_ROOT {
        return if allow_root {
            Ok(Vec::new())
        } else {
            Err(invalid_path())
        };
    }
    let Some(rest) = path.strip_prefix("/workspace/") else {
        return Err(invalid_path());
    };
    let segments: Vec<&str> = rest.split('/').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || *segment == "." || *segment == "..")
    {
        return Err(invalid_path());
    }
    if segments.len() > MAX_WORKSPACE_SEGMENTS {
        return Err(invalid_path());
    }
    let first = segments[0].to_ascii_lowercase();
    if first == ".codex" || first == ".managed-agents" || first.starts_with(".managed-agents-") {
        return Err(invalid_path());
    }
    // 只折叠 ASCII：`/Workspace/OUTPUTS` 与 `/workspace/outputs` 是同一目录。
    if path.eq_ignore_ascii_case("/workspace/outputs") {
        return Err(invalid_path());
    }
    Ok(segments.into_iter().map(str::to_owned).collect())
}

/// 写入路径的临时文件名（`.peri-<24 hex>.tmp`），计数但不返回。
#[must_use]
pub(crate) fn is_temporary_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(".peri-") else {
        return false;
    };
    let Some(hex) = rest.strip_suffix(".tmp") else {
        return false;
    };
    hex.len() == 24
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// 组件 → 对外逻辑路径。
#[must_use]
pub(crate) fn logical_path(segments: &[String]) -> String {
    if segments.is_empty() {
        WORKSPACE_ROOT.to_owned()
    } else {
        format!("{WORKSPACE_ROOT}/{}", segments.join("/"))
    }
}

#[cfg(test)]
#[path = "path_test.rs"]
mod tests;
