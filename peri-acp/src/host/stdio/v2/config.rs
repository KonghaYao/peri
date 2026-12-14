//! Validate session configuration selections against the advertised options.

use serde_json::Value;

use crate::transport::types::RequestId;

use super::errors;
use super::state::{Connection, Reply, Routed};

pub(super) fn set_config_option(
    connection: &mut Connection,
    id: RequestId,
    params: &Value,
) -> Routed {
    let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
        return Routed::Answered(Err(errors::invalid_params("Missing sessionId")));
    };
    let Some(slot) = connection.slot(session_id) else {
        return Routed::Answered(Err(errors::session_not_found(session_id)));
    };
    let Some(config_id) = params.get("configId").and_then(Value::as_str) else {
        return Routed::Answered(Err(errors::invalid_params("Missing configId")));
    };
    let value = match params.get("type").and_then(Value::as_str) {
        Some("id") => match params.get("value").and_then(Value::as_str) {
            Some(value) => value,
            None => {
                return Routed::Answered(Err(errors::invalid_params(
                    "Missing session configuration value",
                )))
            }
        },
        Some("boolean") => {
            return Routed::Answered(Err(errors::invalid_params(
                "Peri ACP v2 advertises no boolean session configuration option",
            )))
        }
        _ => {
            return Routed::Answered(Err(errors::invalid_params(
                "Unsupported session configuration value type",
            )))
        }
    };
    if let Some(option) = slot
        .config
        .iter()
        .find(|option| option.get("configId").and_then(Value::as_str) == Some(config_id))
    {
        if !option_accepts(option, value) {
            return Routed::Answered(Err(errors::invalid_params(format!(
                "Invalid value for session configuration option {config_id}"
            ))));
        }
    } else if !slot.config.is_empty() {
        return Routed::Answered(Err(errors::invalid_params(format!(
            "Unknown session configuration option {config_id}"
        ))));
    }
    connection
        .replies
        .insert(id.clone(), Reply::ConfigOptions(session_id.to_owned()));
    Routed::Forward {
        id,
        method: "session/set_config_option".into(),
        params: params.clone(),
    }
}

/// Whether a select option lists `value` (ungrouped values or a group's values).
///
/// Options the host does not understand are forwarded untouched: the pinned
/// rule for an unknown type is to ignore it, not to reject it.
fn option_accepts(option: &Value, value: &str) -> bool {
    if option.get("type").and_then(Value::as_str) != Some("select") {
        return true;
    }
    let Some(options) = option.get("options").and_then(Value::as_array) else {
        return true;
    };
    options.iter().any(|entry| {
        entry.get("value").and_then(Value::as_str) == Some(value)
            || entry
                .get("options")
                .and_then(Value::as_array)
                .is_some_and(|group| {
                    group
                        .iter()
                        .any(|inner| inner.get("value").and_then(Value::as_str) == Some(value))
                })
    })
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;
