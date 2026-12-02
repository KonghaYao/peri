//! 非 unix 的只读遍历占位。
//!
//! 锚定遍历依赖 `openat(O_NOFOLLOW|O_DIRECTORY)` 与目录 fd 上的 `readdir`，只有
//! unix 宿主能提供。Cargo 的 `libc` 依赖也只在 `cfg(unix)` 下声明；非 unix 构建
//! 保留同一类型与签名，文件桥请求返回 500 `unsupported_environment`，不影响
//! 管理面与 MCP 转发。S6 的平台 launcher 落地时再评估原生 Windows 路径。

use std::path::Path;

use crate::errors::{ErrorCode, SwarmError};

/// 扫描到的一个普通文件；`segments` 从 `/workspace` 起（含过滤前缀）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScannedEntry {
    pub(crate) segments: Vec<String>,
    pub(crate) size_bytes: u64,
}

/// 一次扫描的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScanOutcome {
    pub(crate) entries: Vec<ScannedEntry>,
    /// 访问过的目录项数（预算计数）。
    pub(crate) visited: usize,
}

/// 非 unix 宿主没有 `openat` 锚定；文件桥在 S6 之前只支持 unix 目标。
pub(crate) fn scan_workspace(
    _root: &Path,
    _sandbox_id: &str,
    _filter: &[String],
    _max_entries: usize,
) -> Result<Option<ScanOutcome>, SwarmError> {
    Err(SwarmError::new(
        ErrorCode::UnsupportedEnvironment,
        "the workspace file bridge requires a unix host.",
    ))
}
