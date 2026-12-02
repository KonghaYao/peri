//! 非 unix 的锚定写入占位。
//!
//! 原子写依赖 `openat`/`mkdirat`/`renameat`/`unlinkat` 与目录 fd 上的
//! `O_NOFOLLOW`，只有 unix 宿主能提供；`libc` 依赖也只在 `cfg(unix)` 下声明。
//! 非 unix 构建保留同一签名，写入请求返回 500 `unsupported_environment`，
//! 不影响管理面与 MCP 转发。原生 Windows 路径留到 S6 评估。

use std::path::Path;
use std::time::Instant;

use crate::errors::{ErrorCode, SwarmError};

use super::write::WriteHooks;

/// 非 unix 宿主没有锚定 `openat` 链；文件桥写入在 S6 之前只支持 unix 目标。
pub(crate) fn write_confined(
    _root: &Path,
    _components: &[String],
    _bytes: &[u8],
    _deadline: Instant,
    _hooks: WriteHooks,
) -> Result<(), SwarmError> {
    Err(SwarmError::new(
        ErrorCode::UnsupportedEnvironment,
        "the workspace file bridge requires a unix host.",
    ))
}
