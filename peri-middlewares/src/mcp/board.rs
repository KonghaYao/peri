//! Host policy for the separately distributed rs-board binary.
//! Transport, cancellation, reconnect and shutdown all use the ordinary MCP pool.
pub(super) mod model;
use super::{ConfigSource, McpClientHandle, McpClientPool, McpConfigFile, McpServerConfig, Tool};
use peri_acp_types::mcp_tool_policy::ToolAllowlist;
use peri_acp_types::plugin::BoardStdio;
use std::sync::Arc;

pub(crate) const BOARD_MODEL_TOOLS: &[&str] = &[
    "channels",
    "read",
    "post",
    "reply",
    "inbox",
    "search",
    "tasks",
    "task_create",
    "task_update",
];
const HOST_TOOLS: &[&str] = &[
    "task_claim",
    "task_claim_ready",
    "task_renew",
    "task_complete",
    "task_fail",
    "task_block",
    "task_release",
    "events",
    "wait",
];

pub(super) use peri_acp_types::builtin_mcp::v5::is_managed_board_server_name as reserved;

/// Overlay *after* plugin, project and ACP merging. Fail closed rather than
/// forwarding private lease proofs to a user-controlled server.
pub(super) fn inject(
    config: &mut McpConfigFile,
    input: Option<&BoardStdio>,
) -> Result<(), &'static str> {
    if config.mcp_servers.keys().any(|name| reserved(name)) {
        return Err("The MCP server name board is reserved for rs-board");
    }
    let Some(input) = input else { return Ok(()) };
    // A late Vault or plugin overlay can replace the local workspace after
    // the host first evaluated session policy. Never start a local sidecar.
    if config
        .mcp_servers
        .get("workspace")
        .is_some_and(|workspace| {
            workspace.url.is_some()
                || matches!(workspace.source, Some(ConfigSource::WorkspaceRemote))
        })
    {
        return Ok(());
    }
    if !input.binary.is_absolute() || !input.dir.is_absolute() || input.profile.trim().is_empty() {
        return Err("Board requires an absolute binary, data directory and a profile");
    }
    let mut server: McpServerConfig = serde_json::from_value(serde_json::json!({
        "command": input.binary.to_str().ok_or("Invalid Board executable path")?,
        "args": ["mcp", "--stdio", "--dir", input.dir.to_str().ok_or("Invalid Board data directory")?, "--profile", input.profile],
        "system_mcp": true,
        "system_mcp_tools": []
    })).map_err(|_| "Invalid Board stdio configuration")?;
    server.source = Some(ConfigSource::BoardStdio);
    let policy = ToolAllowlist::parse(&serde_json::json!(BOARD_MODEL_TOOLS))
        .map_err(|_| "Invalid Board tool policy")?
        .ok_or("Missing Board tool policy")?;
    server.allowed_tools = Some(Arc::new(policy));
    config.mcp_servers.insert("board".into(), server);
    Ok(())
}

pub(super) fn compatible(tools: &[Tool]) -> bool {
    BOARD_MODEL_TOOLS
        .iter()
        .chain(HOST_TOOLS)
        .all(|name| tools.iter().filter(|tool| tool.name == *name).count() == 1)
        && tools.iter().filter(|tool| tool.name == "activity").count() <= 1
}

pub(super) fn trusted(handle: &McpClientHandle) -> bool {
    handle.name == "board"
        && matches!(handle.source, Some(ConfigSource::BoardStdio))
        && handle.url.is_none()
        && compatible(&handle.tools)
}

/// Recheck the handle as well as the bridge name, even for a manually built
/// bridge that lacks the catalog's tool policy.
pub(super) fn model_permitted(handle: &McpClientHandle, server: &str, tool: &str) -> bool {
    if matches!(handle.source, Some(ConfigSource::BoardStdio)) {
        server == "board" && trusted(handle) && BOARD_MODEL_TOOLS.contains(&tool)
    } else {
        !reserved(server) && !reserved(&handle.name)
    }
}

// vb 0.92.0 predates the read-only activity and overview extensions.
// Negotiate these individually, keeping worker leases and model tools intact.
fn prepare_read(tools: &[Tool], name: &str, args: &mut serde_json::Value) -> Result<(), String> {
    if name == "activity" && !tools.iter().any(|tool| tool.name == "activity") {
        return Err("board_upgrade_required".into());
    }
    if name == "tasks"
        && args["overview"] == true
        && !tools.iter().any(|tool| {
            tool.name == "tasks"
                && tool
                    .input_schema
                    .get("properties")
                    .is_some_and(|properties| properties.get("overview").is_some())
        })
    {
        if let Some(fields) = args.as_object_mut() {
            fields.remove("overview");
        }
    }
    Ok(())
}

impl McpClientPool {
    pub(super) fn board_ready(&self) -> bool {
        self.client("board").is_some_and(|handle| {
            matches!(handle.status, super::ClientStatus::Connected)
                && handle.peer.is_some()
                && trusted(&handle)
        })
    }

    pub(super) async fn board_request(
        &self,
        name: &str,
        mut args: serde_json::Value,
    ) -> Result<String, String> {
        if name != "activity" && !HOST_TOOLS.contains(&name) && !BOARD_MODEL_TOOLS.contains(&name) {
            return Err("Unknown rs-board command".into());
        }
        if matches!(name, "activity" | "tasks") {
            let handle = self
                .client("board")
                .filter(|handle| trusted(handle))
                .ok_or_else(|| "Board requires a trusted rs-board stdio connection".to_owned())?;
            prepare_read(&handle.tools, name, &mut args)?;
        }
        // instance_handle checks the source on the exact generation used for the call.
        self.call_instance_tool("board", name, args, None).await
    }
}

#[cfg(test)]
#[path = "board_test.rs"]
mod tests;
