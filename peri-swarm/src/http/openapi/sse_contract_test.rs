//! Schema-matching contract tests for SSE frame union and raw fallback.

use std::collections::BTreeSet;

use serde_json::Value;

use super::spec;
use crate::http::openapi::sse_schemas::{
    known_event_names, FIXED_EVENT_NAMES, OFFICIAL_EVENT_NAMES,
};

fn spec_value() -> Value {
    serde_json::to_value(spec()).expect("OpenAPI document serializes to JSON")
}

mod schema_match {
    use serde_json::Value;

    pub fn matches(root: &Value, schema: &Value, instance: &Value) -> bool {
        let Value::Object(schema) = schema else {
            return schema.as_bool().unwrap_or(true);
        };
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let Some(target) = resolve(root, reference) else {
                return false;
            };
            if !matches(root, target, instance) {
                return false;
            }
        }
        if let Some(not) = schema.get("not") {
            if matches(root, not, instance) {
                return false;
            }
        }
        if let Some(one_of) = schema.get("oneOf").and_then(Value::as_array) {
            if one_of
                .iter()
                .filter(|branch| matches(root, branch, instance))
                .count()
                != 1
            {
                return false;
            }
        }
        if let Some(any_of) = schema.get("anyOf").and_then(Value::as_array) {
            if !any_of.iter().any(|branch| matches(root, branch, instance)) {
                return false;
            }
        }
        if let Some(all_of) = schema.get("allOf").and_then(Value::as_array) {
            if !all_of.iter().all(|branch| matches(root, branch, instance)) {
                return false;
            }
        }
        if let Some(values) = schema.get("enum").and_then(Value::as_array) {
            if !values.contains(instance) {
                return false;
            }
        }
        if let Some(types) = schema.get("type") {
            let types: Vec<&str> = match types {
                Value::String(value) => vec![value.as_str()],
                Value::Array(values) => values.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            if !types.is_empty() && !types.iter().any(|ty| matches_type(instance, ty)) {
                return false;
            }
        }
        if let Value::Object(object) = instance {
            if let Some(required) = schema.get("required").and_then(Value::as_array) {
                if required
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|key| !object.contains_key(key))
                {
                    return false;
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object);
            for (key, value) in object {
                if let Some(property) = properties.and_then(|props| props.get(key)) {
                    if !matches(root, property, value) {
                        return false;
                    }
                } else {
                    match schema.get("additionalProperties") {
                        Some(Value::Bool(false)) => return false,
                        Some(extra @ Value::Object(_)) if !matches(root, extra, value) => {
                            return false;
                        }
                        _ => {}
                    }
                }
            }
        }
        if let Value::Array(items) = instance {
            if let Some(item_schema) = schema.get("items") {
                if !items.iter().all(|item| matches(root, item_schema, item)) {
                    return false;
                }
            }
            if let Some(min) = schema.get("minItems").and_then(Value::as_u64) {
                if items.len() < min as usize {
                    return false;
                }
            }
        }
        if let Some(text) = instance.as_str() {
            if let Some(content_schema) = schema.get("contentSchema") {
                let Ok(parsed) = serde_json::from_str::<Value>(text) else {
                    return false;
                };
                if !matches(root, content_schema, &parsed) {
                    return false;
                }
            }
        }
        if let Some(number) = instance.as_i64() {
            if let Some(min) = schema.get("minimum").and_then(Value::as_i64) {
                if number < min {
                    return false;
                }
            }
        }
        true
    }

    fn matches_type(instance: &Value, ty: &str) -> bool {
        match ty {
            "null" => instance.is_null(),
            "string" => instance.is_string(),
            "boolean" => instance.is_boolean(),
            "integer" => instance.is_i64() || instance.is_u64(),
            "number" => instance.is_number(),
            "object" => instance.is_object(),
            "array" => instance.is_array(),
            _ => true,
        }
    }

    fn resolve<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
        let name = reference.strip_prefix("#/components/schemas/")?;
        root.get("components")?.get("schemas")?.get(name)
    }
}

fn frame_value(event: &str, data: &str, id: Option<&str>) -> Value {
    let mut frame = serde_json::Map::new();
    frame.insert("event".to_owned(), Value::String(event.to_owned()));
    frame.insert("data".to_owned(), Value::String(data.to_owned()));
    if let Some(id) = id {
        frame.insert("id".to_owned(), Value::String(id.to_owned()));
    }
    Value::Object(frame)
}

fn sample_session_view() -> crate::domain::SessionView {
    crate::domain::SessionView {
        id: "agent-01".to_owned(),
        object: "agent.session".to_owned(),
        logical_id: "agent-01".to_owned(),
        root_session_id: "root-1".to_owned(),
        cwd: "/tmp".to_owned(),
        state: crate::domain::SessionState::Idle,
        status: crate::domain::SessionStatus::Idle,
        turn: crate::domain::TurnView::default(),
        last_item_seq: 0,
        created_at: 100,
        last_active_at: 101,
        agent: crate::domain::SessionAgentResource::root(Some("model-a".to_owned()), None),
        environment: crate::domain::EnvironmentRef::none(),
        sandbox: None,
        required_actions: Vec::new(),
        vault_ids: Vec::new(),
        usage: None,
        spend_control: Default::default(),
        error: None,
        metadata: Default::default(),
        prompt_cache_options: None,
    }
}

fn official_event_samples() -> Vec<(&'static str, String)> {
    use crate::domain::{
        OfficialEvent, OfficialMessageItem, OfficialSession, OfficialTurn, TurnStatus,
    };
    let session = OfficialSession::new(
        "agent-01",
        crate::domain::SessionStatus::Idle,
        100,
        101,
        None,
        Some("model-a".to_owned()),
        None,
    );
    let turn = OfficialTurn::new("agent-01", "turn_1", TurnStatus::InProgress, 100, None);
    let completed = OfficialTurn::new("agent-01", "turn_1", TurnStatus::Completed, 100, Some(101));
    let failed = OfficialTurn::new("agent-01", "turn_1", TurnStatus::Failed, 100, Some(101))
        .with_error(Some("boom".to_owned()));
    let user = OfficialMessageItem::user("itim_input_1", "turn_1", "hello");
    let assistant = OfficialMessageItem::assistant("msg_1", "turn_1", "hello");
    let events = [
        OfficialEvent::session_created(session.clone()),
        OfficialEvent::session_in_progress("turn_1", session.clone()),
        OfficialEvent::turn_created("agent-01", "turn_1", turn.clone()),
        OfficialEvent::turn_in_progress("agent-01", "turn_1", turn.clone()),
        OfficialEvent::turn_item_added(1, "agent-01", "turn_1", user),
        OfficialEvent::turn_item_done(2, "agent-01", "turn_1", 0, assistant),
        OfficialEvent::turn_content_part_added("msg_1", "agent-01", "turn_1", 0, ""),
        OfficialEvent::turn_content_part_done(3, "agent-01", "turn_1", "msg_1", 0, "hello"),
        OfficialEvent::turn_output_text_delta_live("msg_1", 1, "agent-01", "turn_1", 0, "hel"),
        OfficialEvent::turn_output_text_done(4, "agent-01", "turn_1", "msg_1", 0, "hello"),
        OfficialEvent::turn_completed("agent-01", "turn_1", completed),
        OfficialEvent::turn_failed("agent-01", "turn_1", failed),
        OfficialEvent::requires_action(1, session.clone()),
        OfficialEvent::session_idle("turn_1", session.clone()),
        OfficialEvent::session_failed("turn_1", session),
        OfficialEvent::error("turn_1", "agent-01", "boom"),
    ];
    events
        .into_iter()
        .map(|event| {
            let name = event.event_type();
            (
                name,
                serde_json::to_string(&event).expect("serialize official event"),
            )
        })
        .collect()
}

#[test]
fn sse_open_union_accepts_raw_fallback_and_typed_samples() {
    use crate::domain::{
        CreateSessionResponse, ItemDelta, ItemKind, ItemSource, ItemView, TurnEvent,
    };

    let spec = spec_value();
    let schemas = &spec["components"]["schemas"];
    let typed_names = [
        "SseItemFrame",
        "SseTurnFrame",
        "SseGapFrame",
        "SseHeartbeatFrame",
        "SseSessionFrame",
        "SseOfficialFrame",
    ];
    let typed_matches = |frame: &Value| -> Vec<&'static str> {
        typed_names
            .into_iter()
            .filter(|name| schema_match::matches(&spec, &schemas[*name], frame))
            .collect()
    };
    let raw_matches = |frame: &Value| schema_match::matches(&spec, &schemas["SseRawFrame"], frame);

    let item_view = ItemView {
        id: "itim_1".to_owned(),
        seq: 1,
        item_id: "itim_1".to_owned(),
        kind: ItemKind::Message,
        source: ItemSource::root(),
        payload: serde_json::json!({"role": "assistant", "text": "hello"}),
        created_at: "2026-01-01T00:00:00.000000Z".to_owned(),
        truncated: false,
    };
    let item_delta = ItemDelta {
        id: "itim_1".to_owned(),
        item_id: "itim_1".to_owned(),
        kind: ItemKind::Message,
        source: ItemSource::root(),
        payload: serde_json::json!({"role": "assistant", "text": "hel", "delta": true}),
        created_at: "2026-01-01T00:00:00.000000Z".to_owned(),
    };
    let mut samples: Vec<(&str, Value, Option<&str>)> = Vec::new();
    samples.push((
        "item-persisted",
        frame_value(
            "item",
            &serde_json::to_string(&item_view).expect("item view"),
            Some("1"),
        ),
        Some("SseItemFrame"),
    ));
    samples.push((
        "item-delta",
        frame_value(
            "item",
            &serde_json::to_string(&item_delta).expect("item delta"),
            None,
        ),
        Some("SseItemFrame"),
    ));
    samples.push((
        "turn-started",
        frame_value(
            "turn",
            &serde_json::to_string(&TurnEvent::started("req-1", "turn_1")).expect("turn"),
            None,
        ),
        Some("SseTurnFrame"),
    ));
    samples.push((
        "turn-completed",
        frame_value(
            "turn",
            &serde_json::to_string(&TurnEvent::completed("req-1", "turn_1", "end_turn"))
                .expect("turn"),
            None,
        ),
        Some("SseTurnFrame"),
    ));
    samples.push((
        "turn-failed",
        frame_value(
            "turn",
            &serde_json::to_string(&TurnEvent::failed("req-1", "turn_1", 1, "boom")).expect("turn"),
            None,
        ),
        Some("SseTurnFrame"),
    ));
    samples.push((
        "gap",
        frame_value(
            "gap",
            &serde_json::json!({"fromSeq": 2, "toSeq": 3, "reason": "lag"}).to_string(),
            None,
        ),
        Some("SseGapFrame"),
    ));
    samples.push((
        "heartbeat",
        frame_value(
            "heartbeat",
            &serde_json::json!({"lastItemSeq": 5}).to_string(),
            None,
        ),
        Some("SseHeartbeatFrame"),
    ));
    samples.push((
        "session",
        frame_value(
            "session",
            &serde_json::to_string(&CreateSessionResponse::new(sample_session_view(), true))
                .expect("session"),
            None,
        ),
        Some("SseSessionFrame"),
    ));
    for (name, data) in official_event_samples() {
        samples.push((
            name,
            frame_value(name, &data, None),
            Some("SseOfficialFrame"),
        ));
    }
    samples.push((
        "official-obfuscated",
        frame_value(
            "agent.session.turn.output_text.delta",
            &serde_json::json!({
                "type": "agent.session.turn.output_text.delta",
                "event_id": "evt_1",
                "session_id": "agent-01",
                "turn_id": "turn_1",
                "item_id": "msg_1",
                "content_index": 0,
                "output_index": 0,
                "delta": "hello",
                "obfuscation": "padding"
            })
            .to_string(),
            None,
        ),
        Some("SseOfficialFrame"),
    ));
    // A real runtime raw frame: known event name `item`, invalid JSON, kept id.
    samples.push((
        "raw-item-not-json",
        frame_value("item", "not-json", Some("9")),
        None,
    ));
    samples.push((
        "raw-unknown-event",
        frame_value(
            "agent.session.future",
            "{\"type\":\"agent.session.future\"}",
            None,
        ),
        None,
    ));
    samples.push((
        "raw-without-id",
        frame_value("vendor.event", "not json", None),
        None,
    ));

    let mut covered_events = BTreeSet::new();
    for (name, frame, expected) in &samples {
        let typed = typed_matches(frame);
        assert!(
            schema_match::matches(&spec, &schemas["SseFrame"], frame),
            "{name}: SseFrame anyOf rejected {frame}"
        );
        assert!(raw_matches(frame), "{name}: raw fallback rejected {frame}");
        match expected {
            Some(expected) => {
                assert_eq!(
                    typed,
                    vec![*expected],
                    "{name}: legal typed sample must match exactly one typed branch"
                );
                covered_events.insert(frame["event"].as_str().expect("event"));
            }
            None => {
                assert!(
                    typed.is_empty(),
                    "{name}: raw fallback leaked into {typed:?}"
                );
            }
        }
    }

    let expected_events: BTreeSet<&str> = known_event_names().into_iter().collect();
    assert_eq!(covered_events, expected_events);
    assert_eq!(
        expected_events.len(),
        FIXED_EVENT_NAMES.len() + OFFICIAL_EVENT_NAMES.len()
    );
    assert_eq!(
        official_event_samples()
            .into_iter()
            .map(|(name, _)| name)
            .collect::<BTreeSet<_>>()
            .len(),
        16
    );

    // Persisted ItemView and live ItemDelta payloads stay mutually exclusive.
    let item_data = &schemas["SseItemFrame"]["properties"]["data"];
    let content_schema = &item_data["contentSchema"];
    for (name, payload, expected) in [
        (
            "item-persisted",
            serde_json::to_value(&item_view).expect("item"),
            "ItemView",
        ),
        (
            "item-delta",
            serde_json::to_value(&item_delta).expect("delta"),
            "ItemDelta",
        ),
    ] {
        let matches: Vec<&str> = ["ItemView", "ItemDelta"]
            .into_iter()
            .filter(|schema| schema_match::matches(&spec, &schemas[*schema], &payload))
            .collect();
        assert_eq!(matches, vec![expected], "{name}: payload oneOf");
        assert!(
            schema_match::matches(&spec, content_schema, &payload),
            "{name}: contentSchema oneOf rejected payload"
        );
    }
}

#[tokio::test]
async fn rendered_raw_item_frame_with_invalid_json_falls_back_to_raw_branch() {
    use std::sync::atomic::AtomicU64;
    use std::time::Duration;

    use axum::response::IntoResponse;
    use tokio::sync::broadcast;

    use crate::domain::{RawFrame, StreamEvent};
    use crate::http::request::StreamOptions;
    use crate::service::EventSubscription;

    let (sender, receiver) = broadcast::channel(4);
    let subscription =
        EventSubscription::new(Vec::new(), receiver, std::sync::Arc::new(AtomicU64::new(0)));
    let response = axum::response::Sse::new(crate::http::sse::event_stream(
        subscription,
        Duration::from_secs(60),
        Vec::new(),
        StreamOptions::new(None),
    ))
    .into_response();
    sender
        .send(StreamEvent::Raw(RawFrame {
            event: "item".to_owned(),
            id: Some(9),
            data: "not-json".to_owned(),
        }))
        .expect("send raw frame");
    drop(sender);

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let text = String::from_utf8_lossy(&body);
    let block = text.split("\n\n").next().expect("frame block").trim();
    let mut event = None;
    let mut data = None;
    let mut id = None;
    for line in block.lines() {
        if let Some(value) = line.strip_prefix("event: ") {
            event = Some(value);
        } else if let Some(value) = line.strip_prefix("data: ") {
            data = Some(value);
        } else if let Some(value) = line.strip_prefix("id: ") {
            id = Some(value);
        }
    }
    let frame = frame_value(event.expect("event"), data.expect("data"), id);
    assert_eq!(frame["event"], "item");
    assert_eq!(frame["id"], "9");
    assert_eq!(frame["data"], "not-json");

    let spec = spec_value();
    let schemas = &spec["components"]["schemas"];
    assert!(
        schema_match::matches(&spec, &schemas["SseRawFrame"], &frame),
        "raw fallback must accept the rendered frame"
    );
    assert!(
        !schema_match::matches(&spec, &schemas["SseItemFrame"], &frame),
        "typed item branch must reject invalid JSON"
    );
    assert!(
        schema_match::matches(&spec, &schemas["SseFrame"], &frame),
        "SseFrame anyOf must accept the raw fallback"
    );
}
