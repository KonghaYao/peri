use std::collections::BTreeMap;
use std::sync::Arc;

use peri_acp_types::builtin_mcp::{capability_of_original_tool, BUILTIN_V5_SERVER_NAME};
use peri_acp_types::skills::SKILL_TOOL_NAME;
use peri_agent::tools::BaseTool;

use crate::tool_search::{TOOL_INVOKE_NAME, TOOL_SEARCH_NAME};

pub(super) fn available_workflow(
    tools: &BTreeMap<String, Arc<dyn BaseTool>>,
) -> Option<&'static str> {
    let host_tools = [
        ("Agent", "interaction"),
        (SKILL_TOOL_NAME, "skills"),
        (TOOL_SEARCH_NAME, "meta"),
        (TOOL_INVOKE_NAME, "meta"),
    ];
    if !host_tools.iter().all(|&(name, namespace)| {
        tools.get(name).is_some_and(|tool| {
            tool.mcp_server_name().is_none()
                && tool.namespace() == Some(namespace)
                && tool.is_direct()
                && tool.visible_to_model()
        })
    }) {
        return None;
    }

    let (capability, workflow) = capability_of_original_tool("Workflow")?;
    [
        (BUILTIN_V5_SERVER_NAME, workflow.model_name),
        (capability.legacy_instance, workflow.legacy_name),
    ]
    .into_iter()
    .find_map(|(instance, name)| {
        let tool = tools.get(name)?;
        (tool.builtin_mcp_instance() == Some(instance)
            && tool.mcp_tool_name() == Some(workflow.original_name)
            && tool.visible_to_model())
        .then_some(name)
    })
}

pub(super) fn guidance(workflow: &str) -> String {
    format!(
        "Use one Agent for a substantive deliverable with one owner. \
         When one deliverable needs dependent roles or a join of independent evidence, first \
         load the bundled ultracode skill with SkillTool. Verify its builtin entry point \
         (skill://builtin/ultracode/SKILL.md) and follow its preflight before starting one \
         Workflow for the deliverable. Discover the current tool with ToolSearch and invoke \
         its exact registered name, `{workflow}`, through ToolInvoke. Keep simple work direct \
         and honor the user's chosen method. If a required capability becomes unavailable, \
         report that step as blocked. Respect denied approvals across execution routes."
    )
}
