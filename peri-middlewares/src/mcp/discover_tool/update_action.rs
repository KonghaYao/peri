use peri_acp_types::meta_harness::ExecutionProfile;
use peri_agent::tools::ToolContext;
use peri_config::mcp_redact::redact_text;
use serde_json::{json, Value};

use super::super::refresh::{McpRefreshError, McpRefreshStatus};
use super::DiscoverMCPTool;

pub(super) fn invalid_request(message: impl Into<String>) -> Value {
    error_response(-32602, "invalid_request", message.into(), false)
}

pub(super) async fn handle(
    tool: &DiscoverMCPTool,
    params: &Value,
    ctx: &ToolContext<'_>,
    profile: ExecutionProfile,
) -> Value {
    if profile != ExecutionProfile::Main {
        return error_response(
            -32000,
            "update_unavailable",
            "update 仅允许主执行身份调用",
            false,
        );
    }
    let Some(server) = params.get("server") else {
        return invalid_request("缺少 server 参数（string）");
    };
    let Some(server) = server.as_str() else {
        return invalid_request("server must be a string");
    };
    let session_id = tool.session_id.as_deref().unwrap_or("");
    match tool
        .pool
        .refresh_server_from_disk(session_id, server, &ctx.cancellation)
        .await
    {
        Ok(outcome) => json!({
            "server": outcome.server,
            "status": status_label(outcome.status),
            "source": outcome.source,
            "generation": outcome.generation,
        }),
        Err(error) => refresh_error_response(&error),
    }
}

fn status_label(status: McpRefreshStatus) -> &'static str {
    match status {
        McpRefreshStatus::Connected => "connected",
        McpRefreshStatus::NeedsAuthorization => "needs_authorization",
        McpRefreshStatus::Disabled => "disabled",
        McpRefreshStatus::Dynamic => "dynamic",
    }
}

fn refresh_error_response(error: &McpRefreshError) -> Value {
    let (code, retryable) = match error {
        McpRefreshError::InvalidName(_) => (-32602, false),
        McpRefreshError::NotFound { .. } => (-32001, false),
        McpRefreshError::PoolClosed
        | McpRefreshError::ProtectedSource { .. }
        | McpRefreshError::SystemMcp { .. }
        | McpRefreshError::PolicyRelaxation { .. } => (-32000, false),
        McpRefreshError::InvalidConfig { .. }
        | McpRefreshError::Busy { .. }
        | McpRefreshError::Cancelled { .. } => (-32000, true),
        McpRefreshError::NotReady
        | McpRefreshError::ShutdownIncomplete { .. }
        | McpRefreshError::StartupFailed { .. }
        | McpRefreshError::MissingDependencies { .. }
        | McpRefreshError::Internal { .. } => (-32603, true),
    };
    error_response(
        code,
        error.kind(),
        redact_text(&error.to_string()),
        retryable,
    )
}

fn error_response(
    code: i64,
    kind: &'static str,
    message: impl Into<String>,
    retryable: bool,
) -> Value {
    json!({
        "error": {
            "code": code,
            "message": message.into(),
            "data": {
                "kind": kind,
                "retryable": retryable
            }
        }
    })
}
