use std::fs;
use std::path::{Path, PathBuf};

use crate::domain::environment::OFFICIAL_WORKSPACE_ROOT;
use crate::domain::error::SwarmError;
use crate::domain::identity::LogicalId;

/// Resolve the session workspace directory (`design §2.2`, §4.6).
///
/// - Explicit `cwd` must be an absolute, existing, normalized directory.
/// - Omitted `cwd` falls back to `<workspace_root>/<logicalId>` and is created
///   when `create_missing` is set (SDK clients do not send `cwd`).
pub fn resolve_cwd(
    requested: Option<&str>,
    workspace_root: &Path,
    logical_id: &LogicalId,
    create_missing: bool,
) -> Result<PathBuf, SwarmError> {
    let candidate = match requested {
        Some(value) => {
            let path = Path::new(value);
            if !path.is_absolute() {
                return Err(SwarmError::cwd_not_normalizable("not absolute"));
            }
            path.to_path_buf()
        }
        None => {
            let path = workspace_root.join(logical_id.as_str());
            if create_missing {
                fs::create_dir_all(&path)
                    .map_err(|_| SwarmError::cwd_not_normalizable("workspace directory"))?;
            }
            path
        }
    };

    let canonical = fs::canonicalize(&candidate).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            SwarmError::cwd_not_found()
        } else {
            SwarmError::cwd_not_normalizable("canonicalize failed")
        }
    })?;

    if !canonical.is_dir() {
        return Err(SwarmError::cwd_not_normalizable("not a directory"));
    }
    if canonical.to_str().is_none() {
        return Err(SwarmError::cwd_not_normalizable("not valid UTF-8"));
    }
    Ok(canonical)
}

/// 逻辑工作区路径的最大字节数与分量数（与桥的同一约束）。
pub(crate) const MAX_OFFICIAL_PATH_BYTES: usize = 4096;
const MAX_OFFICIAL_PATH_COMPONENTS: usize = 128;

/// 校验官方逻辑工作区路径，供文件入口和模板 seed 共用。
///
/// 规则：绝对 `/workspace` 之下、`/` 分隔、无 `\`/NUL、无空段/`.`/`..`；
/// `/workspace` 之后的第一段不得是 `.codex`、`.managed-agents` 或以
/// `.managed-agents-` 开头；整串不得等于 `/workspace/outputs`（只有 list 的
/// 目录过滤允许恰好 `/workspace`）。桥侧逐字实现同一张表。
///
/// 保留目录（`.codex`、`.managed-agents*`、`/workspace/outputs`）按 **ASCII
/// 大小写不敏感** 比较（`A-Z` 折叠），比官方 SDK 的精确匹配更严格：在
/// 大小写不敏感的 APFS 上 `.Codex` 与 `.codex` 是同一物理目录，网关和桥必须
/// 同时拒绝两种拼写。这是物理安全规则，不是官方契约的放宽或收紧。
pub(crate) fn official_workspace_path(path: &str, allow_root: bool) -> Result<(), &'static str> {
    if path.len() > MAX_OFFICIAL_PATH_BYTES {
        return Err("path exceeds the 4096 byte limit");
    }
    if path.contains('\\') {
        return Err("path must use `/` separators");
    }
    if path.contains('\0') {
        return Err("path must not contain NUL");
    }
    if path == OFFICIAL_WORKSPACE_ROOT {
        return if allow_root {
            Ok(())
        } else {
            Err("path must name a file under /workspace/")
        };
    }
    let Some(rest) = path.strip_prefix("/workspace/") else {
        return Err("path must be an absolute path under /workspace");
    };
    let mut segments = rest.split('/');
    let first = segments.next().unwrap_or_default();
    let mut components = 0;
    for segment in std::iter::once(first).chain(segments) {
        if segment.is_empty() {
            return Err("path must not contain empty segments");
        }
        if matches!(segment, "." | "..") {
            return Err("path must not contain `.` or `..` segments");
        }
        components += 1;
        if components > MAX_OFFICIAL_PATH_COMPONENTS {
            return Err("path has too many components");
        }
    }
    let first_folded = first.to_ascii_lowercase();
    if matches!(first_folded.as_str(), ".codex" | ".managed-agents")
        || first_folded.starts_with(".managed-agents-")
    {
        return Err("path must not target a reserved directory");
    }
    if path.eq_ignore_ascii_case("/workspace/outputs") {
        return Err("path must not be the reserved outputs directory");
    }
    Ok(())
}

#[cfg(test)]
#[path = "workspace_test.rs"]
mod tests;
