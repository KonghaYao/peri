//! `mcp::client::events` 的装配门控单测：逐条订阅的静态核对。
//!
//! 断言口径 = `docs/reference/mcp-ecosystem.md` §5.6 的门控顺序：门控只依赖 server
//! 声明与配置，**不发任何请求**；
//! 事件名 / 投递方式 / arguments 与 `inputSchema` 的结构不相容都给出固定原因码，
//! 而不是静默装配一个注定失败的订阅。

use serde_json::json;

use super::events::protocol::{DeliveryMode, EventDescriptor};
use super::events::{
    check_arguments, gate_reason, message_kind, prepare_subscription, transport_identity,
    EventCatalog, SKIP_ARGUMENTS_NOT_OBJECT, SKIP_BUILTIN_CLOSED, SKIP_DELIVERY_NOT_OFFERED,
    SKIP_INVALID_SCHEMA, SKIP_NOT_ADVERTISED, SKIP_PROTOCOL_TOO_OLD, SKIP_TRANSPORT_UNSUPPORTED,
    SKIP_UNKNOWN_ARGUMENT, SKIP_UNKNOWN_EVENT,
};
use crate::mcp::transport::TransportKind;
use peri_acp_types::mcp::McpNotificationMessageKind;
use peri_acp_types::plugin::{McpEventDelivery, McpEventSubscriptionConfig, McpServerConfig};
use peri_acp_types::session::MessageKind;
use rmcp::model::ProtocolVersion;

fn descriptor(
    name: &str,
    delivery: Vec<DeliveryMode>,
    input_schema: Option<serde_json::Value>,
) -> EventDescriptor {
    EventDescriptor {
        name: name.to_string(),
        description: None,
        delivery,
        input_schema,
        payload_schema: None,
    }
}

fn catalog_of(descriptors: Vec<EventDescriptor>) -> EventCatalog {
    let events = descriptors
        .into_iter()
        .map(|descriptor| (descriptor.name.clone(), descriptor))
        .collect();
    EventCatalog { events }
}

fn subscription(
    name: &str,
    delivery: McpEventDelivery,
    arguments: Option<serde_json::Value>,
) -> McpEventSubscriptionConfig {
    McpEventSubscriptionConfig {
        name: name.to_string(),
        arguments,
        delivery,
        max_events: None,
        min_poll_interval_ms: None,
        max_age_ms: None,
        kind: None,
    }
}

#[test]
fn matching_event_and_delivery_are_accepted() {
    let catalog = catalog_of(vec![
        descriptor(
            "email.received",
            vec![DeliveryMode::Poll, DeliveryMode::Push],
            None,
        ),
        descriptor("audit.tick", vec![DeliveryMode::Poll], None),
    ]);
    assert_eq!(
        prepare_subscription(
            &catalog,
            &subscription("email.received", McpEventDelivery::Poll, None)
        ),
        Ok(())
    );
    assert_eq!(
        prepare_subscription(
            &catalog,
            &subscription("email.received", McpEventDelivery::Stream, None)
        ),
        Ok(()),
        "配置 stream 对应 wire 的 push"
    );
}

#[test]
fn unknown_event_or_unsupported_delivery_is_skipped_with_a_fixed_reason() {
    let catalog = catalog_of(vec![descriptor(
        "email.received",
        vec![DeliveryMode::Poll],
        None,
    )]);
    assert_eq!(
        prepare_subscription(
            &catalog,
            &subscription("email.missing", McpEventDelivery::Poll, None)
        ),
        Err(SKIP_UNKNOWN_EVENT)
    );
    assert_eq!(
        prepare_subscription(
            &catalog,
            &subscription("email.received", McpEventDelivery::Stream, None)
        ),
        Err(SKIP_DELIVERY_NOT_OFFERED),
        "server 未提供 push 时不得尝试 events/stream"
    );
    let webhook_only = catalog_of(vec![descriptor(
        "email.received",
        vec![DeliveryMode::Webhook],
        None,
    )]);
    assert_eq!(
        prepare_subscription(
            &webhook_only,
            &subscription("email.received", McpEventDelivery::Poll, None)
        ),
        Err(SKIP_DELIVERY_NOT_OFFERED),
        "webhook 专用事件不得被当成可轮询"
    );
}

#[test]
fn invalid_input_schema_blocks_the_subscription() {
    let catalog = catalog_of(vec![descriptor(
        "email.received",
        vec![DeliveryMode::Poll],
        Some(json!({"type": "not-a-json-schema-type"})),
    )]);
    assert_eq!(
        prepare_subscription(
            &catalog,
            &subscription("email.received", McpEventDelivery::Poll, None)
        ),
        Err(SKIP_INVALID_SCHEMA)
    );
}

#[test]
fn arguments_are_checked_structurally_only() {
    let schema = json!({
        "type": "object",
        "properties": {"from": {"type": "string"}, "limit": {"type": "integer"}},
        "additionalProperties": false,
    });
    let catalog = catalog_of(vec![descriptor(
        "email.received",
        vec![DeliveryMode::Poll],
        Some(schema.clone()),
    )]);

    assert_eq!(
        prepare_subscription(
            &catalog,
            &subscription(
                "email.received",
                McpEventDelivery::Poll,
                Some(json!({"from": "*"}))
            )
        ),
        Ok(())
    );
    assert_eq!(
        prepare_subscription(
            &catalog,
            &subscription(
                "email.received",
                McpEventDelivery::Poll,
                Some(json!({"from": "*", "typo": 1}))
            )
        ),
        Err(SKIP_UNKNOWN_ARGUMENT),
        "additionalProperties:false 时未声明键必须拒绝"
    );
    assert_eq!(
        prepare_subscription(
            &catalog,
            &subscription(
                "email.received",
                McpEventDelivery::Poll,
                Some(json!(["not", "an", "object"]))
            )
        ),
        Err(SKIP_ARGUMENTS_NOT_OBJECT)
    );
    // 值的类型不做 instance validation（server 是唯一权威）。
    assert_eq!(
        check_arguments(Some(&schema), &json!({"limit": "twenty"})),
        Ok(())
    );
}

#[test]
fn undeclared_additional_properties_are_tolerated() {
    let schema = json!({"type": "object", "properties": {"from": {"type": "string"}}});
    assert_eq!(
        check_arguments(Some(&schema), &json!({"from": "*", "extra": true})),
        Ok(()),
        "schema 未声明 additionalProperties:false 时不猜规则"
    );
    assert_eq!(
        check_arguments(None, &json!({"anything": 1})),
        Ok(()),
        "缺失 inputSchema 时不施加约束"
    );
}

fn server_config(
    command: Option<&str>,
    args: Option<Vec<&str>>,
    url: Option<&str>,
) -> McpServerConfig {
    McpServerConfig {
        events: None,
        command: command.map(str::to_string),
        args: args.map(|args| args.into_iter().map(str::to_string).collect()),
        env: None,
        url: url.map(str::to_string),
        headers: None,
        oauth: None,
        disabled: None,
        dynamic: false,
        subscriptions: None,
        system_mcp: None,
        system_mcp_tools: None,
        system_mcp_timeout: None,
        defer_loading: None,
        workspace_path: None,
        source: None,
        allowed_tools: None,
        x_registry: None,
    }
}

/// 状态文件身份必须按**实际选中的传输**生成（`TransportConfig` 优先 stdio），
/// 且 argv 编码无歧义。
#[test]
fn transport_fingerprint_follows_the_selected_transport() {
    let http = server_config(None, None, Some("https://events.test/mcp"));
    assert_eq!(transport_identity(&http), "http:https://events.test/mcp");

    // 同时给 command 与 url：实际选 stdio，指纹不得用 URL。
    let both = server_config(Some("events-server"), None, Some("https://events.test/mcp"));
    let stdio = server_config(Some("events-server"), None, None);
    assert_eq!(transport_identity(&both), transport_identity(&stdio));
    assert_ne!(transport_identity(&both), transport_identity(&http));
    assert_eq!(transport_identity(&stdio), "stdio:[\"events-server\",[]]");

    // `["a,b"]` 与 `["a","b"]` 不得撞成同一指纹。
    let joined = server_config(Some("events-server"), Some(vec!["a,b"]), None);
    let split = server_config(Some("events-server"), Some(vec!["a", "b"]), None);
    assert_ne!(transport_identity(&joined), transport_identity(&split));

    // None 与空参等价。
    let empty = server_config(Some("events-server"), Some(Vec::new()), None);
    assert_eq!(transport_identity(&empty), transport_identity(&stdio));

    let builtin = server_config(None, None, None);
    assert_eq!(transport_identity(&builtin), "builtin");
}

#[test]
fn notification_kind_defaults_to_wake() {
    assert_eq!(message_kind(None), MessageKind::Defer);
    assert_eq!(
        message_kind(Some(McpNotificationMessageKind::Info)),
        MessageKind::Info
    );
    assert_eq!(
        message_kind(Some(McpNotificationMessageKind::Defer)),
        MessageKind::Defer
    );
}

// ─── 连接级门控矩阵（MUST NOT 越界：不发任何 events/* 请求）──────────────────

#[test]
fn connection_gate_matrix_blocks_every_unsupported_case() {
    let modern = ProtocolVersion::V_2026_07_28;
    let legacy = ProtocolVersion::V_2025_11_25;
    assert_eq!(
        gate_reason(true, TransportKind::Stdio, Some(&modern), true),
        None,
        "全部条件满足才装配"
    );
    assert_eq!(
        gate_reason(false, TransportKind::Stdio, Some(&modern), true),
        Some(SKIP_BUILTIN_CLOSED),
        "builtin 关闭门优先于其他条件"
    );
    assert_eq!(
        gate_reason(true, TransportKind::Http, Some(&modern), true),
        Some(SKIP_TRANSPORT_UNSUPPORTED),
        "HTTP 缺 Mcp-Name，v1 直接跳过"
    );
    assert_eq!(
        gate_reason(true, TransportKind::Stdio, Some(&legacy), true),
        Some(SKIP_PROTOCOL_TOO_OLD),
        "旧协议没有 Events 扩展"
    );
    assert_eq!(
        gate_reason(true, TransportKind::Stdio, None, true),
        Some(SKIP_PROTOCOL_TOO_OLD),
        "peer 未协商版本时同样视为不满足"
    );
    assert_eq!(
        gate_reason(true, TransportKind::Stdio, Some(&modern), false),
        Some(SKIP_NOT_ADVERTISED),
        "server 未声明扩展时 MUST NOT 发送 events/*"
    );
}
