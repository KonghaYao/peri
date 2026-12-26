//! Request parsing for the official Agents API surface.
//!
//! The file is split by responsibility so each module stays inside the
//! per-file size limit (STD-SIZE-001):
//!
//! - [`mcp`]: caller-declared MCP tools and their normalization;
//! - [`events`]: `POST /events` and the official event envelope;
//! - [`environments`]: environments, files and workspace paths;
//! - [`pages`]: list windows and cursors;
//! - [`metadata`]: metadata and prompt-cache options;
//! - this module: session create/update bodies and their resolvers.
//!
//! Everything a sibling module needs is re-exported here, so call sites keep
//! using `http::request::...`.

use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{MAX_INSTRUCTIONS_BYTES, MAX_MODEL_BYTES, MAX_TEXT_BYTES};
use crate::domain::{
    ErrorCode, ErrorKind, LogicalId, McpToolSpec, SavedAgentSelection, SessionAgentOverrides,
    SwarmError, UpdateField,
};
use crate::service::SessionUpdateCommand;

#[cfg(test)]
use crate::domain::{EnvironmentFilesWindow, MetricsWindow};

mod environments;
mod events;
mod mcp;
mod metadata;
mod pages;
mod session;
pub(crate) use pages::{query_fields, resource_window};
pub(crate) use session::{resolve_create, StreamOptions};

pub use environments::{
    resolve_create_environment, resolve_environment, resolve_environment_file_create,
    resolve_environment_files_window, resolve_environments_window, CreateEnvironmentBody,
    EnvironmentBody, EnvironmentCreateBody, EnvironmentFileCreateBody, EnvironmentFilesQuery,
};
pub use events::{
    resolve_event, resolve_events_cursor, resolve_submission, ApprovalAnswer, SubmitEvent,
    SubmitEventBody,
};
pub use mcp::{resolve_tools, resolve_tools_value};
pub use metadata::{resolve_metadata, resolve_prompt_cache_options};
pub use pages::{
    last_event_id, resolve_artifacts_window, resolve_items_window, resolve_metrics_window,
    resolve_sessions_window, resolve_subagents_window, resolve_turns_window, ArtifactsQuery,
    EnvironmentsQuery, EventsQuery, ItemsQuery, MetricsQuery, SessionsQuery, SubagentsQuery,
    TurnsQuery,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSessionBody {
    #[serde(rename = "logicalId", default)]
    pub logical_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// Tri-state so an explicit `null` is still "present" for the
    /// `legacy_agent_alias_with_agent_id` rejection.
    #[serde(default)]
    pub instructions: UpdateField<Value>,
    #[serde(default)]
    pub model: UpdateField<Value>,
    /// Caller-declared tools (OpenAI Agents API shape). Kept as a raw value so
    /// a malformed entry or a non-array `tools` reports its exact field path
    /// instead of axum's generic rejection (`resolve_tools` owns normalization).
    #[serde(default)]
    pub tools: UpdateField<Value>,
    #[serde(default)]
    pub agent: Option<AgentBody>,
    /// Official saved-agent selector (`CreateAgentSessionParams.agent_id`).
    ///
    /// Kept raw so `null` or a non-string is the documented `400 invalid_input`
    /// with `details.field="agent_id"` instead of a serde rejection. Only the
    /// top-level spelling selects a saved agent; nested aliases are unknown
    /// fields.
    #[serde(default)]
    pub agent_id: UpdateField<Value>,
    #[serde(default)]
    pub input: Option<CreateInputBody>,
    #[serde(default)]
    pub events: Option<Vec<Value>>,
    #[serde(default)]
    pub environment: Option<EnvironmentBody>,
    #[serde(default)]
    pub vault_ids: UpdateField<Value>,
    /// Official `metadata` string map. Omitted keeps the stored value on an
    /// attach; explicit `null`/`{}` asserts "no metadata" (`sessions.update`
    /// uses the same tri-state).
    #[serde(default)]
    pub metadata: UpdateField<Value>,
    /// Official `prompt_cache_options` (`{ttl: "30m"|"12h"}`); `null` clears and
    /// `{}` uses the official default TTL `30m`.
    #[serde(rename = "prompt_cache_options", default)]
    pub prompt_cache_options: UpdateField<Value>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub stream_options: UpdateField<Value>,
    #[serde(default)]
    pub review: UpdateField<Value>,
    #[serde(default)]
    pub spend_control: UpdateField<Value>,
    #[serde(default)]
    pub access_programs: UpdateField<Value>,
    #[serde(default)]
    pub expires_after: UpdateField<Value>,
}

/// The official `SessionAgentConfigParam` overrides plus the historical
/// `model`/`instructions`/`tools` aliases.
///
/// Unknown keys are collected instead of rejected so `agent.agent_id`,
/// `agent.id` or `agent.name` can name their exact nested path (the top-level
/// `agent_id` is the only selector spelling).
#[derive(Debug, Deserialize)]
pub struct AgentBody {
    /// Official `agent.model` is a string; [`UpdateField`] keeps an explicit
    /// `null` distinguishable from omission so it can be rejected instead of
    /// silently treated as "not supplied".
    #[serde(default)]
    pub model: UpdateField<String>,
    #[serde(default)]
    pub instructions: UpdateField<String>,
    /// Tri-state per field: omitted inherits the saved definition, `null`
    /// resets to the deployment default (or clears a nullable field) and a
    /// value replaces the object/array.
    #[serde(default)]
    pub tools: UpdateField<Value>,
    #[serde(default)]
    pub reasoning: UpdateField<Value>,
    #[serde(default)]
    pub service_tier: UpdateField<Value>,
    #[serde(default)]
    pub text: UpdateField<Value>,
    #[serde(default)]
    pub multi_agent: UpdateField<Value>,
    #[serde(default)]
    pub compaction: UpdateField<Value>,
    #[serde(default)]
    pub experimental: UpdateField<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum CreateInputBody {
    Text(String),
    Blocks(Vec<crate::domain::ContentBlock>),
    OfficialMessages(Vec<Value>),
}

/// `POST /sessions/{id}` body (`SessionUpdateParams`).
///
/// [`UpdateField`] distinguishes omission (keep), explicit `null` (clear) and
/// a value (replace); `Option<Option<T>>` would collapse `null` into
/// "absent" on deserialization.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSessionBody {
    #[serde(default)]
    pub agent: Option<UpdateAgentBody>,
    /// The official update params have no saved-agent selector. Accepted here
    /// only so rebinding is reported as `400 unknown_field` with its field.
    #[serde(default)]
    pub agent_id: UpdateField<Value>,
    #[serde(default)]
    pub metadata: UpdateField<Value>,
    #[serde(rename = "prompt_cache_options", default)]
    pub prompt_cache_options: UpdateField<Value>,
    #[serde(default)]
    pub review: UpdateField<Value>,
    #[serde(default)]
    pub spend_control: UpdateField<Value>,
    #[serde(default)]
    pub access_programs: UpdateField<Value>,
    #[serde(default)]
    pub expires_after: UpdateField<Value>,
    #[serde(default)]
    pub vault_ids: UpdateField<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateAgentBody {
    #[serde(default)]
    pub model: UpdateField<String>,
    #[serde(default)]
    pub tools: UpdateField<Value>,
    #[serde(default)]
    pub reasoning: UpdateField<Value>,
    #[serde(default)]
    pub service_tier: UpdateField<Value>,
    /// 官方 `SessionUpdateParams.Agent` 没有这个字段；显式接收它是为了让
    /// 「运行中更新 instructions」得到 `422 unsupported_contract`，而不是
    /// 误报 `400 unknown_field`（`ARC-EXTERNAL-INSTRUCTIONS-001`）。
    #[serde(default)]
    pub instructions: UpdateField<Value>,
    /// Rebind spellings, accepted only to name the rejected field. Tri-state
    /// keeps an explicit `null` visible as a present (rejected) key.
    #[serde(default)]
    pub agent_id: UpdateField<Value>,
    #[serde(default)]
    pub id: UpdateField<Value>,
    #[serde(default)]
    pub name: UpdateField<Value>,
}

/// `logicalId` is optional for SDK clients: an `Idempotency-Key` gives a stable
/// derived identity, and a fully absent identity is generated once.
pub fn resolve_logical_id(
    body: &CreateSessionBody,
    headers: &HeaderMap,
) -> Result<LogicalId, SwarmError> {
    let key = pages::idempotency_key(headers)?;
    match body.logical_id.as_deref() {
        Some(value) => LogicalId::parse(value),
        None => match key {
            Some(key) => Ok(LogicalId::derived_from_idempotency_key(&key)),
            None => Ok(LogicalId::generate()),
        },
    }
}

/// Resolved create-time agent input.
///
/// A selector request carries only `selection`: the session owner resolves the
/// saved definition in its own critical section, merges the overrides, checks
/// applicability and persists the resulting runtime fields. The no-reference
/// path keeps the historical flat/nested `agent` merge.
#[derive(Debug)]
pub struct ResolvedCreateAgent {
    pub model: Option<String>,
    pub instructions: Option<String>,
    pub mcp_tools: Vec<McpToolSpec>,
    pub selection: Option<SavedAgentSelection>,
}

/// Parse `POST /v1/agents/sessions` agent input.
///
/// `agent_id` is the only saved-agent entry. With it, the legacy top-level
/// `model`/`instructions`/`tools` are an explicit `422` and the inline `agent`
/// object is the official override set. Without it, the historical flat/nested
/// merge and its conflict rules stay in force.
pub fn resolve_create_agent(body: &CreateSessionBody) -> Result<ResolvedCreateAgent, SwarmError> {
    if let Some(agent) = body.agent.as_ref() {
        reject_agent_unknown_fields(agent)?;
    }
    let Some(agent_id) = validate_agent_id(&body.agent_id)? else {
        let (model, instructions) = resolve_legacy_agent(body)?;
        let mcp_tools = resolve_tools(body)?;
        if let Some(agent) = body.agent.as_ref() {
            validate_inline_capabilities(agent)?;
        }
        return Ok(ResolvedCreateAgent {
            model,
            instructions,
            mcp_tools,
            selection: None,
        });
    };
    reject_legacy_agent_fields(body)?;
    let overrides = parse_saved_overrides(body.agent.as_ref())?;
    Ok(ResolvedCreateAgent {
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        selection: Some(SavedAgentSelection::http(agent_id, overrides)),
    })
}

fn invalid_agent_id(message: &str) -> SwarmError {
    SwarmError::invalid_input(message).with_details(json!({ "field": "agent_id" }))
}

fn validate_agent_id(value: &UpdateField<Value>) -> Result<Option<String>, SwarmError> {
    let value = match value {
        UpdateField::Keep => return Ok(None),
        UpdateField::Clear => return Err(invalid_agent_id("agent_id must be a string")),
        UpdateField::Set(value) => value,
    };
    let Value::String(agent_id) = value else {
        return Err(invalid_agent_id("agent_id must be a string"));
    };
    if agent_id.is_empty()
        || agent_id.chars().count() > 64
        || agent_id.chars().any(char::is_control)
    {
        return Err(invalid_agent_id(
            "agent_id must be 1..=64 characters without control characters",
        ));
    }
    Ok(Some(agent_id.clone()))
}

fn reject_legacy_agent_fields(body: &CreateSessionBody) -> Result<(), SwarmError> {
    for (field, present) in [
        ("model", !body.model.is_keep()),
        ("instructions", !body.instructions.is_keep()),
        ("tools", !body.tools.is_keep()),
    ] {
        if present {
            return Err(SwarmError::unsupported_contract_field(
                field,
                "legacy_agent_alias_with_agent_id",
            ));
        }
    }
    Ok(())
}

fn reject_agent_unknown_fields(agent: &AgentBody) -> Result<(), SwarmError> {
    if let Some((key, _)) = agent.extra.iter().next() {
        return Err(super::agent_request::unknown_field(&format!("agent.{key}")));
    }
    Ok(())
}

/// The official config fields of a request without a selector: they must be
/// executable defaults, otherwise the request is refused before a row exists.
fn validate_inline_capabilities(agent: &AgentBody) -> Result<(), SwarmError> {
    use crate::service::agents::{ensure_agent_config_applicable, AgentCapabilities};
    let multi_agent = resolve_optional_config(
        &agent.multi_agent,
        "agent.multi_agent",
        super::agent_request::resolve_multi_agent,
    )?
    .normalized();
    let reasoning = resolve_optional_config(
        &agent.reasoning,
        "agent.reasoning",
        super::agent_request::resolve_reasoning,
    )?;
    let text = resolve_optional_config(
        &agent.text,
        "agent.text",
        super::agent_request::resolve_text,
    )?;
    let compaction = resolve_optional_config(
        &agent.compaction,
        "agent.compaction",
        super::agent_request::resolve_compaction,
    )?;
    let service_tier = resolve_optional_config(
        &agent.service_tier,
        "agent.service_tier",
        super::agent_request::resolve_service_tier,
    )?;
    let experimental = match &agent.experimental {
        UpdateField::Keep | UpdateField::Clear => crate::domain::Experimental::default(),
        UpdateField::Set(value) => {
            let patch =
                super::agent_request::resolve_experimental_patch(value, "agent.experimental")?;
            crate::domain::Experimental {
                time_awareness: patch.time_awareness.unwrap_or(false),
            }
        }
    };
    ensure_agent_config_applicable(
        AgentCapabilities {
            multi_agent: &multi_agent,
            reasoning: &reasoning,
            service_tier,
            text: &text,
            compaction: &compaction,
            experimental: &experimental,
        },
        "agent",
    )
}

fn resolve_optional_config<T: Default>(
    value: &UpdateField<Value>,
    path: &str,
    resolve: fn(&Value, &str) -> Result<T, SwarmError>,
) -> Result<T, SwarmError> {
    match value {
        UpdateField::Keep | UpdateField::Clear => Ok(T::default()),
        UpdateField::Set(value) => resolve(value, path),
    }
}

fn parse_saved_overrides(agent: Option<&AgentBody>) -> Result<SessionAgentOverrides, SwarmError> {
    let mut overrides = SessionAgentOverrides::default();
    let Some(agent) = agent else {
        return Ok(overrides);
    };
    overrides.model = match &agent.model {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => return Err(agent_model_not_string()),
        UpdateField::Set(model) => {
            if model.trim().is_empty() {
                return Err(metadata::metadata_invalid(
                    "agent.model",
                    "model must not be empty",
                ));
            }
            metadata::check_len("agent.model", model, MAX_MODEL_BYTES)?;
            UpdateField::Set(model.clone())
        }
    };
    overrides.instructions = match &agent.instructions {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(instructions) => {
            metadata::check_len("agent.instructions", instructions, MAX_INSTRUCTIONS_BYTES)?;
            UpdateField::Set(instructions.clone())
        }
    };
    overrides.tools = match &agent.tools {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(Value::Array(items)) if items.is_empty() => UpdateField::Clear,
        UpdateField::Set(value) => UpdateField::Set(resolve_tools_value(value, "agent.tools")?),
    };
    overrides.reasoning = match &agent.reasoning {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(value) => UpdateField::Set(super::agent_request::resolve_reasoning(
            value,
            "agent.reasoning",
        )?),
    };
    overrides.text = match &agent.text {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(value) => {
            UpdateField::Set(super::agent_request::resolve_text(value, "agent.text")?)
        }
    };
    overrides.service_tier = match &agent.service_tier {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(value) => UpdateField::Set(super::agent_request::resolve_service_tier(
            value,
            "agent.service_tier",
        )?),
    };
    overrides.multi_agent = match &agent.multi_agent {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(value) => UpdateField::Set(
            super::agent_request::resolve_multi_agent(value, "agent.multi_agent")?.normalized(),
        ),
    };
    overrides.compaction = match &agent.compaction {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(Value::Object(map)) if map.is_empty() => UpdateField::Clear,
        UpdateField::Set(value) => UpdateField::Set(super::agent_request::resolve_compaction(
            value,
            "agent.compaction",
        )?),
    };
    overrides.experimental = match &agent.experimental {
        UpdateField::Keep => crate::domain::ExperimentalPatch::default(),
        UpdateField::Clear => {
            return Err(super::agent_request::invalid_field(
                "agent.experimental",
                "experimental cannot be null",
            ))
        }
        UpdateField::Set(value) => {
            super::agent_request::resolve_experimental_patch(value, "agent.experimental")?
        }
    };
    Ok(overrides)
}

fn legacy_string(value: &UpdateField<Value>, field: &str) -> Result<Option<String>, SwarmError> {
    match value {
        UpdateField::Keep | UpdateField::Clear => Ok(None),
        UpdateField::Set(Value::String(text)) => Ok(Some(text.clone())),
        UpdateField::Set(_) => Err(SwarmError::invalid_input("field must be a string")
            .with_details(json!({ "field": field }))),
    }
}

fn resolve_legacy_agent(
    body: &CreateSessionBody,
) -> Result<(Option<String>, Option<String>), SwarmError> {
    let nested_model = match body.agent.as_ref().map(|agent| &agent.model) {
        None | Some(UpdateField::Keep) => None,
        Some(UpdateField::Clear) => return Err(agent_model_not_string()),
        Some(UpdateField::Set(model)) => Some(model.clone()),
    };
    // `agent: null` equals an omitted inline object; a nested `instructions:
    // null` keeps the pre-C2 "absent" reading on the no-reference path.
    let nested_instructions = match body.agent.as_ref().map(|agent| &agent.instructions) {
        None | Some(UpdateField::Keep) | Some(UpdateField::Clear) => None,
        Some(UpdateField::Set(instructions)) => Some(instructions.clone()),
    };
    let model = merge_agent_field("model", legacy_string(&body.model, "model")?, nested_model)?;
    let instructions = merge_agent_field(
        "instructions",
        legacy_string(&body.instructions, "instructions")?,
        nested_instructions,
    )?;

    if let Some(model) = &model {
        if model.trim().is_empty() {
            return Err(SwarmError::invalid_input("model must not be empty"));
        }
        metadata::check_len("model", model, MAX_MODEL_BYTES)?;
    }
    if let Some(instructions) = &instructions {
        metadata::check_len("instructions", instructions, MAX_INSTRUCTIONS_BYTES)?;
    }
    Ok((model, instructions))
}

fn merge_agent_field(
    field: &str,
    flat: Option<String>,
    nested: Option<String>,
) -> Result<Option<String>, SwarmError> {
    match (flat, nested) {
        (Some(left), Some(right)) if left != right => Err(SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidRequest,
            "flat and nested `agent` fields disagree",
        )
        .with_details(json!({ "field": field }))),
        (Some(value), _) | (None, Some(value)) => Ok(Some(value)),
        (None, None) => Ok(None),
    }
}

fn agent_model_not_string() -> SwarmError {
    metadata::agent_model_not_string()
}

pub fn resolve_create_input(body: &CreateSessionBody) -> Result<Option<String>, SwarmError> {
    if let Some(events) = &body.events {
        if body.input.is_some() {
            return Err(metadata::metadata_invalid(
                "events",
                "input and message events are mutually exclusive",
            ));
        }
        return events::initial_message(events).map(Some);
    }
    let Some(input) = &body.input else {
        return Ok(None);
    };
    let text = match input {
        CreateInputBody::Text(text) => {
            metadata::check_len("input", text, MAX_TEXT_BYTES)?;
            text.clone()
        }
        CreateInputBody::Blocks(blocks) => {
            for block in blocks {
                metadata::check_len("input", block.as_text(), MAX_TEXT_BYTES)?;
            }
            let joined = blocks
                .iter()
                .map(crate::domain::ContentBlock::as_text)
                .collect::<Vec<_>>()
                .join("\n");
            metadata::check_len("input", &joined, MAX_TEXT_BYTES)?;
            joined
        }
        CreateInputBody::OfficialMessages(messages) => {
            let text = events::resolve_official_input_text(messages, "input")?;
            metadata::check_len("input", &text, MAX_TEXT_BYTES)?;
            text
        }
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

fn has_json_content_type(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(axum::http::header::CONTENT_TYPE) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };
    let Some((top, sub)) = value.split(';').next().unwrap_or_default().split_once('/') else {
        return false;
    };
    top.trim().eq_ignore_ascii_case("application")
        && (sub.trim().eq_ignore_ascii_case("json")
            || sub.trim().to_ascii_lowercase().ends_with("+json"))
}

/// Decide whether a `sessions.update` request carries a body at all.
///
/// Official `update(sessionID, body?: SessionUpdateParams | null | undefined)`
/// (`sessions.d.ts:76`) lets the caller omit the body: the SDK then sends `{}`
/// with `content-type: application/json`, while an explicit `null` sends no
/// body and no `content-type`. Either spelling, plus an empty byte stream,
/// means "no update", so all return `None` (a no-op).
///
/// Only a non-empty body is held to the media-type and syntax rules: a
/// non-JSON content-type is `415 invalid_content_type`, and malformed JSON is
/// `400 invalid_request`. A rejection is never silently downgraded to a
/// no-op, which is why `Option<Json<T>>` (whose rejection covers both) is not
/// used here.
pub fn parse_update_body(
    bytes: &[u8],
    headers: &HeaderMap,
) -> Result<Option<UpdateSessionBody>, SwarmError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    if !has_json_content_type(headers) {
        return Err(SwarmError::new(
            ErrorKind::UnsupportedMediaType,
            ErrorCode::InvalidContentType,
            "content-type must be application/json",
        ));
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| {
        SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidRequest,
            "invalid JSON request body",
        )
    })?;
    if value.is_null() {
        return Ok(None);
    }
    // The official SDK's default `update(id)` call sends an empty JSON object;
    // it carries no update fields and must not enter admission or write a row.
    if value.as_object().is_some_and(|object| object.is_empty()) {
        return Ok(None);
    }
    serde_json::from_value(value).map(Some).map_err(|error| {
        if error.to_string().contains("unknown field") {
            SwarmError::new(
                ErrorKind::BadRequest,
                ErrorCode::UnknownField,
                "unknown update field",
            )
        } else {
            SwarmError::new(
                ErrorKind::BadRequest,
                ErrorCode::InvalidRequest,
                "invalid session update",
            )
        }
    })
}

/// `POST /v1/agents/sessions/{id}` body.
pub fn resolve_update(body: UpdateSessionBody) -> Result<SessionUpdateCommand, SwarmError> {
    let agent = body.agent;
    if !body.agent_id.is_keep() {
        return Err(super::agent_request::unknown_field("agent_id"));
    }
    session::check_controls(
        &body.review,
        &body.spend_control,
        &body.access_programs,
        &body.expires_after,
    )?;
    let model = match agent.as_ref().map(|agent| &agent.model) {
        None | Some(UpdateField::Keep) => None,
        Some(UpdateField::Clear) => return Err(agent_model_not_string()),
        Some(UpdateField::Set(model)) => {
            if model.trim().is_empty() {
                return Err(metadata::metadata_invalid(
                    "agent.model",
                    "model must not be empty",
                ));
            }
            metadata::check_len("agent.model", model, MAX_MODEL_BYTES)?;
            Some(model.clone())
        }
    };
    if let Some(agent) = agent.as_ref() {
        if !agent.agent_id.is_keep() {
            return Err(super::agent_request::unknown_field("agent.agent_id"));
        }
        if !agent.id.is_keep() {
            return Err(super::agent_request::unknown_field("agent.id"));
        }
        if !agent.name.is_keep() {
            return Err(super::agent_request::unknown_field("agent.name"));
        }
        // instructions 在 `session/new` 准入并逐字冻结
        // （`ARC-EXTERNAL-INSTRUCTIONS-001`）；运行中没有更新入口。`null`
        // 也不表示清空——清空同样要重写冻结快照。
        if !agent.instructions.is_keep() {
            return Err(SwarmError::instructions_update_unsupported());
        }
        // The official update params carry `reasoning`/`service_tier`, but this
        // deployment has no runtime policy for either. A shape-valid value
        // (including the reset spelling) is a stated `422`; a malformed one is
        // still the precise `400`.
        match &agent.reasoning {
            UpdateField::Keep => {}
            UpdateField::Clear => {
                return Err(SwarmError::unsupported_contract_field(
                    "agent.reasoning",
                    "reasoning_policy_unavailable",
                ))
            }
            UpdateField::Set(value) => {
                super::agent_request::resolve_reasoning(value, "agent.reasoning")?;
                return Err(SwarmError::unsupported_contract_field(
                    "agent.reasoning",
                    "reasoning_policy_unavailable",
                ));
            }
        }
        match &agent.service_tier {
            UpdateField::Keep => {}
            UpdateField::Clear => {
                return Err(SwarmError::unsupported_contract_field(
                    "agent.service_tier",
                    "service_tier_unavailable",
                ))
            }
            UpdateField::Set(value) => {
                super::agent_request::resolve_service_tier(value, "agent.service_tier")?;
                return Err(SwarmError::unsupported_contract_field(
                    "agent.service_tier",
                    "service_tier_unavailable",
                ));
            }
        }
    }
    let mcp_tools = match agent.as_ref().map(|agent| &agent.tools) {
        None | Some(UpdateField::Keep) => None,
        Some(UpdateField::Clear) => Some(Vec::new()),
        Some(UpdateField::Set(value)) => Some(resolve_tools_value(value, "agent.tools")?),
    };
    let metadata = session::metadata(body.metadata)?;
    let prompt_cache_options = session::prompt_cache(body.prompt_cache_options)?;
    Ok(SessionUpdateCommand {
        model,
        mcp_tools,
        metadata,
        prompt_cache_options,
        vault_ids: super::session_vaults::resolve_ids(body.vault_ids)?,
    })
}

fn unsupported_official_field(field: &str) -> SwarmError {
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::InvalidRequest,
        format!("official field `{field}` is not supported by this gateway"),
    )
    .with_details(json!({ "field": field, "supported": false }))
}

#[cfg(test)]
#[path = "request_test.rs"]
mod tests;

#[cfg(test)]
mod session_agent_tests;

#[cfg(test)]
mod events_tests;
#[cfg(test)]
mod mcp_tests;
