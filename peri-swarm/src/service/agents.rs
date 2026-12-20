//! Saved-agent registry operations (`/v1/agents`).
//!
//! The HTTP layer owns request parsing; this module owns identity, timestamps
//! and the official response projection. IDs and timestamps are minted here,
//! never by a store (`.peri/plans/swarm-agents-automations-templates.md` §2.4).
//!
//! [`ensure_agent_applicable`] is the separate runtime boundary: the CRUD
//! surface accepts every official field, while automation delivery rejects the
//! fields this deployment cannot honour (§1.6). Nothing is dropped here.

use crate::domain::official::unix_now;
use crate::domain::{
    issue_id, AgentDefinition, AgentDeleted, AgentPatch, AgentRow, AgentsPage, ErrorCode,
    ErrorKind, ItemOrder, McpTransport, PersistedAgentTool, ResourceWindow, ServiceTier,
    SwarmError, AGENT_ID_PREFIX,
};
use crate::store::{AgentStore, StoreError};

fn log_store_failure(operation: &'static str, error: &StoreError) {
    tracing::warn!(operation, error = %error, "agents registry operation failed");
}

fn unavailable(operation: &'static str, error: StoreError) -> SwarmError {
    log_store_failure(operation, &error);
    SwarmError::registry_unavailable(operation)
}

/// `POST /v1/agents`: mint identity, resolve defaults, persist, project.
pub async fn create_agent(
    store: &dyn AgentStore,
    definition: AgentDefinition,
) -> Result<crate::domain::OfficialAgent, SwarmError> {
    let now = unix_now();
    let row = AgentRow {
        id: issue_id(AGENT_ID_PREFIX),
        created_at: now,
        updated_at: now,
        definition: definition.normalized(),
    };
    store.create_agent(row.clone()).await.map_err(|error| {
        log_store_failure("create_agent", &error);
        match error {
            // Server-minted UUIDv7 ids do not collide in practice; a duplicate
            // still means two identities claim one id, so it is a conflict.
            StoreError::Conflict(_) => SwarmError::new(
                crate::domain::ErrorKind::Conflict,
                crate::domain::ErrorCode::IdentityConflict,
                "agent identity conflict",
            ),
            other => unavailable("create_agent", other),
        }
    })?;
    Ok(row.object())
}

/// `GET /v1/agents/{agent_id}`.
pub async fn get_agent(
    store: &dyn AgentStore,
    id: &str,
) -> Result<crate::domain::OfficialAgent, SwarmError> {
    match store.get_agent(id).await {
        Ok(Some(row)) => Ok(row.object()),
        Ok(None) => Err(SwarmError::unknown_saved_agent(id)),
        Err(error) => Err(unavailable("get_agent", error)),
    }
}

/// `GET /v1/agents`: one id-keyset page, newest first by default.
pub async fn list_agents(
    store: &dyn AgentStore,
    window: &ResourceWindow,
) -> Result<AgentsPage, SwarmError> {
    let rows = store
        .list_agents(window)
        .await
        .map_err(|error| unavailable("list_agents", error))?;
    let data = rows.into_iter().map(|row| row.object()).collect();
    let limit = usize::try_from(window.limit).unwrap_or(usize::MAX);
    Ok(AgentsPage::from_rows(data, limit, |agent| &agent.id))
}

/// `POST /v1/agents/{agent_id}`: apply the official null/merge semantics.
pub async fn update_agent(
    store: &dyn AgentStore,
    id: &str,
    mut patch: AgentPatch,
) -> Result<crate::domain::OfficialAgent, SwarmError> {
    patch.updated_at = unix_now();
    match store.update_agent(id, patch).await {
        Ok(row) => Ok(row.object()),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_saved_agent(id)),
        Err(error) => Err(unavailable("update_agent", error)),
    }
}

/// `DELETE /v1/agents/{agent_id}`.
///
/// An automation that still references the agent is a `409 agent_in_use`
/// (the state schema's `ON DELETE RESTRICT`); a missing row is `404`.
pub async fn delete_agent(store: &dyn AgentStore, id: &str) -> Result<AgentDeleted, SwarmError> {
    match store.delete_agent(id).await {
        Ok(()) => Ok(AgentDeleted::new(id)),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_saved_agent(id)),
        Err(StoreError::InUse {
            first_id, count, ..
        }) => Err(SwarmError::agent_in_use(id, first_id.as_deref(), count)),
        // Contract fallback for a store that reports the reference without
        // details (both bundled stores return `InUse`).
        Err(StoreError::Conflict(_)) => Err(SwarmError::agent_in_use(id, None, 0)),
        Err(error) => Err(unavailable("delete_agent", error)),
    }
}

/// The six resolved configuration capabilities checked at application time.
///
/// Both the registry (`AgentDefinition`) and the interactive session parser
/// build this view, so the rejection matrix has exactly one maintenance
/// location.
pub(crate) struct AgentCapabilities<'a> {
    pub multi_agent: &'a crate::domain::MultiAgent,
    pub reasoning: &'a crate::domain::AgentReasoning,
    pub service_tier: ServiceTier,
    pub text: &'a crate::domain::AgentText,
    pub compaction: &'a crate::domain::Compaction,
    pub experimental: &'a crate::domain::Experimental,
}

/// Reject a resolved configuration this deployment cannot apply.
pub(crate) fn ensure_agent_config_applicable(
    capabilities: AgentCapabilities<'_>,
    path: &str,
) -> Result<(), SwarmError> {
    if capabilities.multi_agent.enabled {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{path}.multi_agent.enabled"),
            "subagents_unavailable",
        ));
    }
    if capabilities.reasoning.effort.is_some() || capabilities.reasoning.summary.is_some() {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{path}.reasoning"),
            "reasoning_policy_unavailable",
        ));
    }
    if capabilities.service_tier != ServiceTier::Auto {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{path}.service_tier"),
            "service_tier_unavailable",
        ));
    }
    if capabilities.text != &crate::domain::AgentText::default() {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{path}.text"),
            "text_policy_unavailable",
        ));
    }
    if capabilities.compaction.asynchronous {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{path}.compaction.async"),
            "async_compaction_unavailable",
        ));
    }
    if capabilities.experimental.time_awareness {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{path}.experimental.time_awareness"),
            "time_awareness_unavailable",
        ));
    }
    Ok(())
}

/// Apply Peri's allowlist policy at admission, keeping the original
/// declaration for the actor, persisted snapshot and idempotent retries.
pub(crate) fn validate_allowed_tools(
    value: Option<&serde_json::Value>,
    field: &str,
) -> Result<Option<serde_json::Value>, SwarmError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    crate::mcp_policy::check(value, field)?;
    Ok(Some(value.clone()))
}

/// MCP server labels owned by the gateway, the ACP host, or the runtime.
///
/// Matched ASCII case-insensitively: ACP and the host resolve server names
/// case-insensitively for reserved-name checks, so a variant such as
/// `Workspace` would otherwise bypass this boundary and collide later.
pub(crate) const RESERVED_MCP_SERVER_LABELS: [&str; 3] = ["workspace", "peri", "swarm_artifacts"];

pub(crate) fn is_reserved_mcp_server_label(label: &str) -> bool {
    RESERVED_MCP_SERVER_LABELS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(label))
}

/// Reject a caller-declared server label reserved for an internal server.
///
/// The response is a typed `409 identity_conflict` without naming which
/// internal binding owns the label.
pub(crate) fn ensure_mcp_server_label_available(
    label: &str,
    field: &str,
) -> Result<(), SwarmError> {
    if !is_reserved_mcp_server_label(label) {
        return Ok(());
    }
    Err(SwarmError::new(
        ErrorKind::Conflict,
        ErrorCode::IdentityConflict,
        "server_label is reserved",
    )
    .with_details(serde_json::json!({
        "field": field,
        "serverLabel": label,
        "reason": "reserved_server_label",
    })))
}

/// Official MCP fields whose non-default values this deployment cannot execute.
pub(crate) struct McpApplicability<'a> {
    pub credential_id: Option<&'a str>,
    pub connection_origin: crate::domain::McpConnectionOrigin,
    pub request_metadata: &'a std::collections::BTreeMap<String, serde_json::Value>,
    pub required: bool,
}

/// Reject one MCP declaration whose official fields have no runtime here.
pub(crate) fn ensure_mcp_applicable(
    mcp: McpApplicability<'_>,
    base: &str,
) -> Result<(), SwarmError> {
    if mcp.credential_id.is_some() {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{base}.credential_id"),
            "credentials_unavailable",
        ));
    }
    if mcp.connection_origin == crate::domain::McpConnectionOrigin::Environment {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{base}.connection_origin"),
            "environment_credentials_unavailable",
        ));
    }
    if !mcp.request_metadata.is_empty() {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{base}.request_metadata"),
            "request_metadata_unavailable",
        ));
    }
    if mcp.required {
        return Err(SwarmError::unsupported_contract_field(
            &format!("{base}.required"),
            "required_tools_unavailable",
        ));
    }
    Ok(())
}

/// Reject a saved definition this deployment cannot apply to an automation
/// target (`plan §1.6`).
///
/// `path` is the fixed request path of the definition (`target.agent`, or
/// `target.agent` for an `agent_id` lookup) so the caller can drop exactly the
/// named field. An agent that passes here may still fail at delivery time if it
/// is updated later; that invocation fails with the same stable error code.
pub fn ensure_agent_applicable(definition: &AgentDefinition, path: &str) -> Result<(), SwarmError> {
    ensure_agent_config_applicable(
        AgentCapabilities {
            multi_agent: &definition.multi_agent,
            reasoning: &definition.reasoning,
            service_tier: definition.service_tier,
            text: &definition.text,
            compaction: &definition.compaction,
            experimental: &definition.experimental,
        },
        path,
    )?;
    for (index, tool) in definition.tools.iter().enumerate() {
        let base = format!("{path}.tools[{index}]");
        let PersistedAgentTool::Mcp(mcp) = tool else {
            return Err(SwarmError::unsupported_tool(
                tool.kind(),
                &format!("{base}.type"),
            ));
        };
        ensure_mcp_server_label_available(&mcp.server_label, &format!("{base}.server_label"))?;
        if let McpTransport::Stdio { .. } = mcp.transport {
            return Err(SwarmError::unsupported_mcp_transport(
                "stdio",
                &format!("{base}.transport.type"),
            ));
        }
        if let Some(names) = &mcp.allowed_tools {
            crate::mcp_policy::check(&serde_json::json!(names), &format!("{base}.allowed_tools"))?;
        }
        ensure_mcp_applicable(
            McpApplicability {
                credential_id: mcp.credential_id.as_deref(),
                connection_origin: mcp.connection_origin,
                request_metadata: &mcp.request_metadata,
                required: mcp.required,
            },
            &base,
        )?;
    }
    Ok(())
}

/// One list window for the Agents family: default 20, maximum 20.
///
/// Kept here so the callers (HTTP today, automation delivery later) share one
/// bound; `ItemOrder` stays the store-level ordering contract.
pub fn agent_window(order: ItemOrder, after: Option<String>, limit: Option<u32>) -> ResourceWindow {
    ResourceWindow {
        order,
        after,
        limit: limit.unwrap_or(crate::domain::MAX_AGENT_LIMIT),
    }
}

#[cfg(test)]
mod tests {
    use super::ensure_agent_applicable;
    use crate::domain::{
        AgentDefinition, ErrorCode, ErrorKind, McpAgentTool, McpConnectionOrigin, McpTransport,
        MultiAgent, PersistedAgentTool, ReasoningEffort, ServiceTier, TextFormat, TextVerbosity,
    };

    fn mcp() -> PersistedAgentTool {
        PersistedAgentTool::Mcp(McpAgentTool {
            allowed_tools: None,
            connection_origin: McpConnectionOrigin::Service,
            credential_id: None,
            request_metadata: Default::default(),
            required: false,
            server_label: "search".into(),
            transport: McpTransport::Http {
                headers: Default::default(),
                server_url: "https://mcp.example.test".into(),
            },
        })
    }

    #[test]
    fn the_documented_defaults_are_applicable() {
        ensure_agent_applicable(&AgentDefinition::new("gpt-5"), "target.agent")
            .expect("defaults are applicable");
        let mut definition = AgentDefinition::new("gpt-5");
        definition.tools.push(mcp());
        ensure_agent_applicable(&definition, "target.agent").expect("http mcp is applicable");
    }

    #[test]
    fn reserved_server_labels_are_rejected_case_insensitively() {
        for label in [
            "workspace",
            "Workspace",
            "WORKSPACE",
            "peri",
            "Peri",
            "PERI",
            "swarm_artifacts",
            "Swarm_Artifacts",
            "SWARM_ARTIFACTS",
        ] {
            let mut definition = AgentDefinition::new("gpt-5");
            let PersistedAgentTool::Mcp(mut tool) = mcp() else {
                unreachable!()
            };
            tool.server_label = label.to_owned();
            definition.tools.push(PersistedAgentTool::Mcp(tool));
            let error = ensure_agent_applicable(&definition, "target.agent")
                .expect_err("reserved server label");
            assert_eq!(error.kind(), ErrorKind::Conflict, "{label}");
            assert_eq!(error.code(), ErrorCode::IdentityConflict, "{label}");
            assert_eq!(
                error.details()["field"],
                "target.agent.tools[0].server_label",
                "{label}"
            );
            assert_eq!(error.details()["serverLabel"], label, "{label}");
            assert_eq!(
                error.details()["reason"],
                "reserved_server_label",
                "{label}"
            );
            assert!(
                !error.message().contains("workspace"),
                "error message must not leak internal binding details: {label}"
            );
        }
    }

    #[test]
    fn labels_that_only_resemble_reserved_names_remain_applicable() {
        for label in [
            "workspace-companion",
            "peri-tools",
            "swarm_artifacts_backup",
        ] {
            let mut definition = AgentDefinition::new("gpt-5");
            let PersistedAgentTool::Mcp(mut tool) = mcp() else {
                unreachable!()
            };
            tool.server_label = label.to_owned();
            definition.tools.push(PersistedAgentTool::Mcp(tool));
            ensure_agent_applicable(&definition, "target.agent")
                .unwrap_or_else(|error| panic!("{label} must remain applicable: {error:?}"));
        }
    }

    #[test]
    fn saved_tools_obey_the_same_admission_policy_as_inline_tools() {
        let mut definition = AgentDefinition::new("gpt-5");
        let PersistedAgentTool::Mcp(mut tool) = mcp() else {
            unreachable!()
        };
        tool.allowed_tools = Some(vec!["".into()]);
        definition.tools.push(PersistedAgentTool::Mcp(tool));
        let error = ensure_agent_applicable(&definition, "agent").unwrap_err();
        assert_eq!(error.details()["field"], "agent.tools[0].allowed_tools[0]");
    }

    #[test]
    fn each_unsupported_field_names_its_path() {
        let mut definition = AgentDefinition::new("gpt-5");
        definition.multi_agent = MultiAgent {
            enabled: true,
            max_concurrent_subagents: Some(2),
        };
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("subagents");
        assert_eq!(error.details()["param"], "target.agent.multi_agent.enabled");

        let mut definition = AgentDefinition::new("gpt-5");
        definition.reasoning.effort = Some(ReasoningEffort::High);
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("reasoning");
        assert_eq!(error.details()["param"], "target.agent.reasoning");

        let mut definition = AgentDefinition::new("gpt-5");
        definition.service_tier = ServiceTier::Priority;
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("tier");
        assert_eq!(error.details()["param"], "target.agent.service_tier");

        let mut definition = AgentDefinition::new("gpt-5");
        definition.text.format = TextFormat::JsonSchema {
            schema: serde_json::json!({"type": "object"}),
        };
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("text");
        assert_eq!(error.details()["param"], "target.agent.text");

        let mut definition = AgentDefinition::new("gpt-5");
        definition.text.verbosity = TextVerbosity::High;
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("verbosity");
        assert_eq!(error.details()["param"], "target.agent.text");

        let mut definition = AgentDefinition::new("gpt-5");
        definition.compaction.asynchronous = true;
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("compaction");
        assert_eq!(error.details()["param"], "target.agent.compaction.async");

        let mut definition = AgentDefinition::new("gpt-5");
        definition.experimental.time_awareness = true;
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("experimental");
        assert_eq!(
            error.details()["param"],
            "target.agent.experimental.time_awareness"
        );
    }

    #[test]
    fn unsupported_tools_and_mcp_fields_are_rejected() {
        let mut definition = AgentDefinition::new("gpt-5");
        definition.tools.push(PersistedAgentTool::WebSearch(
            crate::domain::WebSearchAgentTool {
                allowed_domains: None,
                context_size: Default::default(),
                location: None,
                mode: Default::default(),
            },
        ));
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("web search");
        assert_eq!(error.details()["field"], "target.agent.tools[0].type");

        let mut stdio = mcp();
        if let PersistedAgentTool::Mcp(mcp) = &mut stdio {
            mcp.transport = McpTransport::Stdio {
                args: Vec::new(),
                command: "server".into(),
                cwd: "/workspace".into(),
                env_vars: Vec::new(),
            };
        }
        let mut definition = AgentDefinition::new("gpt-5");
        definition.tools.push(stdio);
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("stdio");
        assert_eq!(
            error.details()["field"],
            "target.agent.tools[0].transport.type"
        );

        let mut required = mcp();
        if let PersistedAgentTool::Mcp(mcp) = &mut required {
            mcp.required = true;
        }
        let mut definition = AgentDefinition::new("gpt-5");
        definition.tools.push(required);
        let error = ensure_agent_applicable(&definition, "target.agent").expect_err("required");
        assert_eq!(error.details()["param"], "target.agent.tools[0].required");
    }
}
