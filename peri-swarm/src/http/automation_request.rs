//! Strict request parsing for `/v1/agents/automations`.
//!
//! Top-level and target keys are matched explicitly: an unknown field is a
//! `400`, never silently dropped. Fields this deployment cannot honour follow
//! `plan §1.6` and are `422` with a `param` pointing at the exact target path.
//! Decoding shares [`super::agent_request`] helpers so both registries report
//! errors with one shape.

use std::collections::BTreeSet;

use axum::http::Uri;
use serde_json::{Map, Value};

use super::agent_request::{
    array, decode, invalid_field, io_error, object, required_string, resolve_agent_tools,
    resource_window, unknown_field,
};
use super::request::resolve_metadata;
use super::{MAX_INSTRUCTIONS_BYTES, MAX_MODEL_BYTES, MAX_TEXT_BYTES};
use crate::domain::{
    AgentReasoning, AgentText, AutomationAgentConfig, AutomationEnvironment,
    AutomationInputContent, AutomationInputMessage, AutomationTarget, AutomationWindow, Compaction,
    Experimental, InputMessageKind, InputRole, ItemOrder, LogicalId, MultiAgent, ResourceWindow,
    ServiceTier, SwarmError, DEFAULT_RESOURCE_LIMIT, MAX_RESOURCE_LIMIT,
};
use crate::service::automations::{AutomationDraft, AutomationUpdate};

const MAX_NAME_BYTES: usize = 256;
const MAX_EXPRESSION_BYTES: usize = 256;
const MAX_TIMEZONE_BYTES: usize = 64;
const MAX_AGENT_ID_BYTES: usize = 128;
const MAX_SESSION_ID_BYTES: usize = 128;
const MAX_ENVIRONMENT_ID_BYTES: usize = 256;

/// `POST /v1/agents/automations`.
pub(crate) fn automation_create(
    body: Option<Map<String, Value>>,
) -> Result<AutomationDraft, SwarmError> {
    let mut fields = body.ok_or_else(|| SwarmError::invalid_input("request body is required"))?;
    let kind = match fields.remove("type") {
        Some(Value::String(kind)) => kind,
        Some(_) => return Err(io_error("type")),
        None => return Err(invalid_field("type", "type is required")),
    };
    let name = required_string(
        &fields
            .remove("name")
            .ok_or_else(|| invalid_field("name", "name is required"))?,
        "name",
        MAX_NAME_BYTES,
    )?;
    let metadata = match fields.remove("metadata") {
        None | Some(Value::Null) => Default::default(),
        Some(value) => resolve_metadata(&value, "metadata")?,
    };
    let target = match fields.remove("target") {
        Some(value) => automation_target(&value)?,
        None => return Err(invalid_field("target", "target is required")),
    };
    let schedule = match kind.as_str() {
        "periodic" => {
            let expression = required_string(
                &fields
                    .remove("expression")
                    .ok_or_else(|| invalid_field("expression", "expression is required"))?,
                "expression",
                MAX_EXPRESSION_BYTES,
            )?;
            let timezone = required_string(
                &fields
                    .remove("timezone")
                    .ok_or_else(|| invalid_field("timezone", "timezone is required"))?,
                "timezone",
                MAX_TIMEZONE_BYTES,
            )?;
            crate::domain::AutomationSchedule::Periodic {
                expression,
                timezone,
            }
        }
        "once" => {
            let run_at = required_i64(&mut fields, "run_at", "run_at")?;
            crate::domain::AutomationSchedule::Once { run_at }
        }
        _ => return Err(invalid_field("type", "type must be `periodic` or `once`")),
    };
    reject_unknown(&fields, "")?;
    Ok(AutomationDraft {
        name,
        metadata,
        schedule,
        target,
    })
}

/// `POST /v1/agents/automations/{automation_id}`.
pub(crate) fn automation_update(
    body: Option<Map<String, Value>>,
) -> Result<AutomationUpdate, SwarmError> {
    let Some(mut fields) = body else {
        return Ok(AutomationUpdate::default());
    };
    let mut update = AutomationUpdate::default();
    if let Some(value) = fields.remove("name") {
        update.name = Some(required_string(&value, "name", MAX_NAME_BYTES)?);
    }
    if let Some(value) = fields.remove("metadata") {
        update.metadata = Some(match value {
            Value::Null => Default::default(),
            value => resolve_metadata(&value, "metadata")?,
        });
    }
    if let Some(value) = fields.remove("target") {
        update.target = Some(automation_target(&value)?);
    }
    if let Some(value) = fields.remove("expression") {
        update.expression = Some(required_string(&value, "expression", MAX_EXPRESSION_BYTES)?);
    }
    if let Some(value) = fields.remove("timezone") {
        update.timezone = Some(required_string(&value, "timezone", MAX_TIMEZONE_BYTES)?);
    }
    if fields.contains_key("run_at") {
        update.run_at = Some(required_i64(&mut fields, "run_at", "run_at")?);
    }
    reject_unknown(&fields, "")?;
    Ok(update)
}

fn required_i64(fields: &mut Map<String, Value>, key: &str, path: &str) -> Result<i64, SwarmError> {
    match fields.remove(key) {
        Some(Value::Number(number)) => number.as_i64().ok_or_else(|| io_error(path)),
        Some(_) => Err(io_error(path)),
        None => Err(invalid_field(path, "field is required")),
    }
}

/// `GET /v1/agents/automations` query: id keyset plus the official
/// `session_id` filter.
pub(crate) fn automations_window(uri: &Uri) -> Result<AutomationWindow, SwarmError> {
    let mut window = AutomationWindow::desc(DEFAULT_RESOURCE_LIMIT);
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
                        window.after = Some(value.into_owned());
                    }
                }
                "limit" => window.limit = parse_limit(&value)?,
                "order" => window.order = ItemOrder::parse(&value)?,
                "session_id" => {
                    let value = value.into_owned();
                    LogicalId::parse(&value).map_err(|_| {
                        SwarmError::invalid_query("session_id must be a valid session identity")
                            .with_details(serde_json::json!({ "field": "session_id" }))
                    })?;
                    window.session_id = Some(value);
                }
                other => {
                    return Err(SwarmError::invalid_query(format!(
                        "unknown query parameter `{other}`"
                    ))
                    .with_details(serde_json::json!({ "field": other })));
                }
            }
        }
    }
    Ok(window)
}

fn parse_limit(value: &str) -> Result<u32, SwarmError> {
    let parsed = value.parse::<u32>().map_err(|_| {
        SwarmError::invalid_query("limit must be a positive integer")
            .with_details(serde_json::json!({ "field": "limit" }))
    })?;
    if parsed == 0 || parsed > MAX_RESOURCE_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={MAX_RESOURCE_LIMIT}"
        ))
        .with_details(serde_json::json!({ "field": "limit" })));
    }
    Ok(parsed)
}

/// `GET /v1/agents/automations/{automation_id}/invocations` query.
pub(crate) fn invocations_window(uri: &Uri) -> Result<ResourceWindow, SwarmError> {
    resource_window(uri, MAX_RESOURCE_LIMIT)
}

fn automation_target(value: &Value) -> Result<AutomationTarget, SwarmError> {
    let mut fields = object(value, "target")?;
    let kind = match fields.remove("type") {
        Some(Value::String(kind)) => kind,
        Some(_) => return Err(io_error("target.type")),
        None => return Err(invalid_field("target.type", "type is required")),
    };
    match kind.as_str() {
        "new_session" => {
            let agent = match fields.remove("agent") {
                None | Some(Value::Null) => None,
                Some(value) => Some(inline_agent(&value)?),
            };
            let agent_id = match fields.remove("agent_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(agent_id)) => {
                    if agent_id.is_empty() || agent_id.len() > MAX_AGENT_ID_BYTES {
                        return Err(invalid_field(
                            "target.agent_id",
                            "agent_id must be 1..=128 UTF-8 bytes",
                        ));
                    }
                    Some(agent_id)
                }
                Some(_) => return Err(io_error("target.agent_id")),
            };
            if agent.is_some() == agent_id.is_some() {
                return Err(invalid_field(
                    "target.agent",
                    "exactly one of agent or agent_id is required",
                ));
            }
            let environment = match fields.remove("environment") {
                Some(value) => automation_environment(&value)?,
                None => {
                    return Err(invalid_field(
                        "target.environment",
                        "environment is required",
                    ))
                }
            };
            let input = match fields.remove("input") {
                Some(value) => automation_input(&value)?,
                None => return Err(invalid_field("target.input", "input is required")),
            };
            let metadata = match fields.remove("metadata") {
                None | Some(Value::Null) => Default::default(),
                Some(value) => resolve_metadata(&value, "target.metadata")?,
            };
            let vault_ids = match fields.remove("vault_ids") {
                None | Some(Value::Null) => Vec::new(),
                Some(value) => automation_vault_ids(&value)?,
            };
            if !vault_ids.is_empty() && matches!(environment, AutomationEnvironment::None) {
                return Err(SwarmError::new(
                    crate::domain::ErrorKind::Unprocessable,
                    crate::domain::ErrorCode::VaultRequiresHostedEnvironment,
                    "vault_ids require an openai_hosted environment",
                )
                .with_details(serde_json::json!({ "param": "target.vault_ids" })));
            }
            reject_unknown(&fields, "target.")?;
            Ok(AutomationTarget::NewSession {
                agent,
                agent_id,
                environment,
                input,
                metadata,
                vault_ids,
                session_id: None,
            })
        }
        "existing_session" => {
            let session_id = required_string(
                &fields
                    .remove("session_id")
                    .ok_or_else(|| invalid_field("target.session_id", "session_id is required"))?,
                "target.session_id",
                MAX_SESSION_ID_BYTES,
            )?;
            LogicalId::parse(&session_id).map_err(|_| {
                invalid_field(
                    "target.session_id",
                    "session_id must be a valid session identity",
                )
            })?;
            let instructions = required_string(
                &fields.remove("instructions").ok_or_else(|| {
                    invalid_field("target.instructions", "instructions are required")
                })?,
                "target.instructions",
                MAX_TEXT_BYTES,
            )?;
            reject_unknown(&fields, "target.")?;
            Ok(AutomationTarget::ExistingSession {
                instructions,
                session_id,
                agent_id: None,
            })
        }
        _ => Err(invalid_field(
            "target.type",
            "type must be `new_session` or `existing_session`",
        )),
    }
}

fn automation_environment(value: &Value) -> Result<AutomationEnvironment, SwarmError> {
    let mut fields = object(value, "target.environment")?;
    let kind = match fields.remove("type") {
        Some(Value::String(kind)) => kind,
        Some(_) => return Err(io_error("target.environment.type")),
        None => return Err(invalid_field("target.environment.type", "type is required")),
    };
    match kind.as_str() {
        "none" => {
            reject_unsupported_environment_fields(&fields)?;
            Ok(AutomationEnvironment::None)
        }
        "openai_hosted" => {
            let environment_id = match fields.remove("environment_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) => {
                    if id.is_empty() || id.len() > MAX_ENVIRONMENT_ID_BYTES {
                        return Err(invalid_field(
                            "target.environment.environment_id",
                            "environment_id must be 1..=256 UTF-8 bytes",
                        ));
                    }
                    Some(id)
                }
                Some(_) => return Err(io_error("target.environment.environment_id")),
            };
            reject_unsupported_environment_fields(&fields)?;
            Ok(AutomationEnvironment::OpenAiHosted { environment_id })
        }
        other => Err(
            SwarmError::unsupported_environment(other).with_details(serde_json::json!({
                "param": "target.environment.type",
                "received": other,
                "supported": ["none", "openai_hosted"],
            })),
        ),
    }
}

/// Every hosted override this deployment cannot honour is `422` before a target
/// is built; an explicit `null` is the official "not set" and stays accepted.
fn reject_unsupported_environment_fields(fields: &Map<String, Value>) -> Result<(), SwarmError> {
    for (key, value) in fields {
        if !value.is_null() {
            return Err(SwarmError::unsupported_automation_environment_field(key));
        }
    }
    Ok(())
}

fn automation_vault_ids(value: &Value) -> Result<Vec<String>, SwarmError> {
    let items = array(value, "target.vault_ids")?;
    let mut ids = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let path = format!("target.vault_ids[{index}]");
        let Value::String(id) = item else {
            return Err(io_error(&path));
        };
        ids.push(id.clone());
    }
    crate::vaults::validation::mount_vault_ids(ids).map_err(|_| {
        invalid_field(
            "target.vault_ids",
            "vault_ids must be at most 10 unique vault ids",
        )
    })
}

fn automation_input(value: &Value) -> Result<Vec<AutomationInputMessage>, SwarmError> {
    let items = array(value, "target.input")?;
    if items.is_empty() {
        return Err(invalid_field(
            "target.input",
            "input must contain at least one message",
        ));
    }
    let mut messages = Vec::with_capacity(items.len());
    let mut total_bytes = 0usize;
    for (index, item) in items.iter().enumerate() {
        let path = format!("target.input[{index}]");
        let mut fields = object(item, &path)?;
        let role = match fields.remove("role") {
            None | Some(Value::Null) => InputRole::User,
            Some(Value::String(role)) if role == "user" => InputRole::User,
            _ => return Err(unsupported_input(&path)),
        };
        let kind = match fields.remove("type") {
            None | Some(Value::Null) => InputMessageKind::Message,
            Some(Value::String(kind)) if kind == "message" => InputMessageKind::Message,
            _ => return Err(unsupported_input(&path)),
        };
        let content = match fields.remove("content") {
            Some(value) => array(&value, &format!("{path}.content"))?,
            None => {
                return Err(invalid_field(
                    &format!("{path}.content"),
                    "content is required",
                ))
            }
        };
        let mut parts = Vec::with_capacity(content.len());
        for (part_index, part) in content.iter().enumerate() {
            let part_path = format!("{path}.content[{part_index}]");
            let mut part_fields = object(part, &part_path)?;
            match part_fields.remove("type") {
                Some(Value::String(kind)) if kind == "input_text" => {}
                _ => return Err(unsupported_input(&path)),
            }
            let text = required_string(
                &part_fields.remove("text").ok_or_else(|| {
                    invalid_field(&format!("{part_path}.text"), "text is required")
                })?,
                &format!("{part_path}.text"),
                MAX_TEXT_BYTES,
            )?;
            reject_unknown(&part_fields, &format!("{part_path}."))?;
            total_bytes = total_bytes.saturating_add(text.len());
            if total_bytes > MAX_TEXT_BYTES {
                return Err(invalid_field(
                    "target.input",
                    "input text must fit within 1 MiB",
                ));
            }
            parts.push(AutomationInputContent::InputText { text });
        }
        if parts.is_empty() {
            return Err(invalid_field(
                &format!("{path}.content"),
                "content must contain at least one input_text",
            ));
        }
        reject_unknown(&fields, &format!("{path}."))?;
        messages.push(AutomationInputMessage {
            content: parts,
            role,
            kind,
        });
    }
    Ok(messages)
}

/// Input outside the official `user` + `input_text` subset.
fn unsupported_input(path: &str) -> SwarmError {
    SwarmError::unsupported_contract_field(path, "user_text_only")
}

fn inline_agent(value: &Value) -> Result<AutomationAgentConfig, SwarmError> {
    let fields = object(value, "target.agent")?;
    let mut allowed = BTreeSet::from([
        "model",
        "instructions",
        "tools",
        "multi_agent",
        "reasoning",
        "service_tier",
        "text",
        "compaction",
        "experimental",
    ]);
    for key in fields.keys() {
        if !allowed.remove(key.as_str()) {
            return Err(unknown_field(&format!("target.agent.{key}")));
        }
    }
    let model = required_string(
        fields
            .get("model")
            .ok_or_else(|| invalid_field("target.agent.model", "model is required"))?,
        "target.agent.model",
        MAX_MODEL_BYTES,
    )?;
    let instructions = match fields.get("instructions") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => {
            if text.len() > MAX_INSTRUCTIONS_BYTES {
                return Err(invalid_field(
                    "target.agent.instructions",
                    "instructions must fit within 64 KiB",
                ));
            }
            Some(text.clone())
        }
        Some(_) => return Err(io_error("target.agent.instructions")),
    };
    let tools = match fields.get("tools") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => resolve_agent_tools(value, "target.agent.tools")?,
    };
    let multi_agent = match fields.get("multi_agent") {
        None | Some(Value::Null) => MultiAgent::disabled(),
        Some(value) => {
            reject_nested_unknown(
                value,
                "target.agent.multi_agent",
                &["enabled", "max_concurrent_subagents"],
            )?;
            if !value.get("enabled").is_some_and(Value::is_boolean) {
                return Err(io_error("target.agent.multi_agent.enabled"));
            }
            decode(value, "target.agent.multi_agent")?
        }
    };
    let reasoning = match fields.get("reasoning") {
        None | Some(Value::Null) => AgentReasoning::default(),
        Some(value) => {
            reject_nested_unknown(value, "target.agent.reasoning", &["effort", "summary"])?;
            decode(value, "target.agent.reasoning")?
        }
    };
    let service_tier = match fields.get("service_tier") {
        None | Some(Value::Null) => ServiceTier::default(),
        Some(value) => decode(value, "target.agent.service_tier")?,
    };
    let text = match fields.get("text") {
        None | Some(Value::Null) => AgentText::default(),
        Some(value) => {
            reject_nested_unknown(value, "target.agent.text", &["format", "verbosity"])?;
            decode(value, "target.agent.text")?
        }
    };
    let compaction = match fields.get("compaction") {
        None | Some(Value::Null) => Compaction::default(),
        Some(value) => {
            reject_nested_unknown(value, "target.agent.compaction", &["async"])?;
            decode(value, "target.agent.compaction")?
        }
    };
    let experimental = match fields.get("experimental") {
        None | Some(Value::Null) => Experimental::default(),
        Some(value) => {
            reject_nested_unknown(value, "target.agent.experimental", &["time_awareness"])?;
            decode(value, "target.agent.experimental")?
        }
    };
    Ok(AutomationAgentConfig {
        model,
        instructions,
        tools,
        multi_agent,
        reasoning,
        service_tier,
        text,
        compaction,
        experimental,
    })
}

fn reject_nested_unknown(value: &Value, path: &str, allowed: &[&str]) -> Result<(), SwarmError> {
    let Value::Object(fields) = value else {
        return Err(io_error(path));
    };
    let allowed: BTreeSet<&str> = allowed.iter().copied().collect();
    for key in fields.keys() {
        if !allowed.contains(key.as_str()) {
            return Err(unknown_field(&format!("{path}.{key}")));
        }
    }
    Ok(())
}

fn reject_unknown(fields: &Map<String, Value>, prefix: &str) -> Result<(), SwarmError> {
    if let Some((key, _)) = fields.iter().next() {
        return Err(unknown_field(&format!("{prefix}{key}")));
    }
    Ok(())
}
