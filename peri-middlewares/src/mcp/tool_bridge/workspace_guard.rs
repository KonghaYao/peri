use anyhow::{ensure, Result};
use peri_acp_types::{
    builtin_mcp::{capability_of_original_tool, is_v5_server_name},
    workspace_execution::{WorkspaceLease, WorkspaceSlot},
};
use serde_json::Value;

/// The workflow runner owns a native cwd, Git baseline, scriptPath loader
/// and replay journal. A journal has no workspace epoch, so even after
/// returning to local it cannot establish which execution produced it.
pub(super) fn admit(
    slot: Option<WorkspaceSlot>,
    builtin: Option<&str>,
    original: &str,
    input: &Value,
) -> Result<Option<WorkspaceLease>> {
    let Some(slot) = slot else {
        return Ok(None);
    };
    let lease = slot.try_acquire()?;
    let workflow = builtin.is_some_and(|name| {
        name == "workflow"
            || (is_v5_server_name(name)
                && capability_of_original_tool(original)
                    .is_some_and(|(capability, _)| capability.legacy_instance == "workflow"))
    });
    if workflow && original == "Workflow" {
        ensure!(
            lease.transport.is_none(),
            "Workflow requires a local workspace"
        );
        ensure!(
            lease.epoch == 0 || input.get("resumeFromRunId").is_none(),
            "Workflow replay unavailable after switching workspaces"
        );
    }
    Ok(Some(lease))
}

#[cfg(test)]
#[path = "workspace_guard_test.rs"]
mod tests;
