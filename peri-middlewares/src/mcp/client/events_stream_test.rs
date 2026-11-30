//! `mcp::client::events::stream` 的请求形状与死流阈值单测。
//!
//! 断言口径 = SEP-3415 §Push-Based Delivery：
//! `events/stream` 携带客户端建议心跳、按配置带 `maxAgeMs` 与 cursor（缺失 ≡ null）、
//! 死流阈值固定为授予心跳的 3 倍。

use std::time::Duration;

use serde_json::json;

use super::events::state::EventStateKey;
use super::events::stream::{
    dead_stream_timeout, stream_params, StreamLoop, DEFAULT_HEARTBEAT, SUGGESTED_HEARTBEAT_MS,
};
use peri_acp_types::session::MessageKind;

fn stream_loop() -> StreamLoop {
    StreamLoop {
        server: "inbox".to_string(),
        event: "incident.created".to_string(),
        arguments: json!({}),
        max_age_ms: Some(300_000),
        kind: MessageKind::Defer,
        state_key: EventStateKey::new("inbox", "stdio:inbox-mcp", "incident.created", None),
    }
}

#[test]
fn stream_params_include_suggested_heartbeat_and_optional_fields() {
    let config = stream_loop();
    let first = stream_params(&config, None);
    assert_eq!(first["name"], "incident.created");
    assert_eq!(first["arguments"], json!({}));
    assert_eq!(first["heartbeatMs"], SUGGESTED_HEARTBEAT_MS);
    assert_eq!(first["maxAgeMs"], 300_000);
    assert!(first.get("cursor").is_none(), "无 cursor 时不发送");

    let resumed = stream_params(&config, Some("c1"));
    assert_eq!(resumed["cursor"], "c1");
}

#[test]
fn dead_stream_threshold_is_three_heartbeats() {
    assert_eq!(DEFAULT_HEARTBEAT, Duration::from_secs(30));
    assert_eq!(
        dead_stream_timeout(Duration::from_secs(15)),
        Duration::from_secs(45),
        "3 × 授予心跳"
    );
    assert_eq!(
        dead_stream_timeout(Duration::from_secs(1)),
        Duration::from_secs(3),
        "server 收缩心跳后阈值同步收缩"
    );
}
