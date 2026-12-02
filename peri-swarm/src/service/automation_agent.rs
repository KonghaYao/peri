//! Automation target → saved-Agent resolution (`plan §3.4`).
//!
//! The create/update path uses this module to reject an inapplicable saved
//! agent with `422` before a row exists. Delivery does not resolve a saved
//! target here: it forwards the typed [`crate::domain::SavedAgentSelection`] and
//! the session create owner reads the registry once and freezes the snapshot,
//! so an edit made after the automation was created surfaces as
//! `agent_config_unsupported` on that invocation instead of a changed session.
//! One definition of "applicable" serves every path.

use std::collections::BTreeMap;

use crate::domain::{
    AgentDefinition, AutomationAgentConfig, AutomationTarget, McpHeader, McpToolKind, McpToolSpec,
    PersistedAgentTool, SwarmError,
};
use crate::store::AgentStore;

/// Resolve the target's agent definition for the automation create/update
/// preflight.
///
/// `Ok(None)` is an `existing_session` target (it has no agent configuration).
/// A missing saved agent is the official `404 unknown_agent`.
pub(crate) async fn resolve_definition(
    agents: &dyn AgentStore,
    target: &AutomationTarget,
) -> Result<Option<AgentDefinition>, SwarmError> {
    let AutomationTarget::NewSession {
        agent, agent_id, ..
    } = target
    else {
        return Ok(None);
    };
    if let Some(agent_id) = agent_id {
        let row = agents.get_agent(agent_id).await.map_err(|error| {
            tracing::warn!(
                agent_id,
                error = %error,
                "cannot read the automation target agent"
            );
            SwarmError::registry_unavailable("get_agent")
        })?;
        return row
            .map(|row| Some(row.definition))
            .ok_or_else(|| SwarmError::unknown_saved_agent(agent_id));
    }
    let Some(inline) = agent else {
        return Err(SwarmError::invalid_input(
            "a new_session target needs exactly one of agent or agent_id",
        )
        .with_details(serde_json::json!({ "field": "target.agent" })));
    };
    Ok(Some(definition_from_inline(inline)))
}

/// The runtime boundary of `plan §1.6`: every official field is accepted by the
/// registry, but an automation target must be one this deployment can honour.
pub(crate) fn ensure_applicable(definition: &AgentDefinition) -> Result<(), SwarmError> {
    super::agents::ensure_agent_applicable(definition, "target.agent")
}

/// Inline automation agent config → a full definition with the documented
/// defaults. `name`/`metadata` are session-owned and therefore absent. Delivery
/// uses it for an inline target, which stays a `root` session.
pub(crate) fn definition_from_inline(config: &AutomationAgentConfig) -> AgentDefinition {
    AgentDefinition {
        model: config.model.clone(),
        instructions: config.instructions.clone(),
        name: None,
        metadata: BTreeMap::new(),
        tools: config.tools.clone(),
        multi_agent: config.multi_agent,
        reasoning: config.reasoning,
        service_tier: config.service_tier,
        text: config.text.clone(),
        compaction: config.compaction,
        experimental: config.experimental,
    }
}

/// Map every applicable MCP declaration to the session-create tool shape.
///
/// [`ensure_applicable`] already rejected the other variants and `stdio`; the
/// checks stay defensive so a drifted saved definition cannot silently become a
/// different session.
pub(crate) fn mcp_tools(definition: &AgentDefinition) -> Result<Vec<McpToolSpec>, SwarmError> {
    let mut tools = Vec::with_capacity(definition.tools.len());
    for (index, tool) in definition.tools.iter().enumerate() {
        let PersistedAgentTool::Mcp(mcp) = tool else {
            return Err(SwarmError::unsupported_tool(
                tool.kind(),
                &format!("target.agent.tools[{index}].type"),
            ));
        };
        let crate::domain::McpTransport::Http {
            headers,
            server_url,
        } = &mcp.transport
        else {
            return Err(SwarmError::unsupported_mcp_transport(
                "stdio",
                &format!("target.agent.tools[{index}].transport.type"),
            ));
        };
        tools.push(McpToolSpec {
            kind: McpToolKind::Mcp,
            server_label: mcp.server_label.clone(),
            server_url: server_url.clone(),
            headers: headers
                .iter()
                .map(|(name, value)| McpHeader {
                    name: name.clone(),
                    value: value.clone(),
                })
                .collect(),
            require_approval: None,
            allowed_tools: mcp
                .allowed_tools
                .as_ref()
                .map(|names| serde_json::json!(names)),
            extra: serde_json::Map::new(),
        });
    }
    Ok(tools)
}
