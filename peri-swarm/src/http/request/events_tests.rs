//! Native and Managed Agents inputs, approval results and retries.
use axum::http::{HeaderMap, HeaderValue};
use serde_json::json;

use super::SubmitEventBody;
use crate::domain::{
    ErrorCode, ErrorKind, InputKind, InputMode, InputSubmission, LogicalId, SwarmError,
};

fn session_id() -> LogicalId {
    LogicalId::parse("agent-01").expect("test session id")
}

fn resolve_submission(
    body: SubmitEventBody,
    headers: &HeaderMap,
) -> Result<InputSubmission, SwarmError> {
    super::resolve_submission(&session_id(), body, headers)
}

fn resolve_event(
    body: SubmitEventBody,
    headers: &HeaderMap,
) -> Result<super::SubmitEvent, SwarmError> {
    super::resolve_event(&session_id(), body, headers)
}

fn event_body(value: serde_json::Value) -> SubmitEventBody {
    serde_json::from_value(value).expect("event body")
}

fn idempotency_headers(key: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        "idempotency-key",
        HeaderValue::from_str(key).expect("idempotency header"),
    );
    headers
}

fn official_envelope(content: serde_json::Value) -> serde_json::Value {
    json!({
        "events": [{
            "type": "agent.session.input.message",
            "input": [{ "role": "user", "content": content }]
        }]
    })
}

fn field(error: &crate::domain::SwarmError) -> String {
    error.details()["field"]
        .as_str()
        .expect("field path")
        .to_owned()
}

#[test]
fn official_events_envelope_maps_to_one_user_turn() {
    let submission = resolve_submission(
        event_body(official_envelope(json!([
            { "type": "input_text", "text": "hello" },
            { "type": "input_text", "text": "world" }
        ]))),
        &HeaderMap::new(),
    )
    .expect("official envelope");

    assert_eq!(submission.kind, InputKind::User);
    assert_eq!(submission.mode, InputMode::Turn);
    assert_eq!(submission.text.as_deref(), Some("hello\nworld"));
    assert!(submission.attachments.is_empty());
    assert!(submission.plugin_selections.is_empty());
    assert!(submission.original_draft.is_none());
    let generated = uuid::Uuid::parse_str(&submission.input_id).expect("generated UUID");
    assert_eq!(
        generated.get_version_num(),
        7,
        "the no-key carve-out generates a UUIDv7"
    );
}

#[test]
fn official_events_envelope_reuses_the_idempotency_key() {
    let input_id = "0192F0C5-0000-7000-8000-0000000000C1";
    let submission = resolve_submission(
        event_body(official_envelope(json!([
            { "type": "input_text", "text": "via header" }
        ]))),
        &idempotency_headers(input_id),
    )
    .expect("official envelope with key");

    assert_eq!(submission.input_id, input_id);
    assert_eq!(submission.text.as_deref(), Some("via header"));
}

#[test]
fn official_events_envelope_derives_a_stable_id_for_an_opaque_key() {
    let headers = idempotency_headers("submit-hello");
    let envelope = official_envelope(json!([{ "type": "input_text", "text": "hello" }]));
    let first = resolve_submission(event_body(envelope.clone()), &headers).unwrap();
    let retry = resolve_submission(event_body(envelope), &headers).unwrap();
    assert_eq!(first.input_id, "4f126633-b225-54ae-83d3-25fcc0285b6e");
    assert_eq!(retry.input_id, first.input_id);
}

/// [回归测试] 兼容非 UUID header 后，原生 `inputId` 仍须通过原有 UUID 校验。
#[test]
fn official_events_accept_an_opaque_header_but_native_input_id_rejects_it() {
    let key = "not-a-uuid";
    let headers = idempotency_headers(key);
    let official = official_envelope(json!([{ "type": "input_text", "text": "hello" }]));
    let input = resolve_submission(event_body(official), &headers).expect("opaque header");
    assert_eq!(
        uuid::Uuid::parse_str(&input.input_id)
            .unwrap()
            .get_version_num(),
        5
    );
    assert_eq!(input.text.as_deref(), Some("hello"));

    let native = event_body(json!({"inputId": key, "text": "hello"}));
    let error = resolve_submission(native, &headers).expect_err("non-UUID body inputId");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(error.message(), "inputId must be a UUID");
}

#[test]
fn native_input_id_must_be_a_uuid_and_match_the_resolved_header_id() {
    let headers = idempotency_headers("submit-hello");
    let with_header_only =
        resolve_submission(event_body(json!({"text":"hello"})), &headers).unwrap();
    let id = &with_header_only.input_id;
    let body = event_body(json!({"inputId": id, "text":"hello"}));
    assert_eq!(
        resolve_submission(body, &headers).unwrap(),
        with_header_only
    );
    for (body_id, expected) in [
        (
            "0192f0c5-0000-7000-8000-0000000000c1",
            "inputId and Idempotency-Key disagree",
        ),
        ("submit-hello", "inputId must be a UUID"),
    ] {
        let error = resolve_submission(
            event_body(json!({"inputId":body_id,"text":"hello"})),
            &headers,
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BadRequest);
        assert_eq!(error.message(), expected);
        assert!(error.details().is_null());
    }
}

#[test]
fn empty_and_non_ascii_idempotency_headers_keep_the_existing_boundary() {
    let body = || event_body(json!({"text":"hello"}));
    let missing = resolve_submission(body(), &idempotency_headers("")).unwrap_err();
    assert!(missing.message().contains("inputId is required"));
    let mut headers = HeaderMap::new();
    headers.insert(
        "idempotency-key",
        HeaderValue::from_bytes(&[0xc3, 0xa9]).unwrap(),
    );
    let error = resolve_submission(body(), &headers).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::BadRequest);
    assert_eq!(error.message(), "Idempotency-Key must be ASCII");
}

#[test]
fn native_event_body_without_input_id_still_requires_one() {
    let error = resolve_submission(event_body(json!({ "text": "hello" })), &HeaderMap::new())
        .expect_err("native path must not generate inputId");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert!(error.message().contains("inputId is required"), "{error:?}");
}

#[test]
fn official_events_envelope_accepts_only_one_event() {
    let message_event = json!({
        "type": "agent.session.input.message",
        "input": [{ "role": "user", "content": [{ "type": "input_text", "text": "a" }] }]
    });

    let error = resolve_submission(
        event_body(json!({ "events": [message_event.clone(), message_event] })),
        &HeaderMap::new(),
    )
    .expect_err("multiple events");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events");
    assert!(error.message().contains("only one event"), "{error:?}");

    let error = resolve_submission(event_body(json!({ "events": [] })), &HeaderMap::new())
        .expect_err("empty events");
    assert_eq!(field(&error), "events");
}

#[test]
fn official_events_envelope_accepts_only_one_user_message() {
    let error = resolve_submission(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.message",
                "input": [
                    { "role": "user", "content": [{ "type": "input_text", "text": "a" }] },
                    { "role": "user", "content": [{ "type": "input_text", "text": "b" }] }
                ]
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("multiple messages");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].input");

    let error = resolve_submission(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.message",
                "input": []
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("empty messages");
    assert_eq!(field(&error), "events[0].input");
}

#[test]
fn official_events_envelope_rejects_image_content_at_its_index() {
    let error = resolve_submission(
        event_body(official_envelope(json!([
            { "type": "input_text", "text": "before" },
            { "type": "input_image", "image_url": "https://example.invalid/x.png" }
        ]))),
        &HeaderMap::new(),
    )
    .expect_err("input_image is unsupported");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].input[0].content[1]");
    assert!(error.message().contains("input_text"), "{error:?}");
}

#[test]
fn official_events_envelope_rejects_unknown_event_types_by_name() {
    for kind in [
        "agent.session.input.tool_result",
        "agent.session.input.computer_use_approval_request_result",
        "mcp_approval_request_result",
        "agent.session.input.unknown",
    ] {
        let error = resolve_submission(
            event_body(json!({ "events": [{ "type": kind }] })),
            &HeaderMap::new(),
        )
        .expect_err("unsupported event type");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{kind}");
        assert_eq!(field(&error), "events[0].type", "{kind}");
        assert!(error.message().contains("agent.session.input.message"));
    }
}

#[test]
fn official_cancel_resolves_to_control_without_a_user_input() {
    for (key, resolved) in [
        (None, None),
        (
            Some("0192f0c5-0000-7000-8000-0000000000c1"),
            Some("0192f0c5-0000-7000-8000-0000000000c1"),
        ),
        (
            Some("submit-hello"),
            Some("4f126633-b225-54ae-83d3-25fcc0285b6e"),
        ),
    ] {
        let headers = key.map(idempotency_headers).unwrap_or_default();
        let event = resolve_event(
            event_body(json!({"events": [{"type":"agent.session.input.cancel"}]})),
            &headers,
        )
        .expect("cancel");
        let super::SubmitEvent::Input(input) = event else {
            panic!("expected control input")
        };
        assert_eq!(input.kind, InputKind::Control);
        assert_eq!(input.mode, InputMode::Turn);
        assert_eq!(input.text.as_deref(), Some("cancel"));
        assert!(
            input.attachments.is_empty()
                && input.plugin_selections.is_empty()
                && input.original_draft.is_none()
        );
        if let Some(expected) = resolved {
            assert_eq!(input.input_id, expected);
        } else {
            assert_eq!(
                uuid::Uuid::parse_str(&input.input_id)
                    .unwrap()
                    .get_version_num(),
                7
            );
        }
    }
}

#[test]
fn official_cancel_rejects_input_fields_mixed_shapes_and_batches() {
    let cancel = "agent.session.input.cancel";
    for (body, expected) in [
        (
            json!({"events": [{"type": cancel, "input": []}]}),
            "events[0].input",
        ),
        (
            json!({"events": [{"type": cancel, "input": null}]}),
            "events[0].input",
        ),
        (
            json!({"events": [{"type": cancel, "reason": "stop"}]}),
            "events[0].reason",
        ),
        (
            json!({"events": [{"type": cancel}, {"type":"agent.session.input.message"}]}),
            "events",
        ),
        (
            json!({"events": [{"type": cancel}], "kind":"control"}),
            "kind",
        ),
    ] {
        let error =
            resolve_event(event_body(body), &HeaderMap::new()).expect_err("malformed cancel");
        assert_eq!(error.kind(), ErrorKind::BadRequest);
        assert_eq!(error.code(), ErrorCode::InvalidInput);
        assert_eq!(field(&error), expected);
    }
}

#[test]
fn official_events_envelope_rejects_unknown_event_fields() {
    let error = resolve_submission(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.message",
                "input": [],
                "unexpected": true
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("unsupported event field");

    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].unexpected");
}

#[test]
fn official_events_envelope_cannot_be_mixed_with_native_fields() {
    let envelope = official_envelope(json!([{ "type": "input_text", "text": "hello" }]));
    for (native, expected) in [
        (
            json!({ "inputId": uuid::Uuid::now_v7().to_string() }),
            "inputId",
        ),
        (json!({ "kind": "control" }), "kind"),
        (json!({ "mode": "steer" }), "mode"),
        (json!({ "text": "native" }), "text"),
        (json!({ "attachments": [] }), "attachments"),
        (json!({ "pluginSelections": [] }), "pluginSelections"),
        (json!({ "originalDraft": "draft" }), "originalDraft"),
    ] {
        let mut mixed = envelope.clone();
        let object = mixed.as_object_mut().expect("object");
        for (key, value) in native.as_object().expect("native fields") {
            object.insert(key.clone(), value.clone());
        }
        let error = resolve_submission(event_body(mixed), &HeaderMap::new())
            .expect_err("mixed envelope and native fields");
        assert_eq!(error.code(), ErrorCode::InvalidInput, "{expected}");
        assert_eq!(field(&error), expected);
    }
}

#[test]
fn official_events_envelope_keeps_the_existing_empty_input_check() {
    let error = resolve_submission(
        event_body(official_envelope(
            json!([{ "type": "input_text", "text": "   " }]),
        )),
        &HeaderMap::new(),
    )
    .expect_err("blank text");

    assert_eq!(error.code(), ErrorCode::EmptyInput);
}

#[test]
fn an_approval_result_event_resolves_to_a_decision() {
    let event = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_0192f0c5-0000-7000-8000-000000000001",
                "response": { "type": "mcp_tool_call", "decision": "approve" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect("approval event");
    let super::SubmitEvent::Approval(answer) = event else {
        panic!("expected an approval answer");
    };
    assert_eq!(
        answer.request_id,
        "appr_0192f0c5-0000-7000-8000-000000000001"
    );
    assert_eq!(answer.decision, crate::domain::ApprovalDecision::Approve);
    assert!(answer.input_id.is_none());
}

#[test]
fn the_native_top_level_decision_alias_still_resolves() {
    let event = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "requestId": "appr_alias",
                "decision": "deny",
            }]
        })),
        &HeaderMap::new(),
    )
    .expect("native extension");
    let super::SubmitEvent::Approval(answer) = event else {
        panic!("expected an approval answer");
    };
    assert_eq!(answer.request_id, "appr_alias");
    assert_eq!(answer.decision, crate::domain::ApprovalDecision::Deny);
}

#[test]
fn an_approval_result_uses_the_same_derived_id_for_an_opaque_key() {
    let event = resolve_event(
        event_body(json!({"events": [{
            "type":"agent.session.input.mcp_approval_request_result",
            "request_id":"appr_1",
            "response":{"type":"mcp_tool_call", "decision":"approve"},
        }]})),
        &idempotency_headers("submit-hello"),
    )
    .unwrap();
    let super::SubmitEvent::Approval(answer) = event else {
        panic!("expected an approval answer");
    };
    assert_eq!(
        answer.input_id.as_deref(),
        Some("4f126633-b225-54ae-83d3-25fcc0285b6e")
    );
}

#[test]
fn an_approval_response_type_must_be_mcp_tool_call() {
    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
                "response": { "type": "computer_use", "decision": "approve" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("wrong response type");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].response.type");
    assert!(error.message().contains("mcp_tool_call"));
}

#[test]
fn an_approval_result_carries_the_idempotency_key_and_rejects_unknown_decisions() {
    let key = "0192f0c5-0000-7000-8000-0000000000bb";
    let event = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
                "response": { "type": "mcp_tool_call", "decision": "cancel" },
            }]
        })),
        &idempotency_headers(key),
    )
    .expect("approval event");
    let super::SubmitEvent::Approval(answer) = event else {
        panic!("expected an approval answer");
    };
    assert_eq!(answer.input_id.as_deref(), Some(key));
    assert_eq!(answer.decision, crate::domain::ApprovalDecision::Cancel);

    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
                "response": { "type": "mcp_tool_call", "decision": "maybe" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("unknown decision");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(field(&error), "events[0].response.decision");
    assert!(error.message().contains("approve"));
}

#[test]
fn an_approval_result_requires_the_pending_id() {
    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "response": { "type": "mcp_tool_call", "decision": "approve" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("missing id");
    assert_eq!(field(&error), "events[0].request_id");
}

#[test]
fn an_approval_result_requires_the_official_response_object() {
    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("missing response");
    assert_eq!(field(&error), "events[0].response");

    let error = resolve_event(
        event_body(json!({
            "events": [{
                "type": "agent.session.input.mcp_approval_request_result",
                "request_id": "appr_1",
                "response": { "type": "mcp_tool_call" },
            }]
        })),
        &HeaderMap::new(),
    )
    .expect_err("missing decision");
    assert_eq!(field(&error), "events[0].response.decision");
}

#[test]
fn explicit_null_envelope_does_not_fall_back_to_native_input() {
    let error = resolve_event(
        event_body(json!({"events":null,"text":"native","inputId":uuid::Uuid::now_v7()})),
        &HeaderMap::new(),
    )
    .expect_err("null events must not send a command");
    assert_eq!(field(&error), "events");
}

#[test]
fn invalid_text_blocks_report_the_path_without_reflecting_the_payload() {
    let error = resolve_submission(
        event_body(official_envelope(
            json!([{"type":"input_text","text":{"private":"private-value"}}]),
        )),
        &HeaderMap::new(),
    )
    .unwrap_err();
    assert_eq!(field(&error), "events[0].input[0].content[0].text");
    assert!(!error.message().contains("private-value"));
}
