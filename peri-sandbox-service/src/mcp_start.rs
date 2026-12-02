//! 隐藏 worker 入口：`peri-sandbox mcp-start peri --capability workspace --stdio
//! --confine-to-workspace --workspace <path>`。
//!
//! 这个子命令只服务同一二进制拉起的沙箱 worker：能力面固定为 `workspace`，
//! 传输固定 stdio，路径约束固定开启。argv 形状与现网 provider 传给 Peri 的一致，
//! 实际服务由 `peri_middlewares::mcp::standalone::run` 提供（唯一权威实现）。
//!
//! 入口在 Tokio 初始化之前分派（见 `main.rs`）；这里只在确认参数后才建 runtime。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use peri_middlewares::mcp::standalone::{self, Options, Target, Transport};

/// worker 唯一启用的能力。
pub const WORKER_CAPABILITY: &str = "workspace";

/// 解析后的 worker 参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpStartOptions {
    workspace: PathBuf,
}

impl McpStartOptions {
    /// 已规范化的 workspace 路径。
    #[must_use]
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }
}

/// argv 或启动错误；只用于 stderr 与退出码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpStartError {
    message: String,
}

impl McpStartError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// 诊断消息。
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for McpStartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for McpStartError {}

/// 解析 worker argv（不含程序名）。
pub fn parse_args(args: &[OsString]) -> Result<McpStartOptions, McpStartError> {
    let mut instance: Option<String> = None;
    let mut stdio = false;
    let mut confine = false;
    let mut capabilities: Vec<String> = Vec::new();
    let mut workspace: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        let raw = args[index]
            .to_str()
            .ok_or_else(|| McpStartError::new("mcp-start arguments must be valid UTF-8"))?;
        match raw {
            "--stdio" => stdio = true,
            "--confine-to-workspace" => confine = true,
            "--capability" => {
                index += 1;
                let value = args
                    .get(index)
                    .and_then(|arg| arg.to_str())
                    .ok_or_else(|| McpStartError::new("--capability requires a value"))?;
                capabilities.extend(split_capabilities(value));
            }
            "--workspace" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| McpStartError::new("--workspace requires a path"))?;
                workspace = Some(PathBuf::from(value));
            }
            "--http" | "--host" | "--port" | "--allowed-host" => {
                return Err(McpStartError::new(format!(
                    "{raw} is not supported: sandbox workers serve MCP over stdio only"
                )));
            }
            _ if raw.starts_with("--capability=") => {
                capabilities.extend(split_capabilities(&raw["--capability=".len()..]));
            }
            _ if raw.starts_with("--workspace=") => {
                workspace = Some(PathBuf::from(&raw["--workspace=".len()..]));
            }
            _ if raw.starts_with('-') => {
                return Err(McpStartError::new(format!("unknown argument: {raw}")));
            }
            _ => {
                if instance.is_some() {
                    return Err(McpStartError::new(format!(
                        "unexpected positional argument: {raw}"
                    )));
                }
                instance = Some(raw.to_owned());
            }
        }
        index += 1;
    }
    if instance.as_deref() != Some("peri") {
        return Err(McpStartError::new(
            "mcp-start requires the `peri` instance name",
        ));
    }
    if !stdio {
        return Err(McpStartError::new("mcp-start requires --stdio"));
    }
    if !confine {
        return Err(McpStartError::new(
            "mcp-start requires --confine-to-workspace",
        ));
    }
    if capabilities.is_empty() {
        return Err(McpStartError::new(
            "mcp-start requires --capability workspace",
        ));
    }
    if capabilities
        .iter()
        .any(|capability| capability != WORKER_CAPABILITY)
    {
        return Err(McpStartError::new(format!(
            "sandbox workers only serve the `{WORKER_CAPABILITY}` capability"
        )));
    }
    let workspace =
        workspace.ok_or_else(|| McpStartError::new("mcp-start requires --workspace"))?;
    let workspace = workspace.canonicalize().map_err(|error| {
        McpStartError::new(format!(
            "cannot resolve workspace {}: {error}",
            workspace.display()
        ))
    })?;
    if !workspace.is_dir() {
        return Err(McpStartError::new(format!(
            "workspace is not a directory: {}",
            workspace.display()
        )));
    }
    Ok(McpStartOptions { workspace })
}

fn split_capabilities(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 建立 runtime 并服务 Workspace MCP，直到 stdio 关闭。
///
/// 不初始化 tracing：stdout 是 MCP 协议通道，日志必须保持安静。
pub fn run(options: McpStartOptions) -> Result<(), McpStartError> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            McpStartError::new(format!("cannot build the worker Tokio runtime: {error}"))
        })?;
    runtime
        .block_on(standalone::run(Options {
            target: Target::Capabilities(vec![WORKER_CAPABILITY.to_owned()]),
            transport: Transport::Stdio,
            workspace: options.workspace,
            confine_to_workspace: true,
        }))
        .map_err(|error| McpStartError::new(format!("workspace MCP exited with an error: {error}")))
}

#[cfg(test)]
#[path = "mcp_start_test.rs"]
mod tests;
