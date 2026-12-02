//! Saved-agent resolution for interactive sessions (`plan §4.1`–§4.3).
//!
//! The session owner calls this module after reading the existing row and
//! before any environment/Vault reservation, host start or input acceptance:
//!
//! - a new row resolves the saved definition once through the same
//!   `swarm_agents()` port the registry CRUD uses, merges the request-local
//!   overrides and freezes the effective configuration into the row;
//! - an existing row never re-reads the registry: the stored snapshot is the
//!   identity, and explicit overrides are validated then compared against it.
//!
//! Applicability has exactly one table (`service::agents`), consumed by both the
//! registry/automation path and this module.

use std::collections::BTreeMap;

use crate::domain::{
    AgentDefinition, McpAgentTool, McpConnectionOrigin, McpHeader, McpToolSpec, McpTransport,
    PersistedAgentTool, SavedAgentSelection, SessionAgentAttributes, SwarmError, UpdateField,
    SESSION_AGENT_ROOT_ID,
};
use crate::store::{SwarmSessionRow, SwarmStore};

use super::agents::ensure_agent_applicable;

/// The historical fixed-session agent fields (`model`/`instructions`/`tools`).
#[derive(Clone)]
pub(crate) struct SessionAgentFields {
    pub model: Option<String>,
    pub instructions: Option<String>,
    pub mcp_tools: Vec<McpToolSpec>,
}

/// Effective configuration of a brand-new session.
#[derive(Debug)]
pub(crate) struct ResolvedCreateAgent {
    pub agent_id: String,
    pub attributes: SessionAgentAttributes,
    pub model: Option<String>,
    pub instructions: Option<String>,
    pub mcp_tools: Vec<McpToolSpec>,
}

/// Requested configuration of an attach, compared with the stored snapshot.
#[derive(Debug)]
pub(crate) struct EffectiveSessionAgent {
    pub saved: bool,
    pub model: Option<String>,
    pub instructions: Option<String>,
    pub mcp_tools: Vec<McpToolSpec>,
    pub attributes: SessionAgentAttributes,
}

/// Resolve a create against the registry when a selection is present.
///
/// The no-selection path returns the caller's legacy values unchanged; the
/// persistence owner still applies the deployment model rule.
pub(crate) async fn resolve_create(
    store: &dyn SwarmStore,
    selection: Option<&SavedAgentSelection>,
    legacy: SessionAgentFields,
) -> Result<ResolvedCreateAgent, SwarmError> {
    let Some(selection) = selection else {
        return Ok(ResolvedCreateAgent {
            agent_id: SESSION_AGENT_ROOT_ID.to_owned(),
            attributes: SessionAgentAttributes::default(),
            model: legacy.model,
            instructions: legacy.instructions,
            mcp_tools: legacy.mcp_tools,
        });
    };
    let row = lookup_saved_agent(store, &selection.id).await?;
    // The typed view participates in the applicability matrix only. The runtime
    // tools are not rebuilt from it: `PersistedAgentTool` has no slot for the
    // Peri extensions (`require_approval`, `defer_loading`) or the filter-object
    // `allowed_tools`, so a round trip would silently drop them.
    let definition = apply_create_overrides(&row.definition, selection);
    ensure_agent_applicable(&definition, selection.path_prefix())?;
    let mcp_tools = match &selection.overrides.tools {
        UpdateField::Set(tools) => tools.clone(),
        UpdateField::Clear => Vec::new(),
        UpdateField::Keep => runtime_tools(&row.definition)?,
    };
    Ok(ResolvedCreateAgent {
        agent_id: row.id,
        attributes: SessionAgentAttributes {
            name: definition.name,
            reasoning: definition.reasoning,
            text: definition.text,
            service_tier: definition.service_tier,
            multi_agent: definition.multi_agent,
            compaction: definition.compaction,
            experimental: definition.experimental,
        },
        model: Some(definition.model),
        instructions: definition.instructions,
        mcp_tools,
    })
}

/// Resolve an attach without touching the registry.
///
/// The requested identity is `root` when no selector is present. A mismatch in
/// either direction is `409 identity_conflict` on `agent_id`; the same saved id
/// keeps the persisted configuration and only applies explicit overrides.
pub(crate) fn resolve_attach(
    row: &SwarmSessionRow,
    selection: Option<&SavedAgentSelection>,
    legacy: SessionAgentFields,
) -> Result<EffectiveSessionAgent, SwarmError> {
    let Some(selection) = selection else {
        if row.agent_id != SESSION_AGENT_ROOT_ID {
            return Err(identity_conflict(
                "agent_id",
                "logicalId already exists with a different saved agent",
            ));
        }
        return Ok(EffectiveSessionAgent {
            saved: false,
            model: legacy.model,
            instructions: legacy.instructions,
            mcp_tools: legacy.mcp_tools,
            attributes: row.agent.clone(),
        });
    };
    if selection.id == SESSION_AGENT_ROOT_ID {
        // `agent_id: "root"` never selects the saved registry, even against an
        // existing root row: it is an unknown saved agent, not an attach.
        return Err(SwarmError::unknown_saved_agent(SESSION_AGENT_ROOT_ID));
    }
    if row.agent_id != selection.id {
        return Err(identity_conflict(
            "agent_id",
            "logicalId already exists with a different saved agent",
        ));
    }
    let effective = apply_attach_overrides(row, selection);
    ensure_agent_applicable(&as_definition(&effective), selection.path_prefix())?;
    Ok(effective)
}

/// Compare the requested configuration with the stored snapshot.
///
/// `resolved_model` is the deployment-resolved model of
/// [`EffectiveSessionAgent::model`]; a difference stays the existing
/// `400 model_not_supported`. Omitted legacy fields keep their historical
/// "not compared" rule.
pub(crate) fn compare_attach(
    row: &SwarmSessionRow,
    effective: &EffectiveSessionAgent,
    resolved_model: Option<String>,
) -> Result<(), SwarmError> {
    if resolved_model != row.model {
        return Err(SwarmError::new(
            crate::domain::ErrorKind::BadRequest,
            crate::domain::ErrorCode::ModelNotSupported,
            "requested model differs from the session model",
        )
        .with_details(serde_json::json!({
            "configured": row.model,
            "requested": resolved_model,
        })));
    }
    if effective.saved {
        if effective.instructions != row.instructions {
            return Err(identity_conflict(
                "agent.instructions",
                "logicalId already exists with different instructions",
            ));
        }
        if effective.mcp_tools != row.mcp_tools {
            return Err(identity_conflict(
                "agent.tools",
                "logicalId already exists with a different MCP tool declaration",
            ));
        }
        for (name, differs) in [
            (
                "agent.reasoning",
                effective.attributes.reasoning != row.agent.reasoning,
            ),
            ("agent.text", effective.attributes.text != row.agent.text),
            (
                "agent.service_tier",
                effective.attributes.service_tier != row.agent.service_tier,
            ),
            (
                "agent.multi_agent",
                effective.attributes.multi_agent != row.agent.multi_agent,
            ),
            (
                "agent.compaction",
                effective.attributes.compaction != row.agent.compaction,
            ),
            (
                "agent.experimental",
                effective.attributes.experimental != row.agent.experimental,
            ),
        ] {
            if differs {
                return Err(identity_conflict(
                    name,
                    "logicalId already exists with a different agent configuration",
                ));
            }
        }
        return Ok(());
    }
    if let Some(instructions) = &effective.instructions {
        if row.instructions.as_ref() != Some(instructions) {
            return Err(identity_conflict(
                "instructions",
                "logicalId already exists with different instructions",
            ));
        }
    }
    if effective.mcp_tools != row.mcp_tools {
        return Err(identity_conflict(
            "tools",
            "logicalId already exists with a different MCP tool declaration",
        ));
    }
    Ok(())
}

fn identity_conflict(field: &str, message: &str) -> SwarmError {
    SwarmError::new(
        crate::domain::ErrorKind::Conflict,
        crate::domain::ErrorCode::IdentityConflict,
        message,
    )
    .with_details(serde_json::json!({ "field": field }))
}

async fn lookup_saved_agent(
    store: &dyn SwarmStore,
    id: &str,
) -> Result<crate::domain::AgentRow, SwarmError> {
    let agents = store.swarm_agents().map_err(|error| {
        tracing::warn!(
            operation = "agents",
            error = %error,
            "saved agent port is unavailable for session create"
        );
        SwarmError::registry_unavailable("agents")
    })?;
    match agents.get_agent(id).await {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err(SwarmError::unknown_saved_agent(id)),
        Err(error) => {
            tracing::warn!(
                operation = "get_agent",
                error = %error,
                "saved agent lookup failed for session create"
            );
            Err(SwarmError::registry_unavailable("get_agent"))
        }
    }
}

fn apply_create_overrides(
    base: &AgentDefinition,
    selection: &SavedAgentSelection,
) -> AgentDefinition {
    let overrides = &selection.overrides;
    let mut definition = base.clone();
    apply_overrides(&mut definition, overrides);
    definition
}

fn apply_attach_overrides(
    row: &SwarmSessionRow,
    selection: &SavedAgentSelection,
) -> EffectiveSessionAgent {
    let mut attributes = row.agent.clone();
    apply_attribute_overrides(&mut attributes, &selection.overrides);
    EffectiveSessionAgent {
        saved: true,
        model: match &selection.overrides.model {
            UpdateField::Set(model) => Some(model.clone()),
            UpdateField::Keep | UpdateField::Clear => row.model.clone(),
        },
        instructions: match &selection.overrides.instructions {
            UpdateField::Set(instructions) => Some(instructions.clone()),
            UpdateField::Clear => None,
            UpdateField::Keep => row.instructions.clone(),
        },
        mcp_tools: match &selection.overrides.tools {
            UpdateField::Set(tools) => tools.clone(),
            UpdateField::Clear => Vec::new(),
            UpdateField::Keep => row.mcp_tools.clone(),
        },
        attributes,
    }
}

fn apply_overrides(
    definition: &mut AgentDefinition,
    overrides: &crate::domain::SessionAgentOverrides,
) {
    if let UpdateField::Set(model) = &overrides.model {
        definition.model.clone_from(model);
    }
    match &overrides.instructions {
        UpdateField::Keep => {}
        UpdateField::Clear => definition.instructions = None,
        UpdateField::Set(instructions) => definition.instructions = Some(instructions.clone()),
    }
    match &overrides.tools {
        UpdateField::Keep => {}
        UpdateField::Clear => definition.tools = Vec::new(),
        UpdateField::Set(tools) => {
            definition.tools = tools.iter().map(persisted_tool).collect();
        }
    }
    match &overrides.reasoning {
        UpdateField::Keep => {}
        UpdateField::Clear => definition.reasoning = crate::domain::AgentReasoning::default(),
        UpdateField::Set(reasoning) => definition.reasoning = *reasoning,
    }
    match &overrides.text {
        UpdateField::Keep => {}
        UpdateField::Clear => definition.text = crate::domain::AgentText::default(),
        UpdateField::Set(text) => definition.text.clone_from(text),
    }
    match &overrides.service_tier {
        UpdateField::Keep => {}
        UpdateField::Clear => definition.service_tier = crate::domain::ServiceTier::Auto,
        UpdateField::Set(tier) => definition.service_tier = *tier,
    }
    match &overrides.multi_agent {
        UpdateField::Keep => {}
        UpdateField::Clear => definition.multi_agent = crate::domain::MultiAgent::disabled(),
        UpdateField::Set(multi_agent) => definition.multi_agent = multi_agent.normalized(),
    }
    match &overrides.compaction {
        UpdateField::Keep => {}
        UpdateField::Clear => definition.compaction = crate::domain::Compaction::default(),
        UpdateField::Set(compaction) => definition.compaction = *compaction,
    }
    if let Some(time_awareness) = overrides.experimental.time_awareness {
        definition.experimental.time_awareness = time_awareness;
    }
}

fn apply_attribute_overrides(
    attributes: &mut SessionAgentAttributes,
    overrides: &crate::domain::SessionAgentOverrides,
) {
    match &overrides.reasoning {
        UpdateField::Keep => {}
        UpdateField::Clear => attributes.reasoning = crate::domain::AgentReasoning::default(),
        UpdateField::Set(reasoning) => attributes.reasoning = *reasoning,
    }
    match &overrides.text {
        UpdateField::Keep => {}
        UpdateField::Clear => attributes.text = crate::domain::AgentText::default(),
        UpdateField::Set(text) => attributes.text.clone_from(text),
    }
    match &overrides.service_tier {
        UpdateField::Keep => {}
        UpdateField::Clear => attributes.service_tier = crate::domain::ServiceTier::Auto,
        UpdateField::Set(tier) => attributes.service_tier = *tier,
    }
    match &overrides.multi_agent {
        UpdateField::Keep => {}
        UpdateField::Clear => attributes.multi_agent = crate::domain::MultiAgent::disabled(),
        UpdateField::Set(multi_agent) => attributes.multi_agent = multi_agent.normalized(),
    }
    match &overrides.compaction {
        UpdateField::Keep => {}
        UpdateField::Clear => attributes.compaction = crate::domain::Compaction::default(),
        UpdateField::Set(compaction) => attributes.compaction = *compaction,
    }
    if let Some(time_awareness) = overrides.experimental.time_awareness {
        attributes.experimental.time_awareness = time_awareness;
    }
}

/// Convert one caller MCP declaration back into the persisted definition view
/// used by the applicability matrix. Headers and extensions are irrelevant to
/// the matrix; `allowed_tools` keeps only its official string-array form.
fn persisted_tool(spec: &McpToolSpec) -> PersistedAgentTool {
    let headers = spec
        .headers
        .iter()
        .map(|header| (header.name.clone(), header.value.clone()))
        .collect::<BTreeMap<_, _>>();
    let allowed_tools = spec.allowed_tools.as_ref().and_then(|value| {
        let items = value.as_array()?;
        items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
    });
    PersistedAgentTool::Mcp(McpAgentTool {
        allowed_tools,
        connection_origin: McpConnectionOrigin::Service,
        credential_id: None,
        request_metadata: BTreeMap::new(),
        required: false,
        server_label: spec.server_label.clone(),
        transport: McpTransport::Http {
            headers,
            server_url: spec.server_url.clone(),
        },
    })
}

fn as_definition(effective: &EffectiveSessionAgent) -> AgentDefinition {
    AgentDefinition {
        model: effective.model.clone().unwrap_or_default(),
        instructions: effective.instructions.clone(),
        name: effective.attributes.name.clone(),
        metadata: BTreeMap::new(),
        tools: effective.mcp_tools.iter().map(persisted_tool).collect(),
        multi_agent: effective.attributes.multi_agent,
        reasoning: effective.attributes.reasoning,
        service_tier: effective.attributes.service_tier,
        text: effective.attributes.text.clone(),
        compaction: effective.attributes.compaction,
        experimental: effective.attributes.experimental,
    }
}

/// Convert the validated saved definition into executable runtime fields.
///
/// The conversion uses the typed registry transport directly instead of
/// re-serializing the definition through the HTTP parser.
fn runtime_tools(definition: &AgentDefinition) -> Result<Vec<McpToolSpec>, SwarmError> {
    definition
        .tools
        .iter()
        .map(|tool| {
            let PersistedAgentTool::Mcp(mcp) = tool else {
                return Err(SwarmError::unsupported_tool(
                    tool.kind(),
                    "agent.tools[].type",
                ));
            };
            let McpTransport::Http {
                headers,
                server_url,
            } = &mcp.transport
            else {
                return Err(SwarmError::unsupported_mcp_transport(
                    "stdio",
                    "agent.tools[].transport.type",
                ));
            };
            let mut spec = McpToolSpec::new(mcp.server_label.clone(), server_url.clone());
            spec.headers = headers
                .iter()
                .map(|(name, value)| McpHeader {
                    name: name.clone(),
                    value: value.clone(),
                })
                .collect();
            spec.allowed_tools = mcp
                .allowed_tools
                .as_ref()
                .map(|tools| serde_json::json!(tools));
            Ok(spec)
        })
        .collect()
}

#[cfg(test)]
#[path = "session_agent_test.rs"]
mod tests;
