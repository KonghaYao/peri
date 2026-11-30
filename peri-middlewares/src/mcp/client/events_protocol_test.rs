//! `mcp::client::events::protocol` 的形状解析单测。
//!
//! 断言口径 = SEP-3415 的 wire 形状：camelCase、缺失 `cursor` ≡ `null`、
//! 显式非 `complete` 结果拒绝、未知字段 / 未知投递方式容忍、错误码分类。

use super::events::protocol::{
    classify_error_code, is_events_notification, parse_list_page, parse_poll_result,
    parse_stream_frame, DeliveryMode, FailureClass, StreamFrame, ERROR_CALLBACK_ENDPOINT,
    ERROR_FORBIDDEN, ERROR_INVALID_PARAMS, ERROR_NOT_FOUND, ERROR_RESOURCE_EXHAUSTED,
    ERROR_UNSUPPORTED, NOTIFICATION_EVENTS_ACTIVE, NOTIFICATION_EVENTS_ERROR,
    NOTIFICATION_EVENTS_EVENT, NOTIFICATION_EVENTS_HEARTBEAT, NOTIFICATION_EVENTS_LIST_CHANGED,
    NOTIFICATION_EVENTS_TERMINATED, REASON_EMPTY_EVENT_ID, REASON_EMPTY_NAME, REASON_FORBIDDEN,
    REASON_INCOMPLETE_RESULT, REASON_INVALID_PARAMS, REASON_MALFORMED, REASON_NOT_FOUND,
    REASON_UNSUPPORTED,
};
use serde_json::json;

#[test]
fn list_page_parses_camel_case_and_tolerates_unknown_fields() {
    let page = parse_list_page(&json!({
        "resultType": "complete",
        "events": [{
            "name": "email.received",
            "description": "new mail",
            "delivery": ["poll", "push", "future-mode"],
            "inputSchema": {"type": "object"},
            "payloadSchema": {"type": "object"},
            "x-vendor": {"nested": true}
        }],
        "nextCursor": "page-2"
    }))
    .expect("descriptor 必须可解析");

    assert_eq!(page.events.len(), 1);
    let descriptor = &page.events[0];
    assert_eq!(descriptor.name, "email.received");
    assert_eq!(descriptor.description.as_deref(), Some("new mail"));
    assert_eq!(
        descriptor.delivery,
        vec![DeliveryMode::Poll, DeliveryMode::Push],
        "未知投递方式被丢弃，已知项保留"
    );
    assert!(descriptor.supports(DeliveryMode::Poll));
    assert!(!descriptor.supports(DeliveryMode::Webhook));
    assert!(descriptor.input_schema.is_some());
    assert_eq!(page.next_cursor.as_deref(), Some("page-2"));
}

#[test]
fn list_page_rejects_explicit_non_complete_result_type() {
    let error = parse_list_page(&json!({
        "resultType": "input_required",
        "events": []
    }))
    .expect_err("非 complete 结果必须拒绝");
    assert_eq!(error.reason, REASON_INCOMPLETE_RESULT);
}

#[test]
fn list_page_accepts_missing_result_type_and_empty_delivery() {
    let page = parse_list_page(&json!({"events": [{"name": "tick", "delivery": []}]}))
        .expect("缺少 resultType 按完整结果处理");
    assert!(page.events[0].delivery.is_empty(), "空投递集合保留为空");
    assert!(page.next_cursor.is_none());
}

#[test]
fn list_page_rejects_empty_event_name() {
    let error = parse_list_page(&json!({"events": [{"name": ""}]})).expect_err("空事件名必须拒绝");
    assert_eq!(error.reason, REASON_EMPTY_NAME);
}

#[test]
fn list_page_rejects_missing_events_array() {
    let error = parse_list_page(&json!({"resultType": "complete"}))
        .expect_err("缺少 events 数组视为形状错误");
    assert_eq!(error.reason, REASON_MALFORMED);
}

#[test]
fn poll_result_parses_occurrences_and_null_cursor() {
    let page = parse_poll_result(&json!({
        "resultType": "complete",
        "events": [{
            "eventId": "evt_001",
            "name": "email.received",
            "timestamp": "2026-02-19T15:30:00Z",
            "data": {"subject": "hi"},
            "cursor": "c1"
        }, {
            "eventId": "evt_002",
            "name": "email.received",
            "timestamp": "2026-02-19T15:31:00Z",
            "data": {"subject": "there"}
        }],
        "cursor": null,
        "truncated": true,
        "hasMore": true,
        "nextPollMs": 1500
    }))
    .expect("poll 结果必须可解析");

    assert_eq!(page.events.len(), 2);
    assert_eq!(page.events[0].cursor.as_deref(), Some("c1"));
    assert_eq!(page.events[1].cursor, None, "缺失 cursor ≡ null");
    assert_eq!(page.cursor, None, "显式 null 保留为 None");
    assert!(page.truncated);
    assert!(page.has_more);
    assert_eq!(page.next_poll_ms, Some(1500));
}

#[test]
fn poll_result_ignores_invalid_next_poll_ms() {
    for value in [json!(-5.0), json!(null), json!("soon")] {
        let page = parse_poll_result(&json!({
            "events": [],
            "cursor": "c",
            "nextPollMs": value
        }))
        .expect("非整数建议值不得让整页失败");
        assert_eq!(page.next_poll_ms, None, "非法建议值忽略: {value}");
    }
}

#[test]
fn poll_result_rejects_empty_event_id() {
    let error = parse_poll_result(&json!({
        "events": [{"eventId": "", "name": "x", "timestamp": "t", "data": {}}]
    }))
    .expect_err("空 eventId 无法去重，按形状错误拒绝");
    assert_eq!(error.reason, REASON_EMPTY_EVENT_ID);
}

#[test]
fn stream_frames_parse_each_notification_kind() {
    let active = parse_stream_frame(
        NOTIFICATION_EVENTS_ACTIVE,
        Some(&json!({"cursor": "c0", "truncated": true, "heartbeatMs": 15000})),
    )
    .expect("active 必须解析");
    assert_eq!(
        active,
        StreamFrame::Active {
            cursor: Some("c0".into()),
            truncated: true,
            heartbeat_ms: Some(15000),
        }
    );

    let event = parse_stream_frame(
        NOTIFICATION_EVENTS_EVENT,
        Some(&json!({
            "eventId": "evt_1", "name": "n", "timestamp": "t", "data": {"a": 1}
        })),
    )
    .expect("event 必须解析");
    match event {
        StreamFrame::Event(occurrence) => {
            assert_eq!(occurrence.event_id, "evt_1");
            assert_eq!(occurrence.cursor, None);
        }
        other => panic!("期望 event 帧，实际 {other:?}"),
    }

    assert_eq!(
        parse_stream_frame(NOTIFICATION_EVENTS_HEARTBEAT, None),
        Some(StreamFrame::Heartbeat { cursor: None }),
        "心跳可省略 params：cursor 缺失 ≡ null"
    );

    assert_eq!(
        parse_stream_frame(
            NOTIFICATION_EVENTS_ERROR,
            Some(&json!({"error": {"code": -32603, "message": "UpstreamError"}}))
        ),
        Some(StreamFrame::Error {
            code: Some(-32603),
            message: "UpstreamError".into(),
        })
    );

    assert_eq!(
        parse_stream_frame(
            NOTIFICATION_EVENTS_TERMINATED,
            Some(&json!({"error": {"code": -32024, "message": "Forbidden"}}))
        ),
        Some(StreamFrame::Terminated {
            code: Some(-32024),
            message: "Forbidden".into(),
        })
    );

    assert_eq!(
        parse_stream_frame(NOTIFICATION_EVENTS_LIST_CHANGED, None),
        Some(StreamFrame::ListChanged)
    );
}

#[test]
fn stream_frame_rejects_malformed_event_without_payload() {
    let frame = parse_stream_frame(
        NOTIFICATION_EVENTS_EVENT,
        Some(&json!({"eventId": "evt_1"})),
    )
    .expect("events 方法必须被识别");
    match frame {
        StreamFrame::Malformed { method, reason } => {
            assert_eq!(method, NOTIFICATION_EVENTS_EVENT);
            assert_eq!(reason, REASON_MALFORMED);
        }
        other => panic!("期望 malformed 帧，实际 {other:?}"),
    }
}

#[test]
fn non_events_notification_is_not_claimed() {
    assert!(!is_events_notification("demo/task-status"));
    assert!(is_events_notification(NOTIFICATION_EVENTS_EVENT));
    assert!(is_events_notification("notifications/events/future"));
    assert_eq!(
        parse_stream_frame("demo/task-status", Some(&json!({}))),
        None
    );
}

#[test]
fn error_codes_classify_terminal_versus_retry() {
    assert_eq!(
        classify_error_code(ERROR_INVALID_PARAMS),
        FailureClass::Terminal(REASON_INVALID_PARAMS)
    );
    assert_eq!(
        classify_error_code(ERROR_NOT_FOUND),
        FailureClass::Terminal(REASON_NOT_FOUND)
    );
    assert_eq!(
        classify_error_code(ERROR_FORBIDDEN),
        FailureClass::Terminal(REASON_FORBIDDEN),
        "Forbidden 是独立原因码"
    );
    assert_eq!(
        classify_error_code(ERROR_UNSUPPORTED),
        FailureClass::Terminal(REASON_UNSUPPORTED)
    );
    assert_eq!(
        classify_error_code(ERROR_CALLBACK_ENDPOINT),
        FailureClass::Terminal(REASON_UNSUPPORTED),
        "webhook 端点错误在 v1 归类为不重试"
    );
    assert_eq!(
        classify_error_code(ERROR_RESOURCE_EXHAUSTED),
        FailureClass::Retry
    );
    assert_eq!(classify_error_code(-32603), FailureClass::Retry);
}
