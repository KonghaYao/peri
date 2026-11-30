//! `mcp::client::events::poll` 的节奏与错误分类单测。
//!
//! 断言口径 = SEP-3415 §Poll-Based Delivery：
//! `hasMore:true` 立即续拉（忽略 `nextPollMs`，但仍受客户端 floor 保护）、
//! `nextPollMs` 只能让客户端更慢且不超过自身上限、配置字段逐字进入请求。

use std::time::Duration;

use serde_json::json;

use super::events::poll::{
    poll_delay, poll_params, PollLoop, DEFAULT_MAX_AGE_MS, DEFAULT_MAX_EVENTS,
    DEFAULT_POLL_FLOOR_MS, MAX_POLL_INTERVAL,
};
use super::events::retry_delay;
use super::events::state::EventStateKey;
use peri_acp_types::session::MessageKind;

fn poll_loop() -> PollLoop {
    PollLoop {
        server: "inbox".to_string(),
        event: "email.received".to_string(),
        arguments: json!({"from": "*@example.com"}),
        max_events: 20,
        min_poll_interval_ms: 1_000,
        max_age_ms: Some(300_000),
        kind: MessageKind::Defer,
        state_key: EventStateKey::new("inbox", "stdio:inbox-mcp", "email.received", None),
    }
}

#[test]
fn poll_params_carry_name_arguments_and_bounds() {
    let config = poll_loop();
    let first = poll_params(&config, None);
    assert_eq!(first["name"], "email.received");
    assert_eq!(first["arguments"], json!({"from": "*@example.com"}));
    assert_eq!(first["maxEvents"], 20);
    assert_eq!(first["maxAgeMs"], 300_000);
    assert!(
        first.get("cursor").is_none(),
        "无 cursor 时不得发送该字段（缺失 ≡ null）"
    );

    let resumed = poll_params(&config, Some("historyId_99842"));
    assert_eq!(resumed["cursor"], "historyId_99842");

    let mut without_max_age = config;
    without_max_age.max_age_ms = None;
    assert!(
        poll_params(&without_max_age, None)
            .get("maxAgeMs")
            .is_none(),
        "未配置 maxAgeMs 时不得凭空补默认值"
    );
}

#[test]
fn poll_delay_prefers_floor_and_caps_client_interval() {
    assert_eq!(
        poll_delay(true, Some(60_000), 1_000),
        Duration::from_millis(1_000),
        "hasMore 必须立即续拉，忽略 nextPollMs"
    );
    assert_eq!(
        poll_delay(true, None, 100),
        Duration::from_millis(100),
        "hasMore 仍受客户端 floor 保护"
    );
    assert_eq!(
        poll_delay(false, Some(10), 1_000),
        Duration::from_millis(1_000),
        "server 建议值低于 floor 时取 floor"
    );
    assert_eq!(
        poll_delay(false, Some(2_500), 1_000),
        Duration::from_millis(2_500),
        "合规建议值原样采用"
    );
    assert_eq!(
        poll_delay(false, Some(u64::MAX), 1_000),
        MAX_POLL_INTERVAL,
        "客户端自身上限优先于任意建议值"
    );
    assert_eq!(
        poll_delay(false, None, 1_000),
        Duration::from_millis(1_000),
        "缺少建议值时回到 floor"
    );
}

#[test]
fn retry_backoff_doubles_until_cap() {
    assert_eq!(retry_delay(1), Duration::from_secs(1));
    assert_eq!(retry_delay(2), Duration::from_secs(2));
    assert_eq!(retry_delay(3), Duration::from_secs(4));
    assert_eq!(retry_delay(5), Duration::from_secs(16));
    assert_eq!(retry_delay(6), Duration::from_secs(30), "退避上限 30s");
    assert_eq!(retry_delay(64), Duration::from_secs(30), "不因位移溢出回绕");
}

#[test]
fn documented_defaults_match_the_spec_recommendations() {
    assert_eq!(DEFAULT_MAX_EVENTS, 20);
    assert_eq!(DEFAULT_POLL_FLOOR_MS, 1_000);
    assert_eq!(DEFAULT_MAX_AGE_MS, 300_000);
}
