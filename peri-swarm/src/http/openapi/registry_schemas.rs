//! OpenAPI request and page schemas for the saved-Agent registry surfaces.
//!
//! These types describe the accepted JSON bodies and the hand-serialized
//! [`crate::domain::ResourcePage`] pages; they are documentation-only and do
//! not participate in request parsing or response serialization.

use std::collections::BTreeMap;

use serde_json::Value;
use utoipa::ToSchema;

use crate::domain::{
    AgentReasoning, AutomationInputMessage, Compaction, Experimental, NetworkAccess, OfficialAgent,
    OfficialAutomation, OfficialAutomationInvocation, OfficialEnvironmentTemplate,
    PersistedAgentTool, ServiceTier, TemplateDesktop, TemplateSkill, TextFormat, TextVerbosity,
};

/// `multi_agent` object accepted by Agent create/update and inline automation
/// targets. `enabled` is required on the wire; `max_concurrent_subagents` must
/// be a positive integer when present (`null` is rejected).
#[derive(ToSchema)]
pub struct AgentMultiAgentInput {
    pub enabled: bool,
    /// Positive `u32`; when enabled and omitted the server resolves `6`.
    #[schema(required = false)]
    pub max_concurrent_subagents: u32,
}

/// `text` object accepted by Agent create/update and inline automation targets.
#[derive(ToSchema)]
pub struct AgentTextInput {
    /// `{"type":"text"}` or `{"type":"json_schema","schema":{...}}`; `null`
    /// resolves to `{"type":"text"}`.
    pub format: Option<TextFormat>,
    /// `low`, `medium`, or `high`; `null` resolves to `medium`.
    pub verbosity: Option<TextVerbosity>,
}

/// `compaction` object accepted by Agent create/update. Omitted or `null`
/// `async` resolves to `false`.
#[derive(ToSchema)]
pub struct CompactionInput {
    #[serde(rename = "async")]
    pub asynchronous: Option<bool>,
}

/// `POST /v1/agents` body. Unknown top-level keys are rejected with `400
/// unknown_field`; the body is required and must be a JSON object.
#[derive(ToSchema)]
pub struct AgentCreateRequest {
    /// Required; 1..=256 UTF-8 bytes. `null` is rejected.
    pub model: String,
    /// Optional nullable string up to 64 KiB (`null` stores `null`).
    pub instructions: Option<String>,
    /// Optional nullable string; when a string, 1..=256 UTF-8 bytes.
    pub name: Option<String>,
    /// Optional nullable string map (`null` resolves to `{}`); at most 16
    /// pairs, keys 1..=64 chars, values up to 512 chars, no NUL.
    pub metadata: Option<BTreeMap<String, String>>,
    /// Optional nullable tool list (`null` resolves to `[]`); compact JSON
    /// must fit within 3 MiB.
    pub tools: Option<Vec<PersistedAgentTool>>,
    /// Optional nullable object (`null` resolves to disabled).
    pub multi_agent: Option<AgentMultiAgentInput>,
    /// Optional nullable object (`null` resolves to the default: both fields
    /// `null`).
    pub reasoning: Option<AgentReasoning>,
    /// Optional nullable service tier (`null` resolves to `auto`).
    pub service_tier: Option<ServiceTier>,
    /// Optional nullable object (`null` resolves to the default text policy).
    pub text: Option<AgentTextInput>,
    /// Optional nullable object (`null` resolves to `{"async":false}`).
    pub compaction: Option<CompactionInput>,
    /// Optional object; `null` is rejected. Only `time_awareness` is accepted.
    #[schema(required = false)]
    pub experimental: Experimental,
}

/// `POST /v1/agents/{agent_id}` body. Empty body is a no-op; omitted fields
/// keep their stored value, `null` clears/resets the field, and a value
/// replaces it. Unknown top-level keys are rejected.
#[derive(ToSchema)]
pub struct AgentUpdateRequest {
    /// Omitted keeps the stored model; `null` is rejected; string 1..=256
    /// UTF-8 bytes.
    #[schema(required = false)]
    pub model: String,
    /// Omitted keeps; `null` clears; string up to 64 KiB.
    pub instructions: Option<String>,
    /// Omitted keeps; `null` clears; string 1..=256 UTF-8 bytes.
    pub name: Option<String>,
    /// Omitted keeps; `null` clears to `{}`; object replaces with the same
    /// metadata constraints as create.
    pub metadata: Option<BTreeMap<String, String>>,
    /// Omitted keeps; `null` clears to `[]`; array replaces (same decoding and
    /// 3 MiB bound as create).
    pub tools: Option<Vec<PersistedAgentTool>>,
    /// Omitted keeps; `null` resets to disabled; object is normalized on write.
    pub multi_agent: Option<AgentMultiAgentInput>,
    /// Omitted keeps; `null` resets to the default reasoning object.
    pub reasoning: Option<AgentReasoning>,
    /// Omitted keeps; `null` resets to `auto`.
    pub service_tier: Option<ServiceTier>,
    /// Omitted keeps; `null` resets to the default text policy.
    pub text: Option<AgentTextInput>,
    /// Omitted keeps; `null` or `{}` clears to `{"async":false}`.
    pub compaction: Option<CompactionInput>,
    /// Omitted keeps; `null` is rejected; object keys merge into the stored
    /// `experimental` object (omitted inner keys keep their stored value).
    #[schema(required = false)]
    pub experimental: Experimental,
}

/// Network policy accepted by template create/update.
#[derive(ToSchema)]
pub struct TemplateNetworkRequest {
    /// Required: `enabled`, `disabled`, or `restricted`.
    pub access: NetworkAccess,
    /// Optional nullable string array (`null` or omitted resolves to `[]`).
    pub allowed_domains: Option<Vec<String>>,
    /// Optional nullable string array (`null` or omitted resolves to `[]`).
    /// Non-empty values require `access=restricted`, cannot be combined with
    /// `allowed_domains`, and must not contain `*`.
    pub blocked_domains: Option<Vec<String>>,
}

/// Package lists accepted by template create/update.
#[derive(ToSchema)]
pub struct TemplatePackagesRequest {
    /// Optional nullable list; at most 64 strings of at most 512 bytes.
    pub npm: Option<Vec<String>>,
    /// Optional nullable list; at most 64 strings of at most 512 bytes.
    pub python: Option<Vec<String>>,
    /// Optional nullable list; at most 64 strings of at most 512 bytes.
    pub system: Option<Vec<String>>,
}

/// `POST /v1/agents/environments/templates` body. The body may be empty or
/// omitted (all defaults). Unknown top-level keys are rejected.
#[derive(ToSchema)]
pub struct TemplateCreateRequest {
    /// Optional nullable name; when a string, 1..=256 UTF-8 bytes.
    pub name: Option<String>,
    /// Optional nullable list (`null` resolves to `[]`); at most 32 non-empty
    /// strings of at most 4096 bytes without NUL.
    pub capability_directories: Option<Vec<String>>,
    /// Optional nullable `{"enabled": bool}` object.
    pub desktop: Option<TemplateDesktop>,
    /// Optional nullable object (`null` resets to the default policy).
    pub network: Option<TemplateNetworkRequest>,
    /// Optional nullable object (`null` resets to empty lists).
    pub packages: Option<TemplatePackagesRequest>,
    /// Optional nullable skill list (`null` resolves to `[]`). Only
    /// `{"type":"skill_reference", ...}` is accepted; `inline` returns `422
    /// unsupported_contract`.
    pub skills: Option<Vec<TemplateSkill>>,
    /// Must be `null` or empty (`{}`/`[]`); any non-empty value returns `422
    /// unsupported_contract` with reason `environment_values_unavailable`.
    pub env: Option<Value>,
    /// Must be `null` or empty (`{}`/`[]`); any non-empty value returns `422
    /// unsupported_contract` with reason `setup_commands_unavailable`.
    pub setup_commands: Option<Value>,
    /// Must be `null` or empty (`{}`/`[]`); any non-empty value returns `422
    /// unsupported_contract` with reason `files_unavailable`.
    pub files: Option<Value>,
    /// Must be `null` or empty (`{}`/`[]`); any non-empty value returns `422
    /// unsupported_contract` with reason `plugins_unavailable`.
    pub plugins: Option<Value>,
}

/// `POST /v1/agents/environments/templates/{environment_template_id}` body.
/// Empty body is a no-op; omitted fields keep their stored value and `null`
/// clears/resets the field. Unknown top-level keys are rejected.
#[derive(ToSchema)]
pub struct TemplateUpdateRequest {
    /// Omitted keeps; `null` clears; string 1..=256 UTF-8 bytes.
    pub name: Option<String>,
    /// Omitted keeps; `null` clears to `[]`; same bounds as create.
    pub capability_directories: Option<Vec<String>>,
    /// Omitted keeps; `null` disables desktop; object is `{"enabled": bool}`.
    pub desktop: Option<TemplateDesktop>,
    /// Omitted keeps; `null` resets to the default network policy.
    pub network: Option<TemplateNetworkRequest>,
    /// Omitted keeps; `null` resets to empty package lists.
    pub packages: Option<TemplatePackagesRequest>,
    /// Omitted keeps; `null` clears to `[]`; only `skill_reference` entries.
    pub skills: Option<Vec<TemplateSkill>>,
    /// Must be `null` or empty (`{}`/`[]`); any non-empty value returns `422
    /// unsupported_contract` with reason `environment_values_unavailable`.
    pub env: Option<Value>,
    /// Must be `null` or empty (`{}`/`[]`); any non-empty value returns `422
    /// unsupported_contract` with reason `setup_commands_unavailable`.
    pub setup_commands: Option<Value>,
    /// Must be `null` or empty (`{}`/`[]`); any non-empty value returns `422
    /// unsupported_contract` with reason `files_unavailable`.
    pub files: Option<Value>,
    /// Must be `null` or empty (`{}`/`[]`); any non-empty value returns `422
    /// unsupported_contract` with reason `plugins_unavailable`.
    pub plugins: Option<Value>,
}

/// Inline agent configuration of an automation `new_session` target. Unknown
/// keys are rejected; `name`/`metadata` are not accepted here.
#[derive(ToSchema)]
pub struct AutomationAgentConfigRequest {
    /// Required; 1..=256 UTF-8 bytes.
    pub model: String,
    /// Optional nullable string up to 64 KiB.
    pub instructions: Option<String>,
    /// Optional nullable tool list (`null` resolves to `[]`; 3 MiB bound).
    pub tools: Option<Vec<PersistedAgentTool>>,
    /// Optional nullable object (`null` resolves to disabled).
    pub multi_agent: Option<AgentMultiAgentInput>,
    /// Optional nullable object (`null` resolves to the default reasoning).
    pub reasoning: Option<AgentReasoning>,
    /// Optional nullable service tier (`null` resolves to `auto`).
    pub service_tier: Option<ServiceTier>,
    /// Optional nullable object (`null` resolves to the default text policy).
    pub text: Option<AgentTextInput>,
    /// Optional nullable object; only `async` is accepted (inline targets
    /// reject an explicit `null` value).
    pub compaction: Option<Compaction>,
    /// Optional nullable object; only `time_awareness` is accepted.
    pub experimental: Option<Experimental>,
}

/// Environment selection of an automation `new_session` target. Other keys
/// with non-null values return `422 unsupported_environment_field`; explicit
/// `null` values are accepted.
#[derive(ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AutomationEnvironmentRequest {
    /// `{"type":"none"}`; no non-null extra keys are accepted.
    None,
    /// `{"type":"openai_hosted","environment_id": string|null}`.
    #[serde(rename = "openai_hosted")]
    OpenAiHosted {
        /// Optional nullable hosted environment id; when present, 1..=256
        /// UTF-8 bytes.
        environment_id: Option<String>,
    },
}

/// Target of an automation create/update request.
#[allow(clippy::large_enum_variant)]
#[derive(ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AutomationTargetRequest {
    /// Start a new session. Exactly one of `agent` or `agent_id` is required;
    /// providing both or neither returns `400 invalid_input` on
    /// `target.agent`.
    NewSession {
        /// Inline agent configuration; exactly one of `agent` or `agent_id`.
        agent: Option<AutomationAgentConfigRequest>,
        /// Saved agent id (1..=128 UTF-8 bytes); exactly one of `agent` or
        /// `agent_id`.
        agent_id: Option<String>,
        environment: AutomationEnvironmentRequest,
        /// Non-empty input message list. Only `user` + `input_text` content
        /// is accepted (`422 unsupported_contract` otherwise); total text
        /// must fit within 1 MiB.
        #[schema(min_items = 1)]
        input: Vec<AutomationInputMessage>,
        /// Optional nullable metadata map (`null` resolves to `{}`).
        metadata: Option<BTreeMap<String, String>>,
        /// Optional nullable list of `vault_<uuidv7>` ids (`null` resolves to
        /// `[]`); unique, at most 16, requires an `openai_hosted` environment.
        vault_ids: Option<Vec<String>>,
    },
    /// Deliver into an existing session.
    ExistingSession {
        /// Required; 1..=1 MiB.
        instructions: String,
        /// Required logical session id (1..=128 bytes, `[A-Za-z0-9_-]`).
        session_id: String,
    },
}

/// `POST /v1/agents/automations` body. The `type` tag selects `periodic` or
/// `once`; unknown top-level and branch-incompatible keys are rejected.
#[derive(ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AutomationCreateRequest {
    /// Periodic schedule using a strict five-field cron expression and an
    /// IANA time zone.
    Periodic {
        /// Required; 1..=256 UTF-8 bytes.
        name: String,
        /// Optional nullable metadata map (`null` resolves to `{}`).
        metadata: Option<BTreeMap<String, String>>,
        target: AutomationTargetRequest,
        /// Required; 1..=256 UTF-8 bytes. Must be a valid, reachable
        /// five-field cron expression.
        expression: String,
        /// Required; 1..=64 UTF-8 bytes; must be an IANA time zone name.
        timezone: String,
    },
    /// One-time schedule at a Unix timestamp.
    Once {
        /// Required; 1..=256 UTF-8 bytes.
        name: String,
        /// Optional nullable metadata map (`null` resolves to `{}`).
        metadata: Option<BTreeMap<String, String>>,
        target: AutomationTargetRequest,
        /// Required Unix seconds; must not be in the past.
        run_at: i64,
    },
}

/// `POST /v1/agents/automations/{automation_id}` body. Empty body is a
/// no-op; omitted keys keep their stored value and `null` clears metadata.
/// `type` is not an allowed update key (`400 unknown_field`).
#[derive(ToSchema)]
pub struct AutomationUpdateRequest {
    /// Omitted keeps; `null` is rejected; string 1..=256 UTF-8 bytes.
    #[schema(required = false)]
    pub name: String,
    /// Omitted keeps; `null` clears to `{}`; object replaces (metadata
    /// constraints apply).
    pub metadata: Option<BTreeMap<String, String>>,
    /// Omitted keeps; `null` is rejected; full target validation applies and
    /// the target type cannot change.
    #[schema(required = false)]
    pub target: AutomationTargetRequest,
    /// Omitted keeps; `null` is rejected; only valid for periodic automations
    /// (on a once automation returns `400 invalid_input`).
    #[schema(required = false)]
    pub expression: String,
    /// Omitted keeps; `null` is rejected; only valid for periodic automations.
    #[schema(required = false)]
    pub timezone: String,
    /// Omitted keeps; `null` is rejected; only valid for once automations
    /// (on a periodic automation returns `400 invalid_input`) and must not be
    /// in the past.
    #[schema(required = false)]
    pub run_at: i64,
}

/// Keyset page of saved Agents.
#[derive(ToSchema)]
pub struct AgentPage {
    /// Always `list`.
    pub object: String,
    pub data: Vec<OfficialAgent>,
    pub has_more: bool,
    /// camelCase alias of `has_more` carrying the same value.
    #[serde(rename = "hasMore")]
    pub has_more_camel: bool,
    /// Id of the last row in page order; `null` on an empty page.
    #[serde(rename = "nextCursor")]
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// Keyset page of environment templates.
#[derive(ToSchema)]
pub struct TemplatePage {
    /// Always `list`.
    pub object: String,
    pub data: Vec<OfficialEnvironmentTemplate>,
    pub has_more: bool,
    /// camelCase alias of `has_more` carrying the same value.
    #[serde(rename = "hasMore")]
    pub has_more_camel: bool,
    /// Id of the last row in page order; `null` on an empty page.
    #[serde(rename = "nextCursor")]
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// Keyset page of automations.
#[derive(ToSchema)]
pub struct AutomationPage {
    /// Always `list`.
    pub object: String,
    pub data: Vec<OfficialAutomation>,
    pub has_more: bool,
    /// camelCase alias of `has_more` carrying the same value.
    #[serde(rename = "hasMore")]
    pub has_more_camel: bool,
    /// Id of the last row in page order; `null` on an empty page.
    #[serde(rename = "nextCursor")]
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// Keyset page of automation invocation records.
#[derive(ToSchema)]
pub struct InvocationPage {
    /// Always `list`.
    pub object: String,
    pub data: Vec<OfficialAutomationInvocation>,
    pub has_more: bool,
    /// camelCase alias of `has_more` carrying the same value.
    #[serde(rename = "hasMore")]
    pub has_more_camel: bool,
    /// Id of the last row in page order; `null` on an empty page.
    #[serde(rename = "nextCursor")]
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}
