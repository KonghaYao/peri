//! 冷态工具面：`initialize` / `server/discover` / `tools/list` / 通知。
//!
//! 冷态（有预留但实例未启动）的 discovery 不启动 sandbox。快照由同一二进制的
//! 短命 `mcp-start` 在服务启动时取一次，缓存 provider 身份与真实工具表；首个
//! `tools/call` 仍走 manager 的 single-flight 启动路径。
//!
//! 与 Bun `swarm/cold-tools.ts` 对齐的字段：`protocolVersion`、只含 tools 的
//! capabilities、`serverInfo`、带 `peri.swarmColdSnapshot` 的 `_meta`。

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::worker::{ProcessLauncher, WorkerSpec};
use crate::mcp::MCP_PROTOCOL_VERSION;

/// 冷态应答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColdAnswer {
    /// JSON-RPC 结果，按 200 返回。
    Json(Value),
    /// 通知：只回 202 + `mcp-protocol-version`。
    Accepted,
}

/// 启动时缓存的工作区工具快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColdSnapshot {
    provider_name: String,
    provider_version: String,
    tools: Vec<Value>,
}

impl ColdSnapshot {
    /// 测试/降级用空快照：冷态 `tools/list` 返回空表。
    #[must_use]
    pub fn empty() -> Self {
        Self {
            provider_name: "peri".to_owned(),
            provider_version: "unknown".to_owned(),
            tools: Vec::new(),
        }
    }

    /// 用同一二进制的短命 worker 取一次 `initialize` / `tools/list`。
    ///
    /// 临时工作区只用于满足 `mcp-start --workspace` 的目录约束；取完即删。
    pub async fn load_for_service(launcher: &ProcessLauncher) -> Result<Self, SwarmError> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let workspace =
            std::env::temp_dir().join(format!("peri-sandbox-cold-{}-{nanos}", std::process::id()));
        let mut builder = tokio::fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&workspace).await.map_err(|error| {
            SwarmError::new(
                ErrorCode::InvalidConfig,
                format!(
                    "cannot create the cold snapshot workspace {}: {error}",
                    workspace.display()
                ),
            )
        })?;
        let snapshot = Self::load(launcher, workspace.clone()).await;
        let _ = tokio::fs::remove_dir_all(&workspace).await;
        snapshot
    }

    /// 用同一二进制的短命 worker 取一次 `initialize` / `tools/list`。
    pub async fn load(launcher: &ProcessLauncher, workspace: PathBuf) -> Result<Self, SwarmError> {
        let launched = launcher
            .start_with_report(WorkerSpec {
                sandbox_id: "sbx_cold_snapshot".to_owned(),
                run_id: "run_cold_snapshot".to_owned(),
                workspace_path: workspace,
            })
            .await
            .map_err(|error| {
                SwarmError::new(
                    ErrorCode::InvalidConfig,
                    format!("cold workspace snapshot failed: {error}"),
                )
            })?;
        let snapshot = Self {
            provider_name: launched.server.name.clone(),
            provider_version: launched.server.version.clone(),
            tools: launched.tool_definitions.clone(),
        };
        if let Err(error) = launched.worker.stop().await {
            tracing::warn!(
                error = %error.message(),
                "cold snapshot worker did not stop cleanly"
            );
        }
        Ok(snapshot)
    }

    /// provider 身份（`serverInfo`）。
    #[must_use]
    pub fn server_info(&self) -> Value {
        json!({
            "name": self.provider_name,
            "version": self.provider_version,
        })
    }

    /// 冷态工具名。
    #[must_use]
    pub fn tool_names(&self) -> Vec<&str> {
        self.tools
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str))
            .collect()
    }

    /// 解析一条冷态 JSON-RPC 消息；`None` 表示必须启动实例。
    #[must_use]
    pub fn answer(&self, message: &Value) -> Option<ColdAnswer> {
        let method = message.get("method").and_then(Value::as_str)?;
        if message.get("id").is_none() {
            // 通知（含 notifications/initialized）不启动实例。
            return Some(ColdAnswer::Accepted);
        }
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": self.server_info(),
                "_meta": self.meta(),
            }),
            "server/discover" => json!({
                "resultType": "complete",
                "supportedVersions": [MCP_PROTOCOL_VERSION],
                "capabilities": { "tools": { "listChanged": false } },
                "ttlMs": 0,
                "cacheScope": "private",
                "_meta": self.meta(),
            }),
            "tools/list" => json!({
                "resultType": "complete",
                "ttlMs": 0,
                "cacheScope": "private",
                "tools": self.tools,
                "_meta": self.meta(),
            }),
            "ping" => json!({
                "resultType": "complete",
                "_meta": self.meta(),
            }),
            _ => return None,
        };
        Some(ColdAnswer::Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        })))
    }

    fn meta(&self) -> Value {
        json!({
            "io.modelcontextprotocol/serverInfo": self.server_info(),
            "peri.swarmColdSnapshot": true,
            "providerVersion": self.provider_version,
            "peri.swarmProviderVersion": self.provider_version,
            "peri.swarmDiagnostics": {
                "providerVersion": {
                    "expected": self.provider_version,
                    "actual": self.provider_version,
                    "consistent": true,
                },
                "snapshot": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "source": "peri-sandbox mcp-start --capability workspace --stdio --confine-to-workspace",
                    "digest": Value::Null,
                },
            },
        })
    }
}

#[cfg(test)]
#[path = "cold_test.rs"]
mod tests;
