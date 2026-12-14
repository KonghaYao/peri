//! Peri AskUserQuestion actions. Only the form the ACP broker builds for
//! native questions is supported. A tool-originated MCP form must never be
//! treated as a native question, even if it copies all the question keys.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const REQUEST_TYPE: &str = "peri_elicitation_request";
pub const RESULT_EVENT: &str = "agent.session.input.peri_elicitation_request_result";
pub const ID_PREFIX: &str = "elicit_";

pub(crate) fn request_type(request_id: &str) -> &'static str {
    if request_id.starts_with(ID_PREFIX) {
        REQUEST_TYPE
    } else {
        super::MCP_APPROVAL_REQUEST
    }
}

pub(crate) fn action(request_id: &str, turn_id: &str, request: &Value) -> Value {
    json!({
        "type": REQUEST_TYPE,
        "request_id": request_id,
        "turn_id": turn_id,
        "request": request,
    })
}

fn only_keys(value: &Value, allowed: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
}

fn text(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn valid_choices(value: &Value) -> bool {
    value.as_array().is_some_and(|choices| {
        !choices.is_empty()
            && choices.iter().all(|choice| {
                only_keys(choice, &["const", "title", "description"])
                    && text(&choice["const"])
                    && text(&choice["title"])
                    && choice.get("description").is_none_or(Value::is_string)
            })
    })
}

fn valid_question(question: &Value) -> bool {
    if !text(&question["description"]) || !question["title"].is_string() {
        return false;
    }
    match question["type"].as_str() {
        Some("string") => {
            only_keys(question, &["type", "title", "description", "oneOf"])
                && question.get("oneOf").is_none_or(valid_choices)
        }
        Some("array") => {
            only_keys(question, &["type", "title", "description", "items"])
                && only_keys(&question["items"], &["anyOf"])
                && valid_choices(&question["items"]["anyOf"])
        }
        _ => false,
    }
}

/// Limit projection to the known question shape. Do not expose transport ids,
/// metadata or unsupported schema constraints to the management API.
pub(crate) fn form(params: &Value) -> Option<Value> {
    let schema = &params["requestedSchema"];
    let fields = schema["properties"].as_object()?;
    if params["mode"] != "form"
        || params["_meta"].get("io.peri/mcpElicitation").is_some()
        || !text(&params["message"])
        || schema["type"] != "object"
        || !only_keys(schema, &["type", "properties", "required"])
        || schema.get("required").is_some_and(|required| {
            !required.as_array().is_some_and(|keys| {
                keys.iter()
                    .all(|key| key.as_str().is_some_and(|key| fields.contains_key(key)))
            })
        })
        || !(1..=4).contains(&fields.len())
        || !(0..fields.len()).all(|index| {
            fields
                .get(&format!("ask_user_question_{index}"))
                .is_some_and(valid_question)
        })
    {
        return None;
    }
    Some(json!({
        "type": "form",
        "message": params["message"],
        "requestedSchema": schema,
    }))
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Answer {
    Text(String),
    Choices(Vec<String>),
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ElicitationResponse {
    Accept { content: BTreeMap<String, Answer> },
    Decline {},
    Cancel {},
}

impl fmt::Debug for ElicitationResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ElicitationResponse {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Accept { .. } => "accept",
            Self::Decline {} => "decline",
            Self::Cancel {} => "cancel",
        }
    }

    /// An AskUserQuestion choice can also be custom text. Every question
    /// needs an actual answer, including those without preset choices.
    pub(crate) fn matches(&self, request: &Value) -> bool {
        let Self::Accept { content } = self else {
            return true;
        };
        let Some(fields) = request["requestedSchema"]["properties"].as_object() else {
            return false;
        };
        content.len() == fields.len()
            && fields.iter().all(
                |(key, field)| match (field["type"].as_str(), content.get(key)) {
                    (Some("string"), Some(Answer::Text(value))) => !value.trim().is_empty(),
                    (Some("array"), Some(Answer::Choices(values))) => {
                        !values.is_empty() && values.iter().all(|value| !value.trim().is_empty())
                    }
                    _ => false,
                },
            )
    }
}
