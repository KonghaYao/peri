//! Shared behavior used by the independently packaged builtin MCP instances.

pub use peri_mcp_core::agent_definition;

/// Canonical investigation role published by workspace and standalone web MCP.
pub const EXPLORER_AGENT: &str = include_str!("agents/explorer.md");
pub mod context_archive;
pub mod failure;
mod helpers;
mod numeric;
mod private_temp;
pub mod process_env;
pub mod result_mapping;
pub use peri_mcp_core::{invocation, task_owner};

pub use helpers::{
    invoke_tool_call, invoke_tool_call_with_context, list_tools_of, rmcp_tool_from_base,
    server_info,
};
pub use numeric::parse_optional_u64;

pub mod shell;
mod shell_executor;
pub mod shell_output;
pub mod standalone;

#[cfg(all(test, unix))]
mod shell_session_complete_test;

#[must_use]
pub fn create_local_task_manager() -> peri_agent::agent::async_tasks::TaskManager {
    peri_agent::agent::async_tasks::TaskManager::with_shell_executor(std::sync::Arc::new(
        shell_executor::LocalShellExecutor,
    ))
}
pub mod workspace;
