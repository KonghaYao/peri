//! Strict request parsing for the saved-Agents registry (`/v1/agents`).
//!
//! Top-level keys are matched explicitly, so an unknown field is `400` rather
//! than silently dropped. Typed values are decoded from the official
//! `openai@7.60.0` shapes; decode failures are reported with a fixed `param`
//! instead of echoing a serde message. The same helpers serve the environment
//! template surface ([`super::template_request`]).

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::http::{header::CONTENT_TYPE, HeaderMap, Uri};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::request::resolve_metadata;
use super::{MAX_INSTRUCTIONS_BYTES, MAX_MODEL_BYTES};
use crate::domain::{
    AgentDefinition, AgentPatch, AgentReasoning, AgentText, Compaction, ErrorCode, ErrorKind,
    ExperimentalPatch, ItemOrder, MultiAgent, PersistedAgentTool, ResourceWindow, ServiceTier,
    SwarmError, TextFormat, TextVerbosity, UpdateField, DEFAULT_RESOURCE_LIMIT,
    MAX_AGENT_TOOLS_JSON_BYTES,
};

/// Official deployment cap on `name` (`plan §1.2`).
const MAX_AGENT_NAME_BYTES: usize = 256;

/// Read a JSON object body.
///
/// - `allow_empty` permits an absent body (an official `*.update` body is
///   optional); a create requires one.
/// - A non-empty body must declare `Content-Type: application/json`.
/// - Parse failures use fixed messages, never the extractor's body text.
pub(crate) fn read_object(
    body: Bytes,
    headers: &HeaderMap,
    allow_empty: bool,
) -> Result<Option<Map<String, Value>>, SwarmError> {
    if body.is_empty() {
        return if allow_empty {
            Ok(None)
        } else {
            Err(SwarmError::invalid_input("request body is required"))
        };
    }
    if !is_json_content_type(headers) {
        return Err(SwarmError::new(
            ErrorKind::UnsupportedMediaType,
            ErrorCode::InvalidContentType,
            "content-type must be application/json",
        ));
    }
    match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        Ok(_) => Err(SwarmError::invalid_input(
            "request body must be a JSON object",
        )),
        Err(_) => Err(SwarmError::invalid_input("request body must be valid JSON")),
    }
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
        })
}

pub(crate) fn unknown_field(name: &str) -> SwarmError {
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::UnknownField,
        "request body contains an unknown field",
    )
    .with_details(serde_json::json!({ "field": name }))
}

pub(crate) fn invalid_field(param: &str, message: &str) -> SwarmError {
    SwarmError::invalid_input(message).with_details(serde_json::json!({ "field": param }))
}

pub(crate) fn io_error(param: &str) -> SwarmError {
    invalid_field(
        param,
        "value does not match the official shape for this field",
    )
}

pub(crate) fn decode<T: DeserializeOwned>(value: &Value, param: &str) -> Result<T, SwarmError> {
    serde_json::from_value(value.clone()).map_err(|_| io_error(param))
}

pub(crate) fn required_string(
    value: &Value,
    param: &str,
    max_bytes: usize,
) -> Result<String, SwarmError> {
    let Value::String(text) = value else {
        return Err(io_error(param));
    };
    if text.is_empty() || text.len() > max_bytes {
        return Err(invalid_field(
            param,
            &format!("{param} must be 1..={max_bytes} UTF-8 bytes"),
        ));
    }
    Ok(text.clone())
}

pub(crate) fn optional_string(
    value: &Value,
    param: &str,
    max_bytes: usize,
    allow_empty: bool,
) -> Result<Option<String>, SwarmError> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            if (text.is_empty() && !allow_empty) || text.len() > max_bytes {
                let range = if allow_empty {
                    format!("0..={max_bytes}")
                } else {
                    format!("1..={max_bytes}")
                };
                return Err(invalid_field(
                    param,
                    &format!("{param} must be {range} UTF-8 bytes"),
                ));
            }
            Ok(Some(text.clone()))
        }
        _ => Err(io_error(param)),
    }
}

pub(crate) fn object(value: &Value, param: &str) -> Result<Map<String, Value>, SwarmError> {
    match value {
        Value::Object(map) => Ok(map.clone()),
        _ => Err(io_error(param)),
    }
}

pub(crate) fn array(value: &Value, param: &str) -> Result<Vec<Value>, SwarmError> {
    match value {
        Value::Array(values) => Ok(values.clone()),
        _ => Err(io_error(param)),
    }
}

/// One tool list, decoded as the official seven-variant enum.
///
/// The compact JSON bound is the official 3 MiB limit; it is checked before a
/// row exists because the state schema also bounds `swarm_agents.tools`.
pub(crate) fn resolve_agent_tools(
    value: &Value,
    param: &str,
) -> Result<Vec<PersistedAgentTool>, SwarmError> {
    let items = array(value, param)?;
    let mut tools = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        tools.push(decode::<PersistedAgentTool>(
            item,
            &format!("{param}[{index}]"),
        )?);
    }
    let bytes = serde_json::to_vec(&tools).map_err(|_| io_error(param))?;
    if bytes.len() > MAX_AGENT_TOOLS_JSON_BYTES {
        return Err(invalid_field(
            param,
            &format!("tools must fit within {MAX_AGENT_TOOLS_JSON_BYTES} bytes of compact JSON"),
        ));
    }
    Ok(tools)
}

pub(crate) fn resolve_multi_agent(value: &Value, param: &str) -> Result<MultiAgent, SwarmError> {
    let mut fields = object(value, param)?;
    let enabled = match fields.remove("enabled") {
        Some(Value::Bool(enabled)) => enabled,
        _ => return Err(io_error(&format!("{param}.enabled"))),
    };
    let max_concurrent_subagents = match fields.remove("max_concurrent_subagents") {
        None => None,
        Some(Value::Number(number)) => {
            let Some(max) = number.as_u64().and_then(|max| u32::try_from(max).ok()) else {
                return Err(io_error(&format!("{param}.max_concurrent_subagents")));
            };
            if max == 0 {
                return Err(invalid_field(
                    &format!("{param}.max_concurrent_subagents"),
                    "max_concurrent_subagents must be a positive integer",
                ));
            }
            Some(max)
        }
        Some(_) => return Err(io_error(&format!("{param}.max_concurrent_subagents"))),
    };
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{param}.{key}")));
    }
    Ok(MultiAgent {
        enabled,
        max_concurrent_subagents,
    })
}

pub(crate) fn resolve_reasoning(value: &Value, param: &str) -> Result<AgentReasoning, SwarmError> {
    let mut fields = object(value, param)?;
    let mut reasoning = AgentReasoning::default();
    if let Some(effort) = fields.remove("effort") {
        reasoning.effort = decode_reasoning_value(&effort, &format!("{param}.effort"))?;
    }
    if let Some(summary) = fields.remove("summary") {
        reasoning.summary = decode_reasoning_value(&summary, &format!("{param}.summary"))?;
    }
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{param}.{key}")));
    }
    Ok(reasoning)
}

fn decode_reasoning_value<T: DeserializeOwned>(
    value: &Value,
    param: &str,
) -> Result<Option<T>, SwarmError> {
    match value {
        Value::Null => Ok(None),
        other => decode(other, param).map(Some),
    }
}

pub(crate) fn resolve_text(value: &Value, param: &str) -> Result<AgentText, SwarmError> {
    let mut fields = object(value, param)?;
    let mut text = AgentText::default();
    if let Some(format) = fields.remove("format") {
        text.format = match format {
            Value::Null => TextFormat::Text,
            other => resolve_text_format(&other, &format!("{param}.format"))?,
        };
    }
    if let Some(verbosity) = fields.remove("verbosity") {
        text.verbosity = match verbosity {
            Value::Null => TextVerbosity::default(),
            other => decode(&other, &format!("{param}.verbosity"))?,
        };
    }
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{param}.{key}")));
    }
    Ok(text)
}

fn resolve_text_format(value: &Value, param: &str) -> Result<TextFormat, SwarmError> {
    let mut fields = object(value, param)?;
    let kind = match fields.remove("type") {
        Some(Value::String(kind)) => kind,
        _ => return Err(io_error(&format!("{param}.type"))),
    };
    match kind.as_str() {
        "text" => {
            if let Some((key, _)) = fields.iter().next() {
                return Err(unknown_field(&format!("{param}.{key}")));
            }
            Ok(TextFormat::Text)
        }
        "json_schema" => {
            let Some(schema) = fields.remove("schema") else {
                return Err(io_error(&format!("{param}.schema")));
            };
            if !schema.is_object() {
                return Err(io_error(&format!("{param}.schema")));
            }
            if let Some((key, _)) = fields.iter().next() {
                return Err(unknown_field(&format!("{param}.{key}")));
            }
            Ok(TextFormat::JsonSchema { schema })
        }
        _ => Err(io_error(&format!("{param}.type"))),
    }
}

pub(crate) fn resolve_service_tier(value: &Value, param: &str) -> Result<ServiceTier, SwarmError> {
    match value {
        Value::Null => Ok(ServiceTier::Auto),
        other => decode(other, param),
    }
}

pub(crate) fn resolve_compaction(value: &Value, param: &str) -> Result<Compaction, SwarmError> {
    if value.is_null() {
        return Ok(Compaction::default());
    }
    let mut fields = object(value, param)?;
    let asynchronous = match fields.remove("async") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(asynchronous)) => asynchronous,
        Some(_) => return Err(io_error(&format!("{param}.async"))),
    };
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{param}.{key}")));
    }
    Ok(Compaction { asynchronous })
}

pub(crate) fn resolve_experimental_patch(
    value: &Value,
    param: &str,
) -> Result<ExperimentalPatch, SwarmError> {
    let mut fields = object(value, param)?;
    let time_awareness = match fields.remove("time_awareness") {
        None => None,
        Some(Value::Bool(enabled)) => Some(enabled),
        Some(_) => return Err(io_error(&format!("{param}.time_awareness"))),
    };
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{param}.{key}")));
    }
    Ok(ExperimentalPatch { time_awareness })
}

/// `POST /v1/agents` body.
pub(crate) fn agent_create(
    body: Option<Map<String, Value>>,
) -> Result<AgentDefinition, SwarmError> {
    let fields = body.unwrap_or_default();
    let mut model = None;
    let mut instructions = None;
    let mut name = None;
    let mut metadata = BTreeMap::new();
    let mut tools = Vec::new();
    let mut multi_agent = MultiAgent::default();
    let mut reasoning = AgentReasoning::default();
    let mut service_tier = ServiceTier::Auto;
    let mut text = AgentText::default();
    let mut compaction = Compaction::default();
    let mut experimental = crate::domain::Experimental::default();
    for (key, value) in fields {
        match key.as_str() {
            "model" => model = Some(required_string(&value, "model", MAX_MODEL_BYTES)?),
            "instructions" => {
                instructions =
                    optional_string(&value, "instructions", MAX_INSTRUCTIONS_BYTES, true)?;
            }
            "name" => name = optional_string(&value, "name", MAX_AGENT_NAME_BYTES, false)?,
            "metadata" => match &value {
                Value::Null => metadata = BTreeMap::new(),
                other => metadata = resolve_metadata(other, "metadata")?,
            },
            "tools" => match &value {
                Value::Null => tools = Vec::new(),
                other => tools = resolve_agent_tools(other, "tools")?,
            },
            "multi_agent" => match &value {
                Value::Null => multi_agent = MultiAgent::default(),
                other => multi_agent = resolve_multi_agent(other, "multi_agent")?,
            },
            "reasoning" => match &value {
                Value::Null => reasoning = AgentReasoning::default(),
                other => reasoning = resolve_reasoning(other, "reasoning")?,
            },
            "service_tier" => service_tier = resolve_service_tier(&value, "service_tier")?,
            "text" => match &value {
                Value::Null => text = AgentText::default(),
                other => text = resolve_text(other, "text")?,
            },
            "compaction" => compaction = resolve_compaction(&value, "compaction")?,
            "experimental" => {
                let patch = resolve_experimental_patch(&value, "experimental")?;
                experimental.time_awareness = patch.time_awareness.unwrap_or(false);
            }
            other => return Err(unknown_field(other)),
        }
    }
    let Some(model) = model else {
        return Err(invalid_field("model", "model is required"));
    };
    Ok(AgentDefinition {
        model,
        instructions,
        name,
        metadata,
        tools,
        multi_agent,
        reasoning,
        service_tier,
        text,
        compaction,
        experimental,
    })
}

/// `POST /v1/agents/{agent_id}` body: omitted keeps, `null` clears.
pub(crate) fn agent_update(body: Option<Map<String, Value>>) -> Result<AgentPatch, SwarmError> {
    let fields = body.unwrap_or_default();
    let mut patch = AgentPatch::default();
    for (key, value) in fields {
        match key.as_str() {
            // `model` is not nullable in the official update params.
            "model" => {
                if value.is_null() {
                    return Err(invalid_field("model", "model cannot be null"));
                }
                patch.model = Some(required_string(&value, "model", MAX_MODEL_BYTES)?);
            }
            "instructions" => {
                patch.instructions =
                    update_string(&value, "instructions", MAX_INSTRUCTIONS_BYTES, true)?;
            }
            "name" => patch.name = update_string(&value, "name", MAX_AGENT_NAME_BYTES, false)?,
            "metadata" => {
                patch.metadata = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(resolve_metadata(other, "metadata")?),
                };
            }
            "tools" => {
                patch.tools = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(resolve_agent_tools(other, "tools")?),
                };
            }
            "multi_agent" => {
                patch.multi_agent = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(resolve_multi_agent(other, "multi_agent")?),
                };
            }
            "reasoning" => {
                patch.reasoning = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(resolve_reasoning(other, "reasoning")?),
                };
            }
            "service_tier" => {
                patch.service_tier = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(resolve_service_tier(other, "service_tier")?),
                };
            }
            "text" => {
                patch.text = match &value {
                    Value::Null => UpdateField::Clear,
                    other => UpdateField::Set(resolve_text(other, "text")?),
                };
            }
            // `null` and `{}` both mean blocking compaction (official).
            "compaction" => {
                patch.compaction = match &value {
                    Value::Null => UpdateField::Clear,
                    Value::Object(map) if map.is_empty() => UpdateField::Clear,
                    other => UpdateField::Set(resolve_compaction(other, "compaction")?),
                };
            }
            "experimental" => {
                if value.is_null() {
                    return Err(invalid_field("experimental", "experimental cannot be null"));
                }
                patch.experimental = resolve_experimental_patch(&value, "experimental")?;
            }
            other => return Err(unknown_field(other)),
        }
    }
    Ok(patch)
}

fn update_string(
    value: &Value,
    param: &str,
    max_bytes: usize,
    allow_empty: bool,
) -> Result<UpdateField<String>, SwarmError> {
    match value {
        Value::Null => Ok(UpdateField::Clear),
        other => optional_string(other, param, max_bytes, allow_empty)
            .map(|text| text.map_or(UpdateField::Clear, UpdateField::Set)),
    }
}

/// Parse `after` / `limit` / `order` for an Agents-family list.
pub(crate) fn resource_window(uri: &Uri, max_limit: u32) -> Result<ResourceWindow, SwarmError> {
    let mut order = ItemOrder::Desc;
    let mut after = None;
    let mut limit = None;
    let mut seen = BTreeSet::new();
    if let Some(query) = uri.query() {
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            let key = key.as_ref();
            if !seen.insert(key.to_owned()) {
                return Err(SwarmError::invalid_query("duplicate query parameter")
                    .with_details(serde_json::json!({ "field": key })));
            }
            match key {
                "after" => {
                    if !value.is_empty() {
                        after = Some(value.into_owned());
                    }
                }
                "limit" => {
                    let parsed = value.parse::<u32>().map_err(|_| {
                        SwarmError::invalid_query("limit must be a positive integer")
                            .with_details(serde_json::json!({ "field": "limit" }))
                    })?;
                    if parsed == 0 || parsed > max_limit {
                        return Err(SwarmError::invalid_query(format!(
                            "limit must be within 1..={max_limit}"
                        ))
                        .with_details(serde_json::json!({ "field": "limit" })));
                    }
                    limit = Some(parsed);
                }
                "order" => order = ItemOrder::parse(&value)?,
                other => {
                    return Err(SwarmError::invalid_query(format!(
                        "unknown query parameter `{other}`"
                    ))
                    .with_details(serde_json::json!({ "field": other })));
                }
            }
        }
    }
    Ok(ResourceWindow {
        order,
        after,
        limit: limit.unwrap_or(DEFAULT_RESOURCE_LIMIT),
    })
}
