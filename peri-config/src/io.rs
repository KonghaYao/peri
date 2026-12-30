//! Deployment-specific configuration data plane.
//! All hosts use the MCP configuration service.

use std::path::PathBuf;

pub use peri_mcp_config::{
    canonicalize, current_dir, exists, global_config_path, home_dir, read_environment, read_text,
    same_file, set_global_config_path, write_text_atomic, write_text_if_unchanged,
};

/// 全局 MCP 配置文件路径：与全局 settings 同目录的 `.mcp.json`。
#[must_use]
pub fn global_mcp_config_path() -> PathBuf {
    crate::mcp::global_mcp_path(&global_config_path())
}
