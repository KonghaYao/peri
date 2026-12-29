//! DiscoverMCP —— 唯一的 MCP 域发现与刷新工具（deferred、namespace=meta）。
//!
//! JSON-RPC 风格入参（`{method, params}`），错误契约 `{error:{code,message}}`
//! （无 id）：未知 method `-32601`、参数错误 `-32602`、server 不存在/未连接
//! `-32000`。`search/list/detail` 为只读查询：数据来自会话工具目录、pool
//! 只读快照与 registry，不调用任何 MCP tools/call、read_resource、ToolInvoke、
//! build_tool_bridges。`update` 是唯一写路径，经由 pool 的磁盘刷新服务刷新
//! 当前会话的指定 server，错误额外携带 `error.data.{kind,retryable}`。

use std::fmt;
use std::fmt::{Debug, Formatter};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use parking_lot::RwLock;
use peri_acp_types::mcp_skills::McpSkillRegistry;
use peri_acp_types::skills::SkillMetadata;
use peri_acp_types::skills::SkillOrigin;
use peri_agent::agent::stages::SharedToolMap;
use peri_agent::tools::BaseTool;
use peri_agent::tools::ToolContext;
use rmcp::model::Tool;
use serde_json::{json, Value};

use super::agent_registry::McpAgentRegistry;
use super::client::ClientStatus;
use super::client::McpClientPool;
use super::client::OAuthStatus;
use super::config::ConfigSource;

#[cfg(test)]
#[path = "discover_tool_test.rs"]
mod tests;

#[path = "discover_tool/discover_mcp_tool.rs"]
mod discover_mcp_tool;
#[path = "discover_tool/update_action.rs"]
mod update_action;
#[cfg(test)]
use discover_mcp_tool::sort_key;
pub use discover_mcp_tool::DiscoverMCPTool;
