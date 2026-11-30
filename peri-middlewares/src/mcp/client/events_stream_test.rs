//! `mcp::client::events::stream` 的请求形状与死流阈值单测。
//!
//! 断言口径 = SEP-3415 §Push-Based Delivery：
//! `events/stream` 携带客户端建议心跳、按配置带 `maxAgeMs` 与 cursor（缺失 ≡ null）、
//! 死流阈值固定为授予心跳的 3 倍。

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::events::router::{EventNotificationRouter, STREAM_CHANNEL_CAPACITY};
use super::events::state::EventStateKey;
use super::events::stream::{
    dead_stream_timeout, granted_heartbeat, report_stream_overflow, stream_params, StreamLoop,
    DEFAULT_HEARTBEAT, SUGGESTED_HEARTBEAT_MS,
};
use super::McpClientPool;
use peri_acp_types::mcp::McpSubscriptionPort;
use peri_acp_types::session::{MessageKind, MessageQueue, QueuedPayload, SessionInbox};
use rmcp::model::RequestId;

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

#[test]
fn long_granted_heartbeats_are_not_shortened_before_the_deadline() {
    // 30 分钟授予值不得被历史 300s 上限压缩：死流阈值必须晚于授予间隔。
    let grant = Duration::from_millis(1_800_000);
    assert_eq!(granted_heartbeat(1_800_000), grant);
    assert_eq!(
        dead_stream_timeout(grant),
        Duration::from_millis(5_400_000),
        "3 × 授予心跳"
    );
    assert!(
        dead_stream_timeout(grant) > grant,
        "不得在授予间隔到达前判死"
    );

    assert_eq!(granted_heartbeat(0), Duration::from_secs(1), "下限 1s");
    assert_eq!(
        granted_heartbeat(u64::MAX),
        Duration::from_secs(86_400),
        "上限只为防溢出"
    );
}

#[test]
fn a_full_stream_buffer_leaves_an_overflow_signal() {
    let router = EventNotificationRouter::new();
    let id = RequestId::Number(1);
    let route = router.register("inbox", &id);
    let params = json!({
        "eventId": "evt_1",
        "name": "incident.created",
        "timestamp": "2026-02-19T15:30:00Z",
        "data": {}
    });

    for _ in 0..STREAM_CHANNEL_CAPACITY {
        assert!(router.route(
            "inbox",
            "notifications/events/event",
            Some(&params),
            Some(&id)
        ));
    }
    assert!(!route.take_overflow(), "刚好填满不算溢出");

    assert!(
        router.route(
            "inbox",
            "notifications/events/event",
            Some(&params),
            Some(&id)
        ),
        "events 通知必须由路由器消费"
    );
    assert!(
        route.take_overflow(),
        "被丢弃的通知必须留下缺口信号（不能只打 debug）"
    );
    assert!(!route.take_overflow(), "读取即清零");
}

#[tokio::test]
async fn dropped_stream_frames_reach_the_gap_diagnostic_path() {
    let pool = Arc::new(McpClientPool::new_pending());
    let inbox = SessionInbox::new(Arc::new(MessageQueue::new()));
    pool.register_inbox("session", inbox.handle());
    let id = RequestId::Number(1);
    let route = pool.events_router.register("inbox", &id);
    let params = json!({
        "eventId": "evt_1",
        "name": "incident.created",
        "timestamp": "2026-02-19T15:30:00Z",
        "data": {}
    });
    for _ in 0..=STREAM_CHANNEL_CAPACITY {
        pool.events_router.route(
            "inbox",
            "notifications/events/event",
            Some(&params),
            Some(&id),
        );
    }

    report_stream_overflow(&pool, &stream_loop(), &route).await;
    let drained = inbox.queue_for_test().drain_all_sync();
    assert_eq!(drained.len(), 1, "溢出必须产生一条缺口诊断");
    let reminder = match &drained[0].payload {
        QueuedPayload::SystemReminder(reminder) => reminder.as_reminder(),
        other => panic!("期望 canonical reminder，实际 {other:?}"),
    };
    assert_eq!(reminder.kind, "mcp_events_gap");
    assert_eq!(reminder.metadata["reason"], "stream_buffer_overflow");
}
