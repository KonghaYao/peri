//! `session/update` projection and foreground state publication.

use serde_json::{json, Value};

use super::state::Foreground;

/// Metadata updates that describe the session rather than live turn activity.
///
/// While a setup request is in flight (`Attach::Attaching`) the host may already
/// push these for the session being attached; parking them keeps the client from
/// losing the command table or config projection it would only learn about
/// post-attach. A resume flushes them before its reply, a new session after it
/// (the session id only becomes routable with that reply).
pub(super) fn is_attach_held(update: &Value) -> bool {
    matches!(
        update.get("sessionUpdate").and_then(Value::as_str),
        Some("available_commands_update" | "config_option_update" | "session_info_update")
    )
}

pub(super) fn remove_meta(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        object.remove("_meta");
    }
}

/// Preserve the complete notification (including both metadata locations) for
/// Peri clients. Generic clients only receive standard ACP fields. The pinned
/// draft requires a command discriminator absent in the Rust SDK's v2 type.
pub(super) fn project(mut params: Value, reset: bool, extensions: bool) -> Vec<Value> {
    if !extensions {
        remove_meta(&mut params);
    }
    let Some(update) = params.get_mut("update") else {
        return Vec::new();
    };
    if !extensions {
        remove_meta(update);
    }
    match update["sessionUpdate"].as_str() {
        Some(kind @ ("agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk")) => {
            let Some(id) = update["messageId"].as_str() else {
                return Vec::new();
            };
            if reset {
                let mut boundary = json!({
                    "sessionUpdate": kind.trim_end_matches("_chunk"),
                    "messageId": id,
                    "content": []
                });
                if let Some(meta) = update.get("_meta") {
                    boundary["_meta"] = meta.clone();
                }
                let mut header = json!({"sessionId":params["sessionId"],"update":boundary});
                if let Some(meta) = params.get("_meta") {
                    header["_meta"] = meta.clone();
                }
                return vec![header, params];
            }
        }
        Some("plan_update") => {
            if !extensions {
                if let Some(entries) = update
                    .pointer_mut("/plan/entries")
                    .and_then(Value::as_array_mut)
                {
                    for entry in entries {
                        remove_meta(entry);
                    }
                }
            }
        }
        Some("available_commands_update") => {
            if let Some(commands) = update["availableCommands"].as_array_mut() {
                for command in commands {
                    if let Some(object) = command.as_object_mut() {
                        object.entry("type").or_insert_with(|| json!("command"));
                        if !extensions {
                            object.remove("_meta");
                            if let Some(input) = object.get_mut("input") {
                                remove_meta(input);
                            }
                        }
                    }
                }
            }
        }
        Some(
            "config_option_update"
            | "tool_call_update"
            | "session_info_update"
            | "usage_update"
            | "agent_message"
            | "user_message"
            | "agent_thought"
            | "tool_call_content_chunk"
            | "notice"
            | "compaction_update"
            | "compaction_summary_chunk"
            | "terminal_update"
            | "terminal_output_chunk",
        ) => {}
        _ => return Vec::new(),
    }
    vec![params]
}

/// Foreground state snapshot published as a `state_update`.
pub(super) fn state_notification(
    session_id: &str,
    foreground: Foreground,
    stop_reason: Option<&str>,
    pending_continuation: Option<bool>,
) -> Value {
    let mut payload = json!({"sessionId":session_id, "update":state(foreground, stop_reason)});
    if let Some(expected) = pending_continuation {
        crate::session::event_sink::set_pending_continuation(&mut payload, expected);
    }
    payload
}

pub(super) fn state(foreground: Foreground, stop_reason: Option<&str>) -> Value {
    let update = json!({
        "sessionUpdate": "state_update",
        "state": match foreground {
            Foreground::Idle => "idle",
            Foreground::Running => "running",
            Foreground::RequiresAction => "requires_action",
        }
    });
    if let Some(reason) = stop_reason {
        debug_assert!(foreground.is_idle());
        return crate::session::event_sink::idle_update(reason);
    }
    update
}

#[cfg(test)]
#[path = "updates_test.rs"]
mod tests;
