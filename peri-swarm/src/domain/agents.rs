//! Official reusable Agents (`openai@7.60.0` `Agent`).
//!
//! A saved agent is a credential-free definition scoped to the project. The
//! gateway stores every official field and always projects the **resolved**
//! shape: unknown-model defaults are `null` (reasoning), objects are always
//! present (text, compaction, experimental), and `multi_agent` resolves to
//! `{enabled, max_concurrent_subagents}`.
//!
//! Runtime applicability is a separate concern: the CRUD surface accepts every
//! official field, while automation delivery rejects the fields this deployment
//! cannot honour (`.peri/plans/swarm-agents-automations-templates.md` §1.6).
//! Nothing is dropped at the registry boundary.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::patch::{null_default, UpdateField};
use super::ResourcePage;

/// Official `Agent.object`.
pub const AGENT_OBJECT: &str = "agent";
/// Official `AgentDeleted.object`.
pub const AGENT_DELETED_OBJECT: &str = "agent.deleted";
/// Official compact-JSON bound of one agent's tool list.
pub const MAX_AGENT_TOOLS_JSON_BYTES: usize = 3_145_728;
/// `multi_agent.max_concurrent_subagents` when enabled and omitted.
pub const DEFAULT_MAX_CONCURRENT_SUBAGENTS: u32 = 6;

/// Official `AgentReasoning.effort`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

/// Official `AgentReasoning.summary`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum ReasoningSummary {
    Concise,
    Detailed,
    Auto,
}

/// Resolved reasoning configuration; both sub-fields are `null` when the model
/// selects its own default and summaries are disabled.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentReasoning {
    #[serde(default, deserialize_with = "null_default")]
    #[schema(required = true)]
    pub effort: Option<ReasoningEffort>,
    #[serde(default, deserialize_with = "null_default")]
    #[schema(required = true)]
    pub summary: Option<ReasoningSummary>,
}

/// Official `Agent.service_tier`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum ServiceTier {
    #[default]
    Auto,
    Default,
    Flex,
    Priority,
    Fast,
    Ultrafast,
}

impl ServiceTier {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Default => "default",
            Self::Flex => "flex",
            Self::Priority => "priority",
            Self::Fast => "fast",
            Self::Ultrafast => "ultrafast",
        }
    }
}

/// Official `TextFormat`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum TextFormat {
    #[default]
    Text,
    JsonSchema {
        schema: Value,
    },
}

/// Official `AgentText.verbosity`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum TextVerbosity {
    Low,
    #[default]
    Medium,
    High,
}

/// Resolved text configuration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentText {
    #[serde(default, deserialize_with = "null_default")]
    pub format: TextFormat,
    #[serde(default, deserialize_with = "null_default")]
    pub verbosity: TextVerbosity,
}

/// Resolved `multi_agent` configuration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct MultiAgent {
    #[serde(default)]
    pub enabled: bool,
    /// `null` when disabled; an integer (default 6) when enabled.
    #[serde(default)]
    pub max_concurrent_subagents: Option<u32>,
}

impl MultiAgent {
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            max_concurrent_subagents: None,
        }
    }

    /// Apply the official resolution: a disabled policy always has a `null`
    /// maximum, and an enabled policy defaults to six concurrent subagents.
    #[must_use]
    pub fn normalized(self) -> Self {
        if !self.enabled {
            return Self::disabled();
        }
        Self {
            enabled: true,
            max_concurrent_subagents: Some(
                self.max_concurrent_subagents
                    .unwrap_or(DEFAULT_MAX_CONCURRENT_SUBAGENTS),
            ),
        }
    }
}

/// Official `Agent.compaction`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Compaction {
    #[serde(rename = "async", default)]
    pub asynchronous: bool,
}

/// Official `Agent.experimental`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Experimental {
    #[serde(default)]
    pub time_awareness: bool,
}

/// `experimental` update patch: keys merge, omitted keys keep their value.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct ExperimentalPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_awareness: Option<bool>,
}

/// `PersistedMcpTransport` connection origin.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum McpConnectionOrigin {
    #[default]
    Service,
    Environment,
}

/// Credential-free MCP transport.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum McpTransport {
    Http {
        #[serde(default, deserialize_with = "null_default")]
        headers: BTreeMap<String, String>,
        server_url: String,
    },
    Stdio {
        #[serde(default, deserialize_with = "null_default")]
        args: Vec<String>,
        command: String,
        cwd: String,
        #[serde(default, deserialize_with = "null_default")]
        env_vars: Vec<String>,
    },
}

/// Official `PersistedAgentToolResourceMcp`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct McpAgentTool {
    #[serde(default)]
    #[schema(required = true)]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "null_default")]
    pub connection_origin: McpConnectionOrigin,
    #[serde(default)]
    #[schema(required = true)]
    pub credential_id: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub request_metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub required: bool,
    pub server_label: String,
    pub transport: McpTransport,
}

/// Official `PersistedAgentToolResourceWebSearch.Location`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WebSearchLocation {
    #[serde(default)]
    pub city: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
}

/// Official web-search context size.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum WebSearchContextSize {
    Low,
    #[default]
    Medium,
    High,
}

/// Official web-search source mode.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum WebSearchMode {
    Disabled,
    Cached,
    #[default]
    Live,
}

/// Official `PersistedAgentToolResourceWebSearch`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct WebSearchAgentTool {
    #[serde(default)]
    pub allowed_domains: Option<Vec<String>>,
    #[serde(default, deserialize_with = "null_default")]
    pub context_size: WebSearchContextSize,
    #[serde(default)]
    pub location: Option<WebSearchLocation>,
    #[serde(default, deserialize_with = "null_default")]
    pub mode: WebSearchMode,
}

/// Official `PersistedAgentToolResourceFunction`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct FunctionAgentTool {
    #[serde(default)]
    pub defer_loading: bool,
    pub description: String,
    pub name: String,
    pub parameters: Value,
    #[serde(rename = "async", default, skip_serializing_if = "Option::is_none")]
    pub asynchronous: Option<bool>,
}

/// A credential-free tool available to a reusable agent.
///
/// Deserialization accepts the official **params** shape: omitted optional
/// fields resolve to the documented defaults (`defer_loading=false`,
/// `programmatic_tool_calling.enabled=true`, web-search `mode=live`,
/// `context_size=medium`, `computer_use.include_screenshots=false`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum PersistedAgentTool {
    Function(FunctionAgentTool),
    ToolSearch,
    ProgrammaticToolCalling {
        #[serde(default = "enabled_by_default")]
        enabled: bool,
    },
    Mcp(McpAgentTool),
    WebSearch(WebSearchAgentTool),
    ComputerUse {
        #[serde(default)]
        include_screenshots: bool,
    },
    Automations,
}

fn enabled_by_default() -> bool {
    true
}

impl PersistedAgentTool {
    /// Official tool kind name (`type` on the wire).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Function(_) => "function",
            Self::ToolSearch => "tool_search",
            Self::ProgrammaticToolCalling { .. } => "programmatic_tool_calling",
            Self::Mcp(_) => "mcp",
            Self::WebSearch(_) => "web_search",
            Self::ComputerUse { .. } => "computer_use",
            Self::Automations => "automations",
        }
    }
}

/// Resolved definition of one reusable agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentDefinition {
    pub model: String,
    #[serde(default)]
    #[schema(required = true)]
    pub instructions: Option<String>,
    #[serde(default)]
    #[schema(required = true)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, deserialize_with = "null_default")]
    pub tools: Vec<PersistedAgentTool>,
    #[serde(default, deserialize_with = "null_default")]
    pub multi_agent: MultiAgent,
    #[serde(default, deserialize_with = "null_default")]
    pub reasoning: AgentReasoning,
    #[serde(default, deserialize_with = "null_default")]
    pub service_tier: ServiceTier,
    #[serde(default, deserialize_with = "null_default")]
    pub text: AgentText,
    #[serde(default, deserialize_with = "null_default")]
    pub compaction: Compaction,
    #[serde(default)]
    pub experimental: Experimental,
}

impl AgentDefinition {
    /// A definition with every official default and no custom fields.
    #[must_use]
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            instructions: None,
            name: None,
            metadata: BTreeMap::new(),
            tools: Vec::new(),
            multi_agent: MultiAgent::disabled(),
            reasoning: AgentReasoning::default(),
            service_tier: ServiceTier::Auto,
            text: AgentText::default(),
            compaction: Compaction::default(),
            experimental: Experimental::default(),
        }
    }

    /// Apply the create-time resolution (only `multi_agent` has one).
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.multi_agent = self.multi_agent.normalized();
        self
    }
}

/// One `agents.update` write (`POST /v1/agents/{id}`).
///
/// `Keep` keeps the stored value, `Clear` is the official `null` spelling and
/// `Set` replaces it. `experimental` merges by key; every other object
/// replaces the whole field.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentPatch {
    pub model: Option<String>,
    pub instructions: UpdateField<String>,
    pub name: UpdateField<String>,
    pub metadata: UpdateField<BTreeMap<String, String>>,
    pub tools: UpdateField<Vec<PersistedAgentTool>>,
    pub multi_agent: UpdateField<MultiAgent>,
    pub reasoning: UpdateField<AgentReasoning>,
    pub service_tier: UpdateField<ServiceTier>,
    pub text: UpdateField<AgentText>,
    pub compaction: UpdateField<Compaction>,
    pub experimental: ExperimentalPatch,
    /// New `updated_at` (Unix seconds), stamped by the service.
    pub updated_at: i64,
}

impl AgentPatch {
    /// Apply the patch to a stored definition. Shared by both store
    /// implementations so their update semantics cannot drift.
    pub fn apply_to(&self, definition: &mut AgentDefinition) {
        if let Some(model) = &self.model {
            definition.model.clone_from(model);
        }
        match &self.instructions {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.instructions = None,
            UpdateField::Set(value) => definition.instructions = Some(value.clone()),
        }
        match &self.name {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.name = None,
            UpdateField::Set(value) => definition.name = Some(value.clone()),
        }
        match &self.metadata {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.metadata = BTreeMap::new(),
            UpdateField::Set(value) => definition.metadata.clone_from(value),
        }
        match &self.tools {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.tools = Vec::new(),
            UpdateField::Set(value) => definition.tools.clone_from(value),
        }
        match &self.multi_agent {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.multi_agent = MultiAgent::disabled(),
            UpdateField::Set(value) => definition.multi_agent = value.normalized(),
        }
        match &self.reasoning {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.reasoning = AgentReasoning::default(),
            UpdateField::Set(value) => definition.reasoning = *value,
        }
        match &self.service_tier {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.service_tier = ServiceTier::Auto,
            UpdateField::Set(value) => definition.service_tier = *value,
        }
        match &self.text {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.text = AgentText::default(),
            UpdateField::Set(value) => definition.text.clone_from(value),
        }
        match &self.compaction {
            UpdateField::Keep => {}
            UpdateField::Clear => definition.compaction = Compaction::default(),
            UpdateField::Set(value) => definition.compaction = *value,
        }
        if let Some(time_awareness) = self.experimental.time_awareness {
            definition.experimental.time_awareness = time_awareness;
        }
    }
}

/// One persisted agent row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentRow {
    pub id: String,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds; never earlier than `created_at`.
    pub updated_at: i64,
    pub definition: AgentDefinition,
}

impl AgentRow {
    #[must_use]
    pub fn object(&self) -> OfficialAgent {
        OfficialAgent {
            id: self.id.clone(),
            object: AGENT_OBJECT.to_owned(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            definition: self.definition.clone(),
        }
    }
}

/// Official `Agent`: identity and timestamps plus the resolved definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OfficialAgent {
    pub id: String,
    pub object: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(flatten)]
    pub definition: AgentDefinition,
}

/// Official `AgentDeleted`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AgentDeleted {
    pub id: String,
    pub deleted: bool,
    pub object: String,
}

impl AgentDeleted {
    #[must_use]
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            deleted: true,
            object: AGENT_DELETED_OBJECT.to_owned(),
        }
    }
}

/// One `CursorPage<Agent>`.
pub type AgentsPage = ResourcePage<OfficialAgent>;

#[cfg(test)]
#[path = "agents_test.rs"]
mod tests;
