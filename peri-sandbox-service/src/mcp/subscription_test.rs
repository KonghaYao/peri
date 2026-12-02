use axum::body::to_bytes;
use axum::http::StatusCode;
use rmcp::model::{ServerNotification, ToolListChangedNotification};
use serde_json::json;

use super::*;

fn modern_listen() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": "listen-7",
        "method": "subscriptions/listen",
        "params": {
            "notifications": {
                "toolsListChanged": true,
                "resourceSubscriptions": ["workspace://git/ref"]
            },
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": { "roots": {} }
            }
        }
    })
}

#[test]
fn parses_modern_listen_requests() {
    let request = parse_listen(&modern_listen()).expect("现代 listen 必须可识别");
    assert_eq!(request.id, json!("listen-7"));
    assert_eq!(request.filter.tools_list_changed, Some(true));
    assert_eq!(
        request.filter.resource_subscriptions.as_deref(),
        Some(&["workspace://git/ref".to_owned()][..])
    );
}

#[test]
fn rejects_incomplete_or_foreign_requests() {
    let mut missing_meta = modern_listen();
    missing_meta["params"]["_meta"] = json!({});
    assert!(parse_listen(&missing_meta).is_none());

    let mut missing_notifications = modern_listen();
    missing_notifications["params"]["notifications"] = json!([]);
    assert!(parse_listen(&missing_notifications).is_none());

    let mut numeric_id = modern_listen();
    numeric_id["id"] = json!(42);
    assert_eq!(parse_listen(&numeric_id).unwrap().id, json!(42));

    let mut other_method = modern_listen();
    other_method["method"] = json!("tools/list");
    assert!(parse_listen(&other_method).is_none());
}

#[test]
fn notification_payload_merges_subscription_id() {
    let notification =
        ServerNotification::ToolListChangedNotification(ToolListChangedNotification {
            method: Default::default(),
            extensions: Default::default(),
        });
    let payload = notification_payload(notification, &json!("listen-7"));
    assert_eq!(payload["method"], "notifications/tools/list_changed");
    assert_eq!(
        payload["params"]["_meta"][SUBSCRIPTION_ID_KEY],
        json!("listen-7")
    );
}

#[test]
fn overflow_maps_to_json_rpc_internal_error() {
    let response = overflow_response(&json!(9), MAX_PRE_ACK_NOTIFICATIONS);
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        JSON_CONTENT_TYPE
    );
    let body = futures::executor::block_on(to_bytes(response.into_body(), 4096)).unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["id"], 9);
    assert_eq!(value["error"]["code"], -32603);
    assert_eq!(
        value["error"]["message"],
        "listen notification queue overflow"
    );
}

#[test]
fn keepalive_matches_bun_ten_seconds() {
    assert_eq!(keepalive_interval(), Duration::from_secs(10));
}

#[test]
fn oversized_notification_closes_the_subscription() {
    let payload = json!({
        "jsonrpc": "2.0",
        "method": "notifications/resources/updated",
        "params": { "uri": "x", "text": "a".repeat(MAX_LISTEN_NOTIFICATION_BYTES) }
    });
    assert!(notification_chunk(&payload).is_none());

    let small = json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}});
    let chunk = notification_chunk(&small).expect("小通知必须可编码");
    let text = String::from_utf8(chunk.to_vec()).unwrap();
    assert!(text.starts_with("event: message\ndata: "));
    assert!(text.ends_with("\n\n"));
}

#[test]
fn complete_payload_marks_graceful_end() {
    let value = complete_payload(&json!(5));
    assert_eq!(value["jsonrpc"], "2.0");
    assert_eq!(value["id"], 5);
    assert_eq!(value["result"]["resultType"], "complete");
    assert_eq!(value["result"]["_meta"][SUBSCRIPTION_ID_KEY], 5);
}
