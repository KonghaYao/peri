//! ACP notification → Swarm item projection (`design §6.1`).
//!
//! This module is deliberately **pure**: it consumes the JSON wire shape of
//! `session/update` and `peri/agent_event` and
//! produces transport-neutral projections. It never imports `peri-acp`, so the
//! only module that owns the ACP dependency stays `actor/runtime.rs`.
//!
//! Ordering, persistence, and broadcast belong to [`super::reader::ItemLog`];
//! turn accumulation belongs to [`super::service`]. Projection only answers
//! "what did the host say".

use serde_json::{json, Value};

use crate::domain::{ItemKind, ItemSource, TokenSample, UsageSample};

pub const SESSION_UPDATE: &str = "session/update";
pub const AGENT_EVENT: &str = "peri/agent_event";

/// One append-only item derived from an ACP notification.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectedItem {
    pub kind: ItemKind,
    pub source: ItemSource,
    pub payload: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    Execution,
    Queued,
    Continuation,
}

/// Everything a session driver needs to know from one notification.
#[derive(Clone, Debug, PartialEq)]
pub enum Projected {
    Item(ProjectedItem),
    TurnStarted {
        request_id: String,
        generation: String,
        run_kind: RunKind,
    },
    QueueChanged {
        generation: String,
    },
    /// One host `usage_update`, normalized for the turn accumulator.
    Usage(UsageSample),
    TurnCompleted {
        request_id: String,
        stop_reason: String,
        pending_continuation: bool,
    },
    ExecutionFailed {
        message: String,
    },
}

/// Project one host notification. Unknown methods and replay notifications
/// produce no output instead of an error, so a newer host cannot break an older
/// gateway connection.
#[must_use]
pub fn project(method: &str, params: &Value) -> Vec<Projected> {
    match method {
        SESSION_UPDATE => project_session_update(params),
        AGENT_EVENT => project_agent_event(params),
        _ => Vec::new(),
    }
}

fn project_session_update(params: &Value) -> Vec<Projected> {
    // `session/resume` replays persisted history through the same notification
    // channel. `swarm_items` is the single replayable record (`design §6.1`);
    // projecting replayed updates would duplicate every historical item after a
    // reconnect, so replay frames are ignored here.
    //
    // The host stamps `periReplay` on the *update* `_meta`
    // (`ContentChunk._meta`, `dispatch/session_replay.rs`); the params-level
    // check stays for hosts that mark the notification instead.
    if is_replay(params) || params.get("update").is_some_and(is_replay) {
        return Vec::new();
    }
    let Some(update) = params.get("update") else {
        return Vec::new();
    };
    let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
        return Vec::new();
    };
    let source = source_from_meta(params);

    match kind {
        "state_update" if source == ItemSource::root() => {
            project_state(params, update).into_iter().collect()
        }
        "agent_message_chunk" | "agent_thought_chunk" => {
            let Some(text) = update
                .get("content")
                .and_then(|content| content.get("text"))
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            else {
                return Vec::new();
            };
            let Some(message_id) = update.get("messageId").and_then(Value::as_str) else {
                return Vec::new();
            };
            vec![Projected::Item(ProjectedItem {
                kind: if kind == "agent_message_chunk" {
                    ItemKind::Message
                } else {
                    ItemKind::Thought
                },
                source,
                payload: json!({ "messageId": message_id, "text": text }),
            })]
        }
        "tool_call_update"
            if update["title"].is_string()
                && !matches!(update["status"].as_str(), Some("completed" | "failed")) =>
        {
            let Some(tool_call_id) = update.get("toolCallId").and_then(Value::as_str) else {
                return Vec::new();
            };
            let mut payload = json!({
                "toolCallId": tool_call_id,
                "title": update.get("title").cloned().unwrap_or(Value::Null),
                "status": update.get("status").cloned().unwrap_or(Value::Null),
            });
            // `design §6.1`: exactly one of `input`/`body` describes the call.
            if let Some(input) = update.get("rawInput").filter(|value| !value.is_null()) {
                payload["input"] = input.clone();
            } else if let Some(body) = update.get("content").filter(|value| !value.is_null()) {
                payload["body"] = body.clone();
            }
            if let Some(origin) = update
                .get("_meta")
                .and_then(|meta| meta.get("peri"))
                .and_then(|peri| peri.get("originMessageId"))
            {
                payload["originMessageId"] = origin.clone();
            }
            vec![Projected::Item(ProjectedItem {
                kind: ItemKind::ToolCall,
                source,
                payload,
            })]
        }
        "tool_call_update" => {
            let Some(tool_call_id) = update.get("toolCallId").and_then(Value::as_str) else {
                return Vec::new();
            };
            let terminal = update
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|status| status == "completed" || status == "failed");
            let mut payload = json!({
                "toolCallId": tool_call_id,
                "status": update.get("status").cloned().unwrap_or(Value::Null),
            });
            if let Some(title) = update.get("title").filter(|value| !value.is_null()) {
                payload["title"] = title.clone();
            }
            if let Some(output) = update.get("rawOutput").filter(|value| !value.is_null()) {
                payload["output"] = output.clone();
            }
            vec![Projected::Item(ProjectedItem {
                kind: if terminal || payload.get("output").is_some() {
                    ItemKind::ToolResult
                } else {
                    ItemKind::ToolUpdate
                },
                source,
                payload,
            })]
        }
        // Token usage is accumulated into the open turn instead of becoming a
        // transcript item. Replayed updates were already filtered above, so a
        // reconnect cannot double-count a turn.
        "usage_update" => usage_sample(update)
            .map(|sample| vec![Projected::Usage(sample)])
            .unwrap_or_default(),
        // The gateway persists the user message at acceptance, so the host's
        // `user_message_chunk` echo would duplicate it. Command/config updates
        // are not transcript items (`design §6.1` mapping table).
        "user_message_chunk"
        | "plan_update"
        | "available_commands_update"
        | "config_option_update"
        | "session_info_update" => Vec::new(),
        _ => Vec::new(),
    }
}

/// Normalize one `usage_update`.
///
/// The standard fields are `used`/`size` (context occupancy); the token
/// breakdown only travels when the `token_stats` capability was negotiated
/// (`peri-acp/src/event/mapper.rs`). `inputTokens` is the provider's whole
/// prompt, so the cache buckets are removed from it before it becomes the
/// gateway's `input_tokens` — the same rule the TUI print path uses.
///
/// A host that negotiated `peri.usageCoverage` sends an explicit call receipt
/// (`tokensReported=false`) when the provider reported no usage. Its
/// `used`/`size` are ACP placeholders, not measurements: they are dropped and
/// the sample keeps only `call_observed` plus model/request id, so the call
/// still counts while the absence of tokens stays visible.
///
/// A malformed update with neither context nor tokens nor a call marker
/// produces no event; the gateway never fabricates counters.
fn usage_sample(update: &Value) -> Option<UsageSample> {
    let meta = update.get("_meta");
    let model = meta
        .and_then(|meta| meta.get("model"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let request_id = meta
        .and_then(|meta| meta.get("requestId"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let stop_reason = meta
        .and_then(|meta| meta.get("stopReason"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let tokens_reported = meta
        .and_then(|meta| meta.get("tokensReported"))
        .and_then(Value::as_bool);
    let tokens = meta.and_then(token_sample);

    // 调用收据：host 证明调用发生过，但没有 token 数值（`used`/`size` 是占位）。
    if tokens_reported == Some(false) {
        return Some(UsageSample {
            context_used: None,
            context_size: None,
            tokens: None,
            call_observed: true,
            model,
            request_id,
            stop_reason,
        });
    }

    let call_observed = tokens.is_some() || tokens_reported == Some(true);
    let sample = UsageSample {
        context_used: update.get("used").and_then(Value::as_u64),
        context_size: update.get("size").and_then(Value::as_u64),
        tokens,
        call_observed,
        model,
        request_id,
        stop_reason,
    };
    (sample.context_used.is_some() || sample.tokens.is_some() || sample.call_observed)
        .then_some(sample)
}

fn token_sample(meta: &Value) -> Option<TokenSample> {
    let input = meta.get("inputTokens").and_then(Value::as_u64)?;
    let output = meta.get("outputTokens").and_then(Value::as_u64)?;
    // cache 键缺失 = provider 未提供；显式 0 = 明确零命中。二者不得折叠。
    let cache_read = meta.get("cacheReadTokens").and_then(Value::as_u64);
    let cache_creation = meta.get("cacheCreationTokens").and_then(Value::as_u64);
    Some(TokenSample {
        input_tokens: input
            .saturating_sub(cache_read.unwrap_or(0))
            .saturating_sub(cache_creation.unwrap_or(0)),
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
    })
}

fn project_agent_event(params: &Value) -> Vec<Projected> {
    let event = &params["event"];
    let Some(event_type) = event.get("type").and_then(Value::as_str) else {
        return Vec::new();
    };
    let value = &event["value"];

    match event_type {
        "user_input_queue_changed" => value
            .get("snapshot")
            .and_then(|snapshot| snapshot.get("generation"))
            .and_then(Value::as_str)
            .map(|generation| {
                vec![Projected::QueueChanged {
                    generation: generation.to_owned(),
                }]
            })
            .unwrap_or_default(),
        "agent_execution_failed" => value
            .get("message")
            .and_then(Value::as_str)
            .map(|message| {
                vec![Projected::ExecutionFailed {
                    message: message.to_owned(),
                }]
            })
            .unwrap_or_default(),
        // A child agent completing is not the root turn completing. It is
        // projected as a receipt owned by `child:<instanceId>` so clients can
        // fold child output separately from the root turn lifecycle.
        "subagent_stopped" => {
            child_receipt(value.get("instance_id").and_then(Value::as_str), event)
        }
        "background_task_completed" => {
            child_receipt(value.get("child_thread_id").and_then(Value::as_str), event)
        }
        "user_input_delivered" => vec![Projected::Item(ProjectedItem {
            kind: ItemKind::Receipt,
            source: ItemSource::root(),
            payload: json!({ "event": event, "_raw": true }),
        })],
        // `state_snapshot` / `step_committed` carry whole transcripts; they are
        // not transcript items and would duplicate persisted messages. Other
        // TUI-only events have no Swarm item contract yet.
        _ => Vec::new(),
    }
}

fn child_receipt(instance_id: Option<&str>, event: &Value) -> Vec<Projected> {
    let Some(instance_id) = instance_id.filter(|id| !id.is_empty()) else {
        return Vec::new();
    };
    vec![Projected::Item(ProjectedItem {
        kind: ItemKind::Receipt,
        source: ItemSource {
            agent_id: format!("child:{instance_id}"),
            task_id: None,
        },
        payload: json!({ "event": event, "_raw": true }),
    })]
}

fn project_state(params: &Value, update: &Value) -> Option<Projected> {
    let meta = &params["_meta"];
    let request_id = meta["peri.requestId"]
        .as_str()
        .filter(|id| !id.is_empty())?
        .to_owned();
    match update["state"].as_str()? {
        // A bare running update resumes an interaction. Only an explicit run
        // identity can claim a queued input or establish a generation.
        "running" => Some(Projected::TurnStarted {
            request_id,
            generation: meta["peri.generation"]
                .as_str()
                .filter(|id| !id.is_empty())?
                .to_owned(),
            run_kind: match meta["peri.runKind"].as_str()? {
                "queued" => RunKind::Queued,
                "execution" => RunKind::Execution,
                "continuation" => RunKind::Continuation,
                _ => return None,
            },
        }),
        "idle" => {
            let stop_reason = update["stopReason"]
                .as_str()
                .filter(|reason| !reason.is_empty())?
                .to_owned();
            let pending_continuation = meta["peri.pendingContinuation"].as_bool().unwrap_or_else(|| {
                tracing::warn!(%request_id, "ACP Attempt idle has no boolean pendingContinuation");
                false
            });
            Some(Projected::TurnCompleted {
                request_id,
                stop_reason,
                pending_continuation,
            })
        }
        _ => None,
    }
}

/// Only live idle transitions carrying an outcome can complete a root run.
/// The runtime also verifies session ownership before ingesting the frame.
pub(super) fn is_idle_terminal(params: &Value) -> bool {
    let update = &params["update"];
    update["sessionUpdate"] == "state_update"
        && update["state"] == "idle"
        && update["stopReason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty())
        && !is_replay(params)
        && !is_replay(update)
        && source_from_meta(params) == ItemSource::root()
}

/// `_meta.periReplay == true` on a notification or on its update payload.
fn is_replay(value: &Value) -> bool {
    value
        .get("_meta")
        .and_then(|meta| meta.get("periReplay"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn source_from_meta(params: &Value) -> ItemSource {
    match params
        .get("_meta")
        .and_then(|meta| meta.get("peri"))
        .and_then(|peri| peri.get("sourceAgentId"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        Some(child) => ItemSource {
            agent_id: format!("child:{child}"),
            task_id: None,
        },
        None => ItemSource::root(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(value: Value) -> Value {
        json!({ "sessionId": "s1", "update": value })
    }

    #[test]
    fn message_chunks_share_the_message_id_but_get_distinct_payloads() {
        let first = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "msg-1",
                "content": { "type": "text", "text": "hel" },
            })),
        );
        let second = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "msg-1",
                "content": { "type": "text", "text": "lo" },
            })),
        );
        let Projected::Item(first) = &first[0] else {
            panic!("message chunk must project to an item");
        };
        let Projected::Item(second) = &second[0] else {
            panic!("message chunk must project to an item");
        };
        assert_eq!(first.kind, ItemKind::Message);
        assert_eq!(first.payload["messageId"], "msg-1");
        assert_eq!(first.payload["text"], "hel");
        assert_eq!(second.payload["messageId"], "msg-1");
        assert_eq!(second.payload["text"], "lo");
        assert_eq!(first.source, ItemSource::root());
    }

    #[test]
    fn child_source_is_taken_from_meta() {
        let projected = project(
            SESSION_UPDATE,
            &json!({
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": "msg-2",
                    "content": { "type": "text", "text": "child" },
                },
                "_meta": { "peri": { "sourceAgentId": "agent-child" } },
            }),
        );
        let Projected::Item(item) = &projected[0] else {
            panic!("expected item");
        };
        assert_eq!(item.source.agent_id, "child:agent-child");
    }

    #[test]
    fn replay_notifications_are_ignored() {
        let projected = project(
            SESSION_UPDATE,
            &json!({
                "sessionId": "s1",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "text": "x" } },
                "_meta": { "periReplay": true },
            }),
        );
        assert!(projected.is_empty());
    }

    #[test]
    fn update_level_replay_marker_is_ignored() {
        // The host stamps replayed chunks on the update payload, not on the
        // notification params (`dispatch/session_replay.rs::replay_meta`).
        let projected = project(
            SESSION_UPDATE,
            &json!({
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": "msg-1",
                    "content": { "text": "old" },
                    "_meta": { "periReplay": true, "periLoadGeneration": "gen-1" },
                },
            }),
        );
        assert!(projected.is_empty());
    }

    #[test]
    fn usage_update_normalizes_cache_out_of_input_tokens() {
        let projected = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "usage_update",
                "used": 950,
                "size": 200_000,
                "_meta": {
                    "inputTokens": 100,
                    "outputTokens": 7,
                    "cacheReadTokens": 60,
                    "cacheCreationTokens": 10,
                    "requestId": "req-usage-1",
                    "model": "claude-test",
                    "stopReason": "tool_use",
                },
            })),
        );
        let [Projected::Usage(sample)] = projected.as_slice() else {
            panic!("usage_update must project to Projected::Usage: {projected:?}");
        };
        assert_eq!(sample.context_used, Some(950));
        assert_eq!(sample.context_size, Some(200_000));
        let tokens = sample.tokens.as_ref().expect("token meta");
        assert_eq!(
            tokens.input_tokens, 30,
            "inputTokens contains the cache buckets"
        );
        assert_eq!(tokens.output_tokens, 7);
        assert_eq!(tokens.cache_read_tokens, Some(60));
        assert_eq!(tokens.cache_creation_tokens, Some(10));
        assert_eq!(tokens.total(), 107);
        assert!(sample.call_observed, "a token sample proves the call");
        assert_eq!(sample.model.as_deref(), Some("claude-test"));
        assert_eq!(sample.request_id.as_deref(), Some("req-usage-1"));
        assert_eq!(sample.stop_reason.as_deref(), Some("tool_use"));
    }

    #[test]
    fn usage_update_cache_absent_is_not_an_explicit_zero() {
        let projected = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "usage_update",
                "used": 500,
                "size": 200_000,
                "_meta": { "inputTokens": 100, "outputTokens": 7, "model": "m" },
            })),
        );
        let [Projected::Usage(sample)] = projected.as_slice() else {
            panic!("usage_update must project to Projected::Usage: {projected:?}");
        };
        let tokens = sample.tokens.as_ref().expect("token meta");
        assert_eq!(tokens.cache_read_tokens, None, "missing stays missing");
        assert_eq!(tokens.cache_creation_tokens, None);
        assert_eq!(tokens.input_tokens, 100);
        assert_eq!(tokens.total(), 107, "missing cache adds nothing to the sum");
    }

    #[test]
    fn usage_update_explicit_zero_cache_stays_some_zero() {
        let projected = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "usage_update",
                "used": 500,
                "size": 200_000,
                "_meta": {
                    "inputTokens": 100,
                    "outputTokens": 7,
                    "cacheReadTokens": 0,
                    "cacheCreationTokens": 0,
                },
            })),
        );
        let [Projected::Usage(sample)] = projected.as_slice() else {
            panic!("usage_update must project to Projected::Usage: {projected:?}");
        };
        let tokens = sample.tokens.as_ref().expect("token meta");
        assert_eq!(tokens.cache_read_tokens, Some(0));
        assert_eq!(tokens.cache_creation_tokens, Some(0));
    }

    #[test]
    fn a_call_receipt_counts_the_call_without_inventing_numbers() {
        // host 协商了 usageCoverage 后，无 usage 的调用发 `tokensReported=false`；
        // used/size 是 ACP 占位，必须丢弃，不能当成 0 上下文或 0 token。
        let projected = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "usage_update",
                "used": 0,
                "size": 200_000,
                "_meta": {
                    "tokensReported": false,
                    "model": "claude-test",
                    "requestId": "req-receipt",
                },
            })),
        );
        let [Projected::Usage(sample)] = projected.as_slice() else {
            panic!("usage_update must project to Projected::Usage: {projected:?}");
        };
        assert!(sample.call_observed, "the receipt proves the call happened");
        assert!(sample.tokens.is_none(), "no token numbers were reported");
        assert_eq!(sample.context_used, None, "used is a placeholder here");
        assert_eq!(sample.context_size, None, "size is a placeholder here");
        assert_eq!(sample.model.as_deref(), Some("claude-test"));
        assert_eq!(sample.request_id.as_deref(), Some("req-receipt"));
    }

    #[test]
    fn usage_update_without_meta_keeps_only_context_occupancy() {
        let projected = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "usage_update",
                "used": 1200,
                "size": 200_000,
            })),
        );
        let [Projected::Usage(sample)] = projected.as_slice() else {
            panic!("usage_update must project to Projected::Usage: {projected:?}");
        };
        assert_eq!(sample.context_used, Some(1200));
        assert_eq!(sample.context_size, Some(200_000));
        assert!(
            sample.tokens.is_none(),
            "no token counters may be invented without `_meta`"
        );
        assert!(
            !sample.call_observed,
            "a legacy context-only update is not attributable to a call"
        );
    }

    #[test]
    fn usage_update_saturates_a_small_input_against_the_cache_buckets() {
        let projected = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "usage_update",
                "used": 10,
                "size": 100,
                "_meta": {
                    "inputTokens": 5,
                    "outputTokens": 1,
                    "cacheReadTokens": 4,
                    "cacheCreationTokens": 4,
                },
            })),
        );
        let [Projected::Usage(sample)] = projected.as_slice() else {
            panic!("usage_update must project to Projected::Usage: {projected:?}");
        };
        assert_eq!(sample.tokens.as_ref().expect("token meta").input_tokens, 0);
    }

    #[test]
    fn replayed_usage_update_is_ignored() {
        // `session/resume` replays usage updates; counting them again would
        // double the turn's tokens after a reconnect.
        let projected = project(
            SESSION_UPDATE,
            &json!({
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 100,
                    "size": 200_000,
                    "_meta": { "periReplay": true, "inputTokens": 10, "outputTokens": 1 },
                },
            }),
        );
        assert!(projected.is_empty());
    }

    #[test]
    fn usage_update_without_any_fact_is_dropped() {
        assert!(project(
            SESSION_UPDATE,
            &update(json!({ "sessionUpdate": "usage_update" }))
        )
        .is_empty());
        assert!(project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "usage_update",
                "_meta": { "model": "claude-test" },
            }))
        )
        .is_empty());
    }

    #[test]
    fn tool_calls_keep_a_stable_tool_call_id() {
        let start = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "title": "Read",
                "status": "pending",
                "rawInput": { "path": "/tmp/a" },
            })),
        );
        let Projected::Item(start) = &start[0] else {
            panic!("expected item");
        };
        assert_eq!(start.kind, ItemKind::ToolCall);
        assert_eq!(start.payload["toolCallId"], "call-1");
        assert_eq!(start.payload["input"]["path"], "/tmp/a");
        assert!(start.payload.get("body").is_none());

        let done = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "completed",
                "rawOutput": "ok",
            })),
        );
        let Projected::Item(done) = &done[0] else {
            panic!("expected item");
        };
        assert_eq!(done.kind, ItemKind::ToolResult);
        assert_eq!(done.payload["toolCallId"], "call-1");
        assert_eq!(done.payload["output"], "ok");
    }

    #[test]
    fn tool_progress_is_a_tool_update() {
        let projected = project(
            SESSION_UPDATE,
            &update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "in_progress",
            })),
        );
        let Projected::Item(item) = &projected[0] else {
            panic!("expected item");
        };
        assert_eq!(item.kind, ItemKind::ToolUpdate);
    }

    #[test]
    fn running_state_with_run_identity_marks_execution_or_continuation() {
        let update = json!({"sessionUpdate":"state_update","state":"running"});
        for (kind, run_kind) in [
            ("execution", RunKind::Execution),
            ("queued", RunKind::Queued),
            ("continuation", RunKind::Continuation),
        ] {
            let projected = project(
                SESSION_UPDATE,
                &json!({
                    "sessionId": "s1", "update": update,
                    "_meta": {"peri.requestId":"req-1", "peri.generation":"gen-1", "peri.runKind":kind},
                }),
            );
            assert_eq!(
                projected,
                vec![Projected::TurnStarted {
                    request_id: "req-1".into(),
                    generation: "gen-1".into(),
                    run_kind,
                }]
            );
        }
        for meta in [
            json!({}),
            json!({"peri.requestId":"req-1", "peri.generation":"gen-1"}),
            json!({"peri.requestId":"req-1", "peri.runKind":"queued"}),
            json!({"peri.requestId":"req-1", "peri.generation":"gen-1", "peri.runKind":"queued", "periReplay":true}),
        ] {
            assert!(project(
                SESSION_UPDATE,
                &json!({"sessionId":"s1", "update": update, "_meta":meta})
            )
            .is_empty());
        }
    }

    #[test]
    fn child_completion_is_a_receipt_not_a_root_turn_end() {
        let event = json!({
            "type": "subagent_stopped",
            "value": {
                "agent_name": "explorer",
                "result": "done",
                "is_error": false,
                "instance_id": "child-1",
            },
        });
        let projected = project(AGENT_EVENT, &json!({ "sessionId": "s1", "event": event }));
        let Projected::Item(item) = &projected[0] else {
            panic!("expected item");
        };
        assert_eq!(item.kind, ItemKind::Receipt);
        assert_eq!(item.source.agent_id, "child:child-1");
        assert_eq!(item.payload["_raw"], true);
        assert!(projected
            .iter()
            .all(|event| !matches!(event, Projected::TurnCompleted { .. })));
    }

    #[test]
    fn idle_state_update_is_the_root_turn_terminal() {
        let projected = project(
            SESSION_UPDATE,
            &json!({
                "sessionId": "s1", "_meta": {"peri.requestId": "req-1"},
                "update": {"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"}
            }),
        );
        assert_eq!(
            projected,
            vec![Projected::TurnCompleted {
                request_id: "req-1".into(),
                stop_reason: "end_turn".into(),
                pending_continuation: false,
            }]
        );
    }

    #[test]
    fn idle_pending_continuation_is_read_from_outer_meta_boolean() {
        let update =
            json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"});
        let projected = project(
            SESSION_UPDATE,
            &json!({
                "sessionId": "s1", "update": update,
                "_meta": {"peri.requestId": "req-1", "peri.pendingContinuation": true},
            }),
        );
        assert_eq!(
            projected,
            vec![Projected::TurnCompleted {
                request_id: "req-1".into(),
                stop_reason: "end_turn".into(),
                pending_continuation: true,
            }]
        );
        for bad in [json!(null), json!("true"), json!(1), json!({})] {
            let meta = json!({"peri.requestId": "req-1", "peri.pendingContinuation": bad});
            assert_eq!(
                project(
                    SESSION_UPDATE,
                    &json!({"sessionId": "s1", "update": update, "_meta": meta}),
                ),
                vec![Projected::TurnCompleted {
                    request_id: "req-1".into(),
                    stop_reason: "end_turn".into(),
                    pending_continuation: false,
                }],
                "a missing/non-boolean pendingContinuation means false"
            );
        }
    }

    #[test]
    fn illegal_run_kind_is_dropped_instead_of_adopted() {
        for kind in ["cron", "recovery", "", "CONTINUATION"] {
            let projected = project(
                SESSION_UPDATE,
                &json!({
                    "sessionId": "s1",
                    "update": {"sessionUpdate": "state_update", "state": "running"},
                    "_meta": {"peri.requestId": "req-1", "peri.generation": "gen-1", "peri.runKind": kind},
                }),
            );
            assert!(
                projected.is_empty(),
                "illegal runKind {kind:?} must be dropped"
            );
        }
    }

    #[test]
    fn stale_uncorrelated_and_child_states_do_not_settle_a_root_turn() {
        let update =
            json!({"sessionUpdate":"state_update", "state":"idle", "stopReason":"cancelled"});
        for meta in [
            json!({}),
            json!({"peri.requestId":"req-1", "periReplay":true}),
            json!({"peri.requestId":"req-1", "peri":{"sourceAgentId":"child"}}),
        ] {
            assert!(project(SESSION_UPDATE, &json!({"_meta":meta, "update": update})).is_empty());
        }
    }

    #[test]
    fn malformed_frames_are_ignored() {
        assert!(project(AGENT_EVENT, &json!({ "event": "not-an-object" })).is_empty());

        assert!(project("session/update", &json!({})).is_empty());
        assert!(project("unknown/method", &json!({})).is_empty());
    }
}
