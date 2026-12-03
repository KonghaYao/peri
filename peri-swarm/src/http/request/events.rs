//! `POST /v1/agents/sessions/{id}/events` request parsing.

use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::metadata::check_len;
use super::pages::{last_event_id, resolve_input_id, EventsQuery};
use crate::domain::input::OFFICIAL_CANCEL_EVENT;
use crate::domain::{
    ContentBlock, Cursor, EventCursor, InputKind, InputMode, InputSubmission, LogicalId, SwarmError,
};
use crate::http::MAX_TEXT_BYTES;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitEventBody {
    /// Official Agents API envelope. When present, the native fields are
    /// rejected instead of being interpreted (`design §4.4`).
    #[serde(default)]
    pub events: Option<Value>,
    #[serde(rename = "inputId", default)]
    pub input_id: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    /// `Option` distinguishes an absent field from `[]` so the official
    /// envelope can reject any native field, including an empty one. The
    /// deserializer still rejects an explicit `null` exactly like the previous
    /// `Vec` field did.
    #[serde(default, deserialize_with = "present_vec")]
    pub attachments: Option<Vec<ContentBlock>>,
    #[serde(rename = "pluginSelections", default, deserialize_with = "present_vec")]
    pub plugin_selections: Option<Vec<String>>,
    #[serde(rename = "originalDraft", default)]
    pub original_draft: Option<String>,
}

fn present_vec<'de, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Vec::<T>::deserialize(deserializer).map(Some)
}

/// The official message input event.
const OFFICIAL_INPUT_EVENT: &str = "agent.session.input.message";
/// The official MCP approval answer event.
const OFFICIAL_APPROVAL_RESULT_EVENT: &str = "agent.session.input.mcp_approval_request_result";

/// One accepted `POST /events` submission.
#[derive(Clone, Debug, PartialEq)]
pub enum SubmitEvent {
    /// A user/control input that opens or steers a turn.
    Input(InputSubmission),
    /// An answer to a pending MCP approval. It settles one tool call and never
    /// creates or queues a turn.
    Approval(ApprovalAnswer),
}

/// One validated approval answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalAnswer {
    pub request_id: String,
    pub decision: crate::domain::ApprovalDecision,
    /// `Idempotency-Key` of this answer (optional); a replay returns the same
    /// receipt instead of a conflict.
    pub input_id: Option<String>,
}

/// One entry of the official envelope. `type` stays a plain string so an
/// unsupported official event kind is reported by name instead of collapsing
/// into a serde enum rejection.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfficialEventBody {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    input: Option<Value>,
}

/// Approval result entry. The public id is opaque and is not parsed.
///
/// The official (`openai@7.60.0`) shape is:
///
/// ```json
/// {
///   "type": "agent.session.input.mcp_approval_request_result",
///   "request_id": "appr_...",
///   "response": { "type": "mcp_tool_call", "decision": "approve" }
/// }
/// ```
///
/// The top-level `decision` spelling is kept as a native-client extension.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfficialApprovalResultBody {
    #[serde(rename = "type")]
    kind: String,
    #[serde(
        rename = "request_id",
        alias = "requestId",
        alias = "approval_request_id"
    )]
    request_id: Option<Value>,
    #[serde(default)]
    response: Option<OfficialApprovalResponseBody>,
    #[serde(default)]
    decision: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfficialApprovalResponseBody {
    #[serde(rename = "type", default)]
    kind: Option<Value>,
    #[serde(default)]
    decision: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfficialInputMessageBody {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    content: Option<Value>,
}

/// Content blocks are read as a flat object so an unsupported block type can be
/// reported at its index before its fields are interpreted.
#[derive(Debug, Deserialize)]
struct OfficialContentBlockBody {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

pub fn resolve_event(
    logical_id: &LogicalId,
    body: SubmitEventBody,
    headers: &HeaderMap,
) -> Result<SubmitEvent, SwarmError> {
    let Some(events) = body.events.as_ref() else {
        return resolve_submission(logical_id, body, headers).map(SubmitEvent::Input);
    };
    let Some(items) = events.as_array() else {
        return Err(official_invalid(
            "events",
            "events must be an array containing exactly one event",
        ));
    };
    let approval = items.len() == 1
        && items[0].get("type").and_then(Value::as_str) == Some(OFFICIAL_APPROVAL_RESULT_EVENT);
    if !approval {
        return resolve_official_envelope(logical_id, events, &body, headers)
            .map(SubmitEvent::Input);
    }
    if let Some(field) = native_field(&body) {
        return Err(official_invalid(
            field,
            "`events` cannot be combined with native submission fields",
        ));
    }
    let entry: OfficialApprovalResultBody = serde_json::from_value(items[0].clone())
        .map_err(|error| approval_shape_error(&items[0], error))?;
    if entry.kind != OFFICIAL_APPROVAL_RESULT_EVENT {
        return Err(official_invalid(
            "events[0].type",
            "only one approval result event is supported",
        ));
    }
    let request_id = entry
        .request_id
        .as_ref()
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            official_invalid(
                "events[0].request_id",
                "the approval result must name the pending `request_id`",
            )
        })?
        .to_owned();
    let decision = match entry.response {
        Some(response) => {
            // `response.type` is the official discriminant for an MCP tool
            // call. Accepting another value would answer a different action
            // kind that this gateway never projected.
            if response.kind.as_ref().and_then(Value::as_str) != Some(crate::domain::MCP_TOOL_CALL)
            {
                return Err(official_invalid(
                    "events[0].response.type",
                    "`response.type` must be `mcp_tool_call`",
                ));
            }
            match (response.decision.as_ref(), entry.decision.as_ref()) {
                (Some(nested), Some(top)) if nested != top => Err(official_invalid(
                    "events[0].decision",
                    "top-level `decision` conflicts with `response.decision`",
                )),
                (Some(nested), _) => approval_decision(nested, "events[0].response.decision"),
                (None, Some(top)) => approval_decision(top, "events[0].decision"),
                (None, None) => Err(official_invalid(
                    "events[0].response.decision",
                    "the approval result must carry `response.decision`: approve, deny or cancel",
                )),
            }?
        }
        None => {
            let value = entry.decision.as_ref().ok_or_else(|| {
                official_invalid(
                    "events[0].response",
                    "the approval result must carry `response` with `type` and `decision`",
                )
            })?;
            approval_decision(value, "events[0].decision")?
        }
    };
    let input_id = resolve_input_id(logical_id, headers)?;
    Ok(SubmitEvent::Approval(ApprovalAnswer {
        request_id,
        decision,
        input_id,
    }))
}

pub fn resolve_submission(
    logical_id: &LogicalId,
    body: SubmitEventBody,
    headers: &HeaderMap,
) -> Result<InputSubmission, SwarmError> {
    if let Some(events) = body.events.as_ref() {
        return resolve_official_envelope(logical_id, events, &body, headers);
    }
    let kind = match body.kind.as_deref() {
        None | Some("user") => InputKind::User,
        Some("control") => InputKind::Control,
        Some(other) => {
            return Err(
                SwarmError::invalid_input("kind must be `user` or `control`")
                    .with_details(json!({ "field": "kind", "received": other })),
            );
        }
    };
    let mode = match body.mode.as_deref() {
        None | Some("turn") => InputMode::Turn,
        Some("steer") => InputMode::Steer,
        Some(other) => {
            return Err(SwarmError::invalid_input("mode must be `turn` or `steer`")
                .with_details(json!({ "field": "mode", "received": other })));
        }
    };

    if body
        .input_id
        .as_deref()
        .is_some_and(|id| Uuid::parse_str(id).is_err())
    {
        return Err(SwarmError::invalid_input("inputId must be a UUID"));
    }
    let header_id = resolve_input_id(logical_id, headers)?;
    let input_id = match (body.input_id.as_deref(), header_id.as_deref()) {
        (Some(body_id), Some(header_id)) if body_id != header_id => {
            return Err(SwarmError::invalid_input(
                "inputId and Idempotency-Key disagree",
            ));
        }
        (Some(body_id), _) => body_id.to_owned(),
        (None, Some(header_id)) => header_id.to_owned(),
        (None, None) => {
            return Err(SwarmError::invalid_input(
                "inputId is required; the server does not generate idempotency keys",
            ));
        }
    };
    if let Some(text) = &body.text {
        check_len("text", text, MAX_TEXT_BYTES)?;
    }
    let attachments = body.attachments.unwrap_or_default();
    for block in &attachments {
        check_len("attachments", block.as_text(), MAX_TEXT_BYTES)?;
    }
    if let Some(draft) = &body.original_draft {
        check_len("originalDraft", draft, MAX_TEXT_BYTES)?;
    }

    let submission = InputSubmission {
        input_id,
        kind,
        mode,
        text: body.text,
        attachments,
        plugin_selections: body.plugin_selections.unwrap_or_default(),
        original_draft: body.original_draft,
    };
    if submission.is_empty() {
        return Err(SwarmError::empty_input());
    }
    Ok(submission)
}

/// 解析单条官方 message 或 cancel；不支持的字段不会被静默丢弃。
fn resolve_official_envelope(
    logical_id: &LogicalId,
    events: &Value,
    body: &SubmitEventBody,
    headers: &HeaderMap,
) -> Result<InputSubmission, SwarmError> {
    if let Some(field) = native_field(body) {
        return Err(official_invalid(
            field,
            "`events` cannot be combined with native submission fields",
        ));
    }
    let Some(items) = events.as_array() else {
        return Err(official_invalid(
            "events",
            "events must be an array containing exactly one event",
        ));
    };
    if items.len() != 1 {
        return Err(official_invalid(
            "events",
            "only one event is supported; send a single event",
        ));
    }

    let event: OfficialEventBody = serde_json::from_value(items[0].clone())
        .map_err(|error| official_event_shape_error(&items[0], error))?;
    if event.kind == OFFICIAL_CANCEL_EVENT {
        if items[0].get("input").is_some() {
            return Err(official_invalid(
                "events[0].input",
                "the cancel event does not accept `input`",
            ));
        }
        return official_submission(logical_id, headers, InputKind::Control, "cancel".to_owned());
    }
    if event.kind != OFFICIAL_INPUT_EVENT {
        return Err(official_invalid(
            "events[0].type",
            "only `agent.session.input.message` and `agent.session.input.cancel` are supported by this path",
        ));
    }
    let Some(input) = event.input else {
        return Err(official_invalid(
            "events[0].input",
            "the message event must carry `input` messages",
        ));
    };
    let Some(messages) = input.as_array() else {
        return Err(official_invalid(
            "events[0].input",
            "input must be an array containing exactly one user message",
        ));
    };
    let text = resolve_official_input_text(messages, "events[0].input")?;
    check_len("text", &text, MAX_TEXT_BYTES)?;
    official_submission(logical_id, headers, InputKind::User, text)
}

pub(super) fn resolve_official_input_text(
    messages: &[Value],
    field: &str,
) -> Result<String, SwarmError> {
    let [message] = messages else {
        return Err(official_invalid(
            field,
            "exactly one user message is supported",
        ));
    };

    let message_path = format!("{field}[0]");
    let message: OfficialInputMessageBody =
        serde_json::from_value(message.clone()).map_err(|error| {
            official_invalid(
                &message_path,
                &format!("unsupported input message shape: {error}"),
            )
        })?;
    if let Some(kind) = message.kind.as_deref() {
        if kind != "message" {
            return Err(official_invalid(
                format!("{message_path}.type"),
                "only `message` input entries are supported",
            ));
        }
    }
    match message.role.as_deref() {
        Some("user") => {}
        Some(_) => {
            return Err(official_invalid(
                format!("{message_path}.role"),
                "only a `user` message is supported",
            ));
        }
        None => {
            return Err(official_invalid(
                format!("{message_path}.role"),
                "the input message must declare `role: \"user\"`",
            ));
        }
    }
    let Some(content) = message.content else {
        return Err(official_invalid(
            format!("{message_path}.content"),
            "the user message must carry `content`",
        ));
    };
    let Some(blocks) = content.as_array() else {
        return Err(official_invalid(
            format!("{message_path}.content"),
            "content must be an array of `input_text` blocks",
        ));
    };

    let mut texts = Vec::with_capacity(blocks.len());
    for (index, block) in blocks.iter().enumerate() {
        let path = format!("{message_path}.content[{index}]");
        let block: OfficialContentBlockBody =
            serde_json::from_value(block.clone()).map_err(|error| {
                official_invalid(
                    path.clone(),
                    &format!("unsupported content block shape: {error}"),
                )
            })?;
        let Some(kind) = block.kind.as_deref() else {
            return Err(official_invalid(
                format!("{path}.type"),
                "content block must declare `type`",
            ));
        };
        if kind != "input_text" {
            return Err(official_invalid(
                path,
                "only `input_text` content blocks are supported; images and other content types are not accepted",
            ));
        }
        if let Some(extra) = block.extra.keys().next() {
            return Err(official_invalid(
                format!("{path}.{extra}"),
                "this content field is not supported by `input_text`",
            ));
        }
        let Some(text) = block.text else {
            return Err(official_invalid(
                format!("{path}.text"),
                "`input_text` content must declare `text`",
            ));
        };
        texts.push(text);
    }

    Ok(texts.join("\n"))
}

fn official_submission(
    logical_id: &LogicalId,
    headers: &HeaderMap,
    kind: InputKind,
    text: String,
) -> Result<InputSubmission, SwarmError> {
    // 官方信封没有 body inputId；没有调用方提供的键时不保证重试幂等。
    let input_id =
        resolve_input_id(logical_id, headers)?.unwrap_or_else(|| Uuid::now_v7().to_string());
    let submission = InputSubmission {
        input_id,
        kind,
        mode: InputMode::Turn,
        text: Some(text),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    };
    if submission.is_empty() {
        return Err(SwarmError::empty_input());
    }
    Ok(submission)
}

fn native_field(body: &SubmitEventBody) -> Option<&'static str> {
    if body.input_id.is_some() {
        Some("inputId")
    } else if body.kind.is_some() {
        Some("kind")
    } else if body.mode.is_some() {
        Some("mode")
    } else if body.text.is_some() {
        Some("text")
    } else if body.attachments.is_some() {
        Some("attachments")
    } else if body.plugin_selections.is_some() {
        Some("pluginSelections")
    } else if body.original_draft.is_some() {
        Some("originalDraft")
    } else {
        None
    }
}

fn official_invalid(field: impl Into<String>, message: &str) -> SwarmError {
    SwarmError::invalid_input(message).with_details(json!({ "field": field.into() }))
}

/// `OfficialEventBody` keeps `deny_unknown_fields`; this maps its rejection to
/// the event path so an unsupported official field or a non-string `type` is
/// diagnosable instead of surfacing as a generic body error.
fn official_event_shape_error(value: &Value, error: serde_json::Error) -> SwarmError {
    let Some(object) = value.as_object() else {
        return official_invalid("events[0]", "each event must be an object");
    };
    if !object.get("type").is_some_and(Value::is_string) {
        return official_invalid("events[0].type", "event must declare a string `type`");
    }
    if let Some(extra) = object
        .keys()
        .find(|key| key.as_str() != "type" && key.as_str() != "input")
    {
        return official_invalid(
            format!("events[0].{extra}"),
            "this event field is not supported by the single-event compatibility path",
        );
    }
    official_invalid("events[0]", &format!("unsupported event shape: {error}"))
}

/// Map an approval-result deserialization failure to the exact offending field.
fn approval_shape_error(value: &Value, error: serde_json::Error) -> SwarmError {
    let Some(object) = value.as_object() else {
        return official_invalid("events[0]", "each event must be an object");
    };
    if !object.get("type").is_some_and(Value::is_string) {
        return official_invalid("events[0].type", "event must declare a string `type`");
    }
    if let Some(response) = object.get("response") {
        let Some(response) = response.as_object() else {
            return official_invalid("events[0].response", "`response` must be an object");
        };
        if let Some(extra) = response
            .keys()
            .find(|key| !matches!(key.as_str(), "type" | "decision"))
        {
            return official_invalid(
                format!("events[0].response.{extra}"),
                "this approval response field is not supported",
            );
        }
    }
    if let Some(extra) = object.keys().find(|key| {
        !matches!(
            key.as_str(),
            "type" | "request_id" | "requestId" | "approval_request_id" | "response" | "decision"
        )
    }) {
        return official_invalid(
            format!("events[0].{extra}"),
            "this approval result field is not supported",
        );
    }
    official_invalid(
        "events[0]",
        &format!("unsupported approval result shape: {error}"),
    )
}

/// Read one official `decision` string at its exact field path.
fn approval_decision(
    value: &Value,
    field: &str,
) -> Result<crate::domain::ApprovalDecision, SwarmError> {
    let decision = value
        .as_str()
        .ok_or_else(|| official_invalid(field, "`decision` must be a string"))?;
    crate::domain::ApprovalDecision::parse(decision)
        .ok_or_else(|| official_invalid(field, "decision must be `approve`, `deny` or `cancel`"))
}

/// Starting point of an SSE subscription.
///
/// No cursor at all means [`EventCursor::Tail`]: the official SDK subscribes
/// before it submits the input and reads only what happens next. An explicit
/// `afterSeq`/`after`/`Last-Event-ID` (including `0`) replays the backlog.
pub fn resolve_events_cursor(
    query: &EventsQuery,
    headers: &HeaderMap,
) -> Result<EventCursor, SwarmError> {
    let last_event_id = last_event_id(headers)?;
    Cursor::reconcile_events(query.after_seq, query.after, last_event_id)
}
