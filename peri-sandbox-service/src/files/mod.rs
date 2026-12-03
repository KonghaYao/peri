//! Workspace file reads and writes for the native Sandbox v1 API.

use std::path::Path;

use crate::bindings::is_sandbox_id;
use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::SandboxDescription;

mod bridge;
#[cfg(unix)]
mod confined;
#[cfg(not(unix))]
#[path = "confined_stub.rs"]
mod confined;
mod path;
pub(crate) mod v1;
#[cfg(unix)]
mod walk;
#[cfg(not(unix))]
#[path = "walk_stub.rs"]
mod walk;
mod write;

pub(crate) use self::bridge::FileBridge;

/// Maximum accepted upload size.
pub(crate) const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum directory entries visited by one list request.
const MAX_LIST_ENTRIES: usize = 50_000;

const UNMANAGED_BRIDGE: &str = "workspace layout is not managed by this bridge.";

/// 只服务 `<root>/<sandboxId>/workspace`；`bindings.workspacePath` 不参与定位。
///
/// 绑定里的路径只用来与派生路径比对：被编辑过的 `bindings.json` 能改出任意绝对
/// 路径，按它读取会把文件面引出受管理根目录，因此不一致即 409。
fn assert_managed_workspace(
    root: &Path,
    description: &SandboxDescription,
) -> Result<(), SwarmError> {
    let unmanaged = || SwarmError::new(ErrorCode::FileConflict, UNMANAGED_BRIDGE);
    if !is_sandbox_id(&description.sandbox_id) {
        return Err(unmanaged());
    }
    let expected = root.join(&description.sandbox_id).join("workspace");
    let expected_text = expected.to_str().ok_or_else(unmanaged)?;
    // Bun 存的是输入根字符串（未 realpath）；macOS `/tmp` 与服务 canonical 根
    // `/private/tmp` 指向同一位置时必须仍视为受管理工作区（迁移契约）。
    if !crate::paths::same_resolved_path(
        Path::new(&description.workspace_path),
        Path::new(expected_text),
    ) {
        return Err(unmanaged());
    }
    Ok(())
}
