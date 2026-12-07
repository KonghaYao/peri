//! `peri mcp` Registry Phase 1 CLI（设计 §10.2）。
//!
//! 业务逻辑复用 peri-config 全局写入、peri-middlewares Registry/Doctor、
//! peri-mcp-core 纯转换。本模块只做参数解析、确认与脱敏输出。

mod commands;
mod context;
mod ops;
mod redact;
mod runtime;

pub use commands::{McpCliParser, McpCommand, McpTop, RegistryCommand};
pub use context::resolve_global_settings_path;
pub use ops::{
    doctor_exit_code, install_from_detail_json, run, run_with_runtime, uninstall_local, DoctorExit,
};
pub use runtime::{DisconnectedRuntime, RuntimeApplyReport, SessionRuntime};

#[cfg(test)]
#[path = "mcp_cli_test.rs"]
mod mcp_cli_test;
