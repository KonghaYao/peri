use super::{
    IngestionEvent, LangfuseError, MemoryBudget, TelemetryEvent, TraceAttributeRegistry, TraceBody,
};
use crate::encoding::{measure_otlp, write_otlp};
use crate::types::SpanBody;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

fn span(budget: &Arc<MemoryBudget>, trace_id: &str) -> TelemetryEvent {
    let event = IngestionEvent::SpanCreate {
        id: "event-id".into(),
        timestamp: "2026-05-12T00:00:00Z".into(),
        body: SpanBody {
            id: Some("span-id".into()),
            trace_id: Some(trace_id.into()),
            session_id: Some("session".into()),
            ..Default::default()
        },
        metadata: None,
    };
    TelemetryEvent::try_new(event, None, None, budget).unwrap()
}

fn attributes(event: &TelemetryEvent) -> HashMap<String, Value> {
    let events = std::slice::from_ref(event);
    let mut bytes = Vec::new();
    write_otlp(events, &mut bytes).unwrap();
    assert_eq!(
        measure_otlp(events, bytes.len()).unwrap(),
        bytes.len() as u64
    );
    assert!(measure_otlp(events, bytes.len() - 1).is_err());
    let wire: Value = serde_json::from_slice(&bytes).unwrap();
    let span = &wire["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    let mut attrs = HashMap::new();
    for attr in span["attributes"].as_array().unwrap() {
        let key = attr["key"].as_str().unwrap().to_owned();
        assert!(
            attrs.insert(key, attr["value"].clone()).is_none(),
            "duplicate OTLP key"
        );
    }
    attrs
}

#[test]
fn projections_share_one_permit_and_survive_retirement_without_root_payloads() {
    let budget = MemoryBudget::try_new(8192).unwrap();
    let registry = TraceAttributeRegistry::new(Arc::clone(&budget));
    let trace = TraceBody {
        id: Some("source".into()),
        name: Some("private-name".into()),
        session_id: Some("session".into()),
        user_id: Some("private-user".into()),
        tags: Some(vec!["a,b".into(), "c".into()]),
        metadata: Some(json!({"nested": {"z":2, "a":1}})),
        input: Some(json!("input".repeat(8192))),
        output: Some(json!("output".repeat(8192))),
        ..Default::default()
    };
    registry.register(&trace).unwrap();
    let mut first = span(&budget, "source");
    let mut second = span(&budget, "source");
    let before = budget.used();
    registry.bind(&mut first);
    registry.bind(&mut second);
    assert!(Arc::ptr_eq(
        first.trace.as_ref().unwrap(),
        second.trace.as_ref().unwrap()
    ));
    assert_eq!(budget.used(), before);
    assert!(!format!("{registry:?} {first:?}").contains("private-"));
    let mut other = span(&budget, "other");
    registry.bind(&mut other);
    assert!(other.trace.is_none());
    registry.retire("source");
    let mut later = span(&budget, "source");
    registry.bind(&mut later);
    assert!(later.trace.is_none());

    let attrs = attributes(&first);
    assert_eq!(attrs["langfuse.trace.name"]["stringValue"], "private-name");
    assert_eq!(attrs["langfuse.session.id"]["stringValue"], "session");
    assert_eq!(attrs["langfuse.user.id"]["stringValue"], "private-user");
    assert_eq!(
        attrs["langfuse.trace.tags"]["arrayValue"]["values"],
        json!([{"stringValue":"a,b"},{"stringValue":"c"}])
    );
    assert_eq!(
        attrs["langfuse.trace.metadata.nested"]["stringValue"],
        r#"{"a":1,"z":2}"#
    );
    assert!(!attrs.contains_key("langfuse.trace.input"));
    assert!(!attrs.contains_key("langfuse.trace.output"));
    let attrs = attributes(&later);
    assert_eq!(attrs["langfuse.session.id"]["stringValue"], "session");
    assert!(!attrs.contains_key("langfuse.trace.name"));
    drop((first, second, other, later));
    assert_eq!(budget.used(), 0);
}

#[test]
fn rejected_projection_leaves_no_registration_or_budget_charge() {
    let budget = MemoryBudget::try_new(1024).unwrap();
    let registry = TraceAttributeRegistry::new(Arc::clone(&budget));
    let trace = TraceBody {
        id: Some("source".into()),
        metadata: Some(json!({"field":"private".repeat(1024)})),
        ..Default::default()
    };
    assert!(matches!(
        registry.register(&trace),
        Err(LangfuseError::MemoryBudgetExceeded { .. })
    ));
    assert_eq!(budget.used(), 0);
    let mut event = span(&budget, "source");
    registry.bind(&mut event);
    assert!(event.trace.is_none());
}

#[test]
fn registered_turn_roots_encode_duration_and_visible_content_once_per_namespace() {
    let budget = MemoryBudget::try_new(8192).unwrap();
    let registry = TraceAttributeRegistry::new(Arc::clone(&budget));
    let body = TraceBody {
        id: Some("turn".into()),
        input: Some(json!("question")),
        output: Some(json!({"reply":"yes"})),
        timestamp: Some("1970-01-01T00:00:00.125Z".into()),
        ..Default::default()
    };
    registry.register(&body).unwrap();
    let event = IngestionEvent::TraceCreate {
        id: "root".into(),
        timestamp: "1970-01-01T00:00:01Z".into(),
        body,
        metadata: None,
    };
    let mut root = TelemetryEvent::try_new(event, None, None, &budget).unwrap();
    assert!(!attributes(&root).contains_key("langfuse.observation.input"));
    registry.bind(&mut root);
    registry.retire("turn");
    let attrs = attributes(&root);
    for key in ["input", "output"] {
        assert_eq!(
            attrs[&format!("langfuse.trace.{key}")],
            attrs[&format!("langfuse.observation.{key}")]
        );
    }
    let mut bytes = Vec::new();
    write_otlp(&[root], &mut bytes).unwrap();
    let wire: Value = serde_json::from_slice(&bytes).unwrap();
    let span = &wire["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["startTimeUnixNano"], "125000000");
    assert_eq!(span["endTimeUnixNano"], "1000000000");
}

#[test]
fn encoded_parent_overflow_preserves_ids_when_raw_json_fits() {
    let budget = MemoryBudget::try_new(65536).unwrap();
    let registry = TraceAttributeRegistry::new(Arc::clone(&budget));
    let body = TraceBody {
        id: Some("turn".into()),
        name: Some("root".into()),
        input: Some(json!("x".repeat(2600))),
        ..Default::default()
    };
    registry.register(&body).unwrap();
    let raw = IngestionEvent::TraceCreate {
        id: "root".into(),
        timestamp: "1970-01-01T00:00:01Z".into(),
        body,
        metadata: None,
    };
    let limit = 4096;
    assert!(!raw.exceeds_raw_limit(limit));
    let mut root = TelemetryEvent::try_new(raw, None, None, &budget).unwrap();
    registry.bind(&mut root);
    let required = measure_otlp(std::slice::from_ref(&root), usize::MAX).unwrap() as usize;
    assert!(required > limit);
    root.omit_oversized_parent_content(required);
    assert!(attributes(&root).contains_key("langfuse.observation.input"));
    root.omit_oversized_parent_content(limit);
    assert!(measure_otlp(std::slice::from_ref(&root), limit).is_ok());
    let attrs = attributes(&root);
    assert_eq!(attrs["langfuse.trace.name"]["stringValue"], "root");
    assert!(!attrs.contains_key("langfuse.observation.input"));
    assert!(!attrs.contains_key("langfuse.trace.input"));
}

#[test]
fn oversized_result_clears_inherited_stage_content_without_exporting_partial_text() {
    let budget = MemoryBudget::try_new(65536).unwrap();
    let registry = TraceAttributeRegistry::new(Arc::clone(&budget));
    registry
        .register(&TraceBody {
            id: Some("turn".into()),
            ..Default::default()
        })
        .unwrap();
    let raw = IngestionEvent::EventCreate {
        id: "result".into(),
        timestamp: "1970-01-01T00:00:01Z".into(),
        body: crate::types::EventBody {
            name: Some(crate::types::EventBody::TRACE_RESULT.into()),
            id: Some("end".into()),
            trace_id: Some("turn".into()),
            parent_observation_id: Some("agent".into()),
            input: Some(json!("\n".repeat(1600))),
            output: Some(json!("answer")),
            ..Default::default()
        },
        metadata: None,
    };
    assert!(!raw.exceeds_raw_limit(4096));
    let mut result = TelemetryEvent::try_new(raw, None, None, &budget).unwrap();
    registry.bind(&mut result);
    assert!(measure_otlp(std::slice::from_ref(&result), 4096).is_err());
    result.omit_oversized_parent_content(4096);
    let attrs = attributes(&result);
    assert_eq!(attrs["langfuse.trace.input"]["stringValue"], "null");
    assert_eq!(attrs["langfuse.trace.output"]["stringValue"], "null");
}
