use crate::transport::SseEvent;
use crate::ProtocolErrorKind;

#[test]
fn unsupported_finish_reason_is_terminal_before_later_success_frames() {
    let (decode, _) = super::stream::decoders()();
    let error = decode(
        SseEvent {
            event: None,
            data: r#"{"choices":[{"finish_reason":"unknown_provider_rejection"}]}"#.into(),
        },
        None,
    )
    .unwrap_err();
    assert!(error.is_terminal_provider_failure());
    assert_eq!(
        error.diagnostic().message(),
        Some("unknown_provider_rejection")
    );
}

fn call_chunk(id: &str, name: &str, arguments: &str) -> SseEvent {
    let call = serde_json::json!({
        "index": 0, "id": id, "function": {"name": name, "arguments": arguments}
    });
    SseEvent {
        event: None,
        data: serde_json::json!({"choices":[{"delta":{"tool_calls":[call]}}]}).to_string(),
    }
}

#[test]
fn streamed_tool_arguments_cannot_be_redirected_to_a_different_call() {
    for (id, name) in [("new", "Read"), ("original", "Delete")] {
        let (decode, _) = super::stream::decoders()();
        decode(call_chunk("original", "Read", r#"{"path":"a"}"#), None).unwrap();
        let error = decode(call_chunk(id, name, ""), None).unwrap_err();
        assert!(error.is_terminal_provider_failure());
    }
}

#[test]
fn streamed_tool_identity_allows_name_fragments_before_arguments_and_repeated_fields() {
    let (decode, complete) = super::stream::decoders()();
    decode(call_chunk("original", "Re", ""), None).unwrap();
    decode(call_chunk("", "ad", "{"), None).unwrap();
    decode(call_chunk("original", "Read", "}"), None).unwrap();
    decode(
        SseEvent {
            event: None,
            data: r#"{"choices":[{"finish_reason":"tool_calls"}]}"#.into(),
        },
        None,
    )
    .unwrap();
    let events = complete().unwrap();
    let [crate::ModelStreamEvent::Completed(response)] = events.as_slice() else {
        panic!("expected a completed response");
    };
    let crate::ModelMessage::Assistant { tool_calls, .. } = response.message() else {
        panic!("expected an assistant message");
    };
    assert_eq!(tool_calls[0].id(), "original");
    assert_eq!(tool_calls[0].name(), "Read");
}

#[test]
fn decoder_preserves_json_parse_error_and_original_frame() {
    let factory = super::stream::decoders();
    let (decoder, _) = factory();
    let body = "{invalid sk-live-secret JSON 诊断";
    let error = decoder(
        SseEvent {
            event: None,
            data: body.into(),
        },
        None,
    )
    .unwrap_err();
    let diagnostic = error.diagnostic();
    assert_eq!(diagnostic.protocol(), Some(ProtocolErrorKind::Provider));
    assert_eq!(diagnostic.body(), Some(body));
    assert!(diagnostic.message().unwrap().contains("line 1"));
    assert!(error.to_string().contains("sk-live-secret"));
}

#[test]
fn decoder_preserves_provider_error_message_and_raw_frame() {
    let factory = super::stream::decoders();
    let (decoder, _) = factory();
    let body = r#"{"type":"error","error":{"message":"sk-live-secret 诊断"}}"#;
    let error = decoder(
        SseEvent {
            event: Some("error".into()),
            data: body.into(),
        },
        None,
    )
    .unwrap_err();
    let diagnostic = error.diagnostic();
    assert_eq!(diagnostic.protocol(), Some(ProtocolErrorKind::Provider));
    assert_eq!(diagnostic.body(), Some(body));
    assert!(diagnostic
        .message()
        .unwrap()
        .contains("sk-live-secret 诊断"));
}
