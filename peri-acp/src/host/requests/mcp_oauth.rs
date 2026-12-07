//! MCP OAuth 授权交互命令 handler（专用 peri.oauth + legacy TUI 兼容）：
//! mcp/list / oauth_start / oauth_callback / oauth_cancel（自 requests.rs
//! 拆出，请求分发见 `host/requests.rs`）。

use peri_acp_types::ports::{
    McpOAuthStartDisposition, McpServerConnectionStatus, McpServerOAuthStatus,
};
use serde_json::Value;

use super::super::connection::ConnectionFacts;
use super::super::AcpServerConfig;
use crate::transport::types::AcpError;

pub(super) fn handle_list(
    _params: &Value,
    cfg: &AcpServerConfig,
    connection: &ConnectionFacts,
    control_enabled: bool,
) -> Result<Value, AcpError> {
    // 目录投影供两类 OAuth 客户端共享：safe（peri.oauth，flow 管理面）与
    // legacy（peri.agentEvent，TUI 面板数据源）；两者都未协商时 fail closed。
    let caps = &connection.admission_caps;
    if !connection.mcp_control_v1 && !caps.oauth && !caps.agent_event {
        return Err(AcpError::new(-32601, "OAuth capability not negotiated"));
    }
    let pool = cfg
        .mcp_pool
        .clone()
        .ok_or_else(|| AcpError::new(-32603, "mcp pool not available"))?;
    let mut servers = pool
        .server_infos()
        .map_err(|error| AcpError::new(-32603, error))?;
    servers.sort_by(|left, right| left.name.cmp(&right.name));
    let servers = servers
        .into_iter()
        .filter(|server| crate::event::oauth::validate_server_name(&server.name).is_ok())
        .take(256)
        .map(|server| {
            let connection_status = match server.status {
                McpServerConnectionStatus::Connected => "connected",
                McpServerConnectionStatus::Failed => "failed",
                McpServerConnectionStatus::Disconnected => "disconnected",
                McpServerConnectionStatus::Disabled => "disabled",
                McpServerConnectionStatus::Skipped => "skipped",
                McpServerConnectionStatus::Uninitialized => "uninitialized",
            };
            let oauth_status = match server.oauth_status {
                McpServerOAuthStatus::None => "none",
                McpServerOAuthStatus::Authorized => "authorized",
                McpServerOAuthStatus::NeedsAuthorization => "needs_authorization",
            };
            serde_json::json!({
                "name": server.name,
                "transport": server.transport,
                "connectionStatus": connection_status,
                "oauthStatus": oauth_status,
                "activeFlowId": pool.active_oauth_flow(&server.name),
                "toolsCount": server.tool_count,
                "resourcesCount": server.resource_count,
                // 面板详情表格数据：均为有界投影（至多 64 条、文本 160 字符），
                // 全量计数仍以 toolsCount/resourcesCount 为准；subscriptions
                // 由 McpSubscriptionsConfig 自带 camelCase 字段名。
                "tools": server.tools,
                "resources": server.resources,
                "subscriptions": server.subscriptions,
                "version": server.version,
                "connectedAt": server.connected_at,
                "protocolVersion": server.protocol_version,
                // 排障字段：有界安全摘要（160 字符上限，投影侧截断）与
                // HTTP 传输 URL；无失败/stdio 时为 null。
                "errorSummary": server.error_summary,
                "url": server.url,
                "registry": server.registry.as_ref().map(|registry| serde_json::json!({
                    "registry": registry.registry,
                    "name": registry.name,
                    "version": registry.version,
                })),
                "control": if control_enabled { server.control } else { peri_acp_types::mcp_control::McpServerControl::unavailable("session_policy") },
            })
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({ "servers": servers }))
}

pub(super) fn handle_oauth_start(
    params: &Value,
    cfg: &AcpServerConfig,
    connection: &ConnectionFacts,
) -> Result<Value, AcpError> {
    // 用户经 MCP 面板显式发起授权：host pool 异步执行 OAuth 流程
    // （spawn_oauth_flow 内部标记 NeedsAuthorization → run_oauth_flow
    // → AuthorizationNeeded 事件 → TUI 弹 popup）。不阻塞请求。
    let server_name = params
        .get("server_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AcpError::new(-32602, "missing 'server_name'"))?
        .to_string();
    crate::event::oauth::validate_server_name(&server_name)
        .map_err(|error| AcpError::new(-32602, error.to_string()))?;
    let caps = &connection.admission_caps;
    if !caps.oauth && !caps.agent_event {
        return Err(AcpError::new(-32601, "OAuth capability not negotiated"));
    }
    let flow_id = match params.get("flow_id").and_then(Value::as_str) {
        Some(flow_id) => {
            crate::event::oauth::validate_identifier(flow_id)
                .map_err(|error| AcpError::new(-32602, error.to_string()))?;
            flow_id.to_string()
        }
        None if caps.agent_event && !caps.oauth => uuid::Uuid::now_v7().to_string(),
        None => return Err(AcpError::new(-32602, "missing 'flow_id'")),
    };
    let pool = cfg
        .mcp_pool
        .clone()
        .ok_or_else(|| AcpError::new(-32603, "mcp pool not available"))?;
    let disposition = pool
        .spawn_oauth_flow_with_id(&server_name, &flow_id)
        .map_err(|error| AcpError::new(-32603, error))?;
    let (status, active_flow_id) = match disposition {
        McpOAuthStartDisposition::Started => ("started", flow_id.clone()),
        McpOAuthStartDisposition::AlreadyActive => ("already_active", flow_id.clone()),
        McpOAuthStartDisposition::Conflict { active_flow_id } => ("conflict", active_flow_id),
    };
    Ok(serde_json::json!({
        "success": status != "conflict",
        "status": status,
        "flowId": flow_id,
        "activeFlowId": active_flow_id,
    }))
}

pub(super) fn handle_oauth_callback(
    params: &Value,
    cfg: &AcpServerConfig,
    connection: &ConnectionFacts,
) -> Result<Value, AcpError> {
    let caps = &connection.admission_caps;
    if caps.oauth {
        return Err(AcpError::new(
            -32601,
            "peri.oauth uses the loopback callback; callback codes are not accepted over ACP",
        ));
    }
    if !caps.agent_event {
        return Err(AcpError::new(-32601, "OAuth capability not negotiated"));
    }
    let server_name = params
        .get("server_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AcpError::new(-32602, "missing 'server_name'"))?
        .to_string();
    let code = params
        .get("code")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let state = params
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if code.len() > 4096 || state.len() > 4096 {
        return Err(AcpError::new(-32602, "OAuth callback value too long"));
    }
    let pool = cfg
        .mcp_pool
        .clone()
        .ok_or_else(|| AcpError::new(-32603, "mcp pool not available"))?;
    let result = pool.deliver_oauth_callback(&server_name, code, state);
    result
        .map(|_| serde_json::json!({ "success": true }))
        .map_err(|e| AcpError::new(-32603, e))
}

pub(super) fn handle_oauth_cancel(
    params: &Value,
    cfg: &AcpServerConfig,
    connection: &ConnectionFacts,
) -> Result<Value, AcpError> {
    let caps = &connection.admission_caps;
    if !caps.oauth && !caps.agent_event {
        return Err(AcpError::new(-32601, "OAuth capability not negotiated"));
    }
    let pool = cfg
        .mcp_pool
        .clone()
        .ok_or_else(|| AcpError::new(-32603, "mcp pool not available"))?;
    let cancelled = match params.get("flow_id").and_then(Value::as_str) {
        Some(flow_id) => {
            crate::event::oauth::validate_identifier(flow_id)
                .map_err(|error| AcpError::new(-32602, error.to_string()))?;
            pool.cancel_oauth_flow(flow_id)
                .map_err(|error| AcpError::new(-32603, error))?
        }
        None if caps.agent_event && !caps.oauth => {
            let server_name = params
                .get("server_name")
                .and_then(Value::as_str)
                .ok_or_else(|| AcpError::new(-32602, "missing 'server_name'"))?;
            crate::event::oauth::validate_server_name(server_name)
                .map_err(|error| AcpError::new(-32602, error.to_string()))?;
            pool.cancel_oauth_callback(server_name)
                .map_err(|error| AcpError::new(-32603, error))?
        }
        None => return Err(AcpError::new(-32602, "missing 'flow_id'")),
    };
    Ok(serde_json::json!({ "success": true, "cancelled": cancelled }))
}
