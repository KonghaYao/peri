//! Translate Peri's single tool policy parser into Swarm admission errors.
//! Older persisted declarations must remain readable even if no longer valid.

use peri_acp_types::mcp_tool_policy::{ToolAllowlist, TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE};
use serde_json::{json, Value};

use crate::domain::{McpToolSpec, SwarmError};

/// Validate an incoming declaration before reserving a session. Keep the
/// caller's original shape for durable attach comparisons.
pub(crate) fn check(value: &Value, field: &str) -> Result<(), SwarmError> {
    ToolAllowlist::parse(value).map(|_| ()).map_err(|error| {
        let path = match error.path.as_str() {
            "" => field.to_owned(),
            suffix if suffix.starts_with('[') => format!("{field}{suffix}"),
            suffix => format!("{field}.{suffix}"),
        };
        match error.reason {
            TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE => {
                SwarmError::unsupported_contract_field(&path, error.reason)
            }
            reason => SwarmError::invalid_input(reason).with_details(json!({ "field": path })),
        }
    })
}

/// Uninterpretable legacy values close all tools for this connection. Do
/// not rewrite the row or log potentially sensitive declaration contents.
pub(super) fn forwarded_allowed_tools(tool: &McpToolSpec) -> Option<Value> {
    let value = tool.allowed_tools.as_ref()?;
    match ToolAllowlist::parse(value) {
        Ok(_) => Some(value.clone()),
        Err(error) => {
            tracing::warn!(
                target: "mcp.tool_policy",
                server = %tool.server_label,
                reason = error.reason,
                "invalid stored allowed_tools, forwarding an empty list until agent.tools is updated"
            );
            Some(Value::Array(Vec::new()))
        }
    }
}
