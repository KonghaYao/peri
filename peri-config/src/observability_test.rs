//! 旧观测键与整体环境键表的解析回归（契约 §8：旧键无回归）。
//!
//! 新增的 spool/compression 新键用例已按 §8 映射迁至 `observability_spool_test.rs`。

use super::LangfuseConfig;
use super::ENVIRONMENT_KEYS;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// 捕获 WARN 事件的字段文本，用于断言结构化告警且不回显原值。
#[derive(Clone, Default)]
struct WarnLog(Arc<Mutex<Vec<String>>>);

impl WarnLog {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl tracing::Subscriber for WarnLog {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={:?} ", field.name(), value));
            }

            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.push_str(&format!("{}={} ", field.name(), value));
            }
        }
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

fn resolve_ok(
    settings: &serde_json::Value,
    environment: &BTreeMap<String, String>,
) -> LangfuseConfig {
    super::resolve(settings, environment).expect("测试配置必须解析成功")
}

/// §6 的 11 个新键与默认值。
const NEW_DEFAULTS: &[(&str, &str)] = &[
    ("LANGFUSE_SPOOL_ENABLED", "true"),
    ("LANGFUSE_COMPRESSION", "gzip"),
    ("LANGFUSE_INPUT_SPOOL_THRESHOLD_BYTES", "262144"),
    ("LANGFUSE_PAYLOAD_MEMORY_THRESHOLD_BYTES", "262144"),
    ("LANGFUSE_MEMORY_BUDGET_BYTES", "33554432"),
    ("LANGFUSE_PREPARE_MAX_IN_FLIGHT", "1"),
    ("LANGFUSE_STREAM_CHUNK_BYTES", "65536"),
    ("LANGFUSE_SPOOL_QUOTA_BYTES", "1073741824"),
    ("LANGFUSE_SPOOL_TTL_SECS", "86400"),
    ("LANGFUSE_MAX_WIRE_BYTES", "4194304"),
    ("LANGFUSE_SHUTDOWN_GRACE_SECS", "60"),
];

#[test]
fn test_defaults_are_preserved() {
    let config = resolve_ok(&json!({}), &BTreeMap::new());
    assert!(config.public_key.is_none());
    assert!(config.secret_key.is_none());
    assert_eq!(config.host, "https://cloud.langfuse.com");
    assert_eq!(config.trace_sampling, 1.0);
    assert!(config.error_span_always);
    assert_eq!(config.batch_max_events, 50);
    assert_eq!(config.batch_queue_capacity, 1024);
    assert_eq!(config.batch_max_in_flight, 2);
    assert_eq!(config.batch_max_event_bytes, 4 * 1024 * 1024);
    assert_eq!(config.batch_max_bytes, 4 * 1024 * 1024);
    assert_eq!(config.batch_max_queue_bytes, 16 * 1024 * 1024);
    assert_eq!(config.batch_flush_interval_secs, 10);
    assert!(config.user_id.is_none());
    assert!(config.metadata.is_empty());
    assert!(config.tags.is_empty());
}

#[test]
fn test_settings_values_are_parsed_and_sampling_is_clamped() {
    let config = resolve_ok(
        &json!({"langfuse": {
            "trace_sampling": 2.5,
            "error_span_always": false,
            "batch_max_events": 100,
            "batch_flush_interval_secs": 30,
            "batch_queue_capacity": 200,
            "batch_max_in_flight": 4,
            "batch_max_event_bytes": 1000,
            "batch_max_bytes": 4000,
            "batch_max_queue_bytes": 16000
        }}),
        &BTreeMap::new(),
    );
    assert_eq!(config.trace_sampling, 1.0);
    assert!(!config.error_span_always);
    assert_eq!(config.batch_max_events, 100);
    assert_eq!(config.batch_flush_interval_secs, 30);
    assert_eq!(config.batch_queue_capacity, 200);
    assert_eq!(config.batch_max_in_flight, 4);
    assert_eq!(config.batch_max_event_bytes, 1000);
    assert_eq!(config.batch_max_bytes, 4000);
    assert_eq!(config.batch_max_queue_bytes, 16000);
}

#[test]
fn test_environment_overrides_settings_and_invalid_values_are_ignored() {
    let environment = BTreeMap::from([
        ("LANGFUSE_PUBLIC_KEY".to_string(), "public".to_string()),
        ("LANGFUSE_SECRET_KEY".to_string(), "secret".to_string()),
        (
            "LANGFUSE_BASE_URL".to_string(),
            "https://example.test".to_string(),
        ),
        ("LANGFUSE_TRACE_SAMPLING".to_string(), "0.7".to_string()),
        ("LANGFUSE_ERROR_SPAN_ALWAYS".to_string(), "0".to_string()),
        ("LANGFUSE_BATCH_MAX_EVENTS".to_string(), "bad".to_string()),
        (
            "LANGFUSE_BATCH_QUEUE_CAPACITY".to_string(),
            "300".to_string(),
        ),
        (
            "LANGFUSE_BATCH_FLUSH_INTERVAL".to_string(),
            "bad".to_string(),
        ),
        ("LANGFUSE_USER_ID".to_string(), "operator".to_string()),
    ]);
    let config = resolve_ok(
        &json!({"langfuse": {
            "trace_sampling": 0.3,
            "error_span_always": true,
            "batch_max_events": 100,
            "batch_flush_interval_secs": 30,
            "batch_queue_capacity": 200
        }}),
        &environment,
    );
    assert_eq!(config.public_key.as_deref(), Some("public"));
    assert_eq!(config.secret_key.as_deref(), Some("secret"));
    assert_eq!(config.host, "https://example.test");
    assert_eq!(config.trace_sampling, 0.7);
    assert!(!config.error_span_always);
    assert_eq!(config.batch_max_events, 100);
    assert_eq!(config.batch_flush_interval_secs, 30);
    assert_eq!(config.batch_queue_capacity, 300);
    assert_eq!(config.user_id.as_deref(), Some("operator"));
}

#[test]
fn test_environment_boolean_and_sampling_edge_values_are_preserved() {
    let environment = BTreeMap::from([
        ("LANGFUSE_TRACE_SAMPLING".to_string(), "-1.5".to_string()),
        (
            "LANGFUSE_ERROR_SPAN_ALWAYS".to_string(),
            "False".to_string(),
        ),
    ]);
    let config = resolve_ok(&json!({}), &environment);
    assert_eq!(config.trace_sampling, 0.0);
    assert!(!config.error_span_always);
}

#[test]
fn test_environment_key_list_includes_all_supported_overrides() {
    assert_eq!(ENVIRONMENT_KEYS.len(), 26);
    assert!(ENVIRONMENT_KEYS.contains(&"LANGFUSE_SECRET_KEY"));
    assert!(ENVIRONMENT_KEYS.contains(&"LANGFUSE_BATCH_MAX_QUEUE_BYTES"));
    assert!(ENVIRONMENT_KEYS.contains(&"LANGFUSE_METADATA"));
    assert!(ENVIRONMENT_KEYS.contains(&"LANGFUSE_TAGS"));
    for (key, _) in NEW_DEFAULTS {
        assert!(ENVIRONMENT_KEYS.contains(key), "缺少新键 {key}");
    }
    let mut unique = ENVIRONMENT_KEYS.to_vec();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), ENVIRONMENT_KEYS.len(), "环境键不得重复");
}

#[test]
fn debug_output_preserves_endpoint_credentials_and_user_identity() {
    let config = resolve_ok(
        &json!({}),
        &BTreeMap::from([
            (
                "LANGFUSE_BASE_URL".into(),
                "https://hidden-token@example.test".into(),
            ),
            ("LANGFUSE_USER_ID".into(), "hidden-user".into()),
        ]),
    );
    let rendered = format!("{config:?}");
    assert!(rendered.contains("hidden-token"));
    assert!(rendered.contains("hidden-user"));
}

#[test]
fn test_debug_preserves_credentials() {
    let config = LangfuseConfig {
        public_key: Some("public-sensitive".to_string()),
        secret_key: Some("secret-sensitive".to_string()),
        ..Default::default()
    };
    let debug = format!("{config:?}");
    assert!(debug.contains("public-sensitive"));
    assert!(debug.contains("secret-sensitive"));
    assert!(!debug.contains("[REDACTED]"));
}

#[test]
fn environment_trace_metadata_and_tags_are_parsed() {
    let config = resolve_ok(
        &json!({}),
        &BTreeMap::from([
            (
                "LANGFUSE_METADATA".to_string(),
                r#"{"agent_id":"agt_env","session_name":"会话名","nested":{"attempt":2,"flags":[true,null]},"count":7}"#
                    .to_string(),
            ),
            ("LANGFUSE_TAGS".to_string(), " env:prod , , ops ".to_string()),
        ]),
    );
    assert_eq!(config.metadata.len(), 4, "对象按原样透传，不解释内容");
    assert_eq!(config.metadata.get("agent_id"), Some(&json!("agt_env")));
    assert_eq!(config.metadata.get("session_name"), Some(&json!("会话名")));
    assert_eq!(
        config.metadata.get("nested"),
        Some(&json!({"attempt": 2, "flags": [true, null]}))
    );
    assert_eq!(config.metadata.get("count"), Some(&json!(7)));
    assert_eq!(
        config.tags,
        vec!["env:prod".to_string(), "ops".to_string()],
        "tags 逐段去空白并丢弃空段"
    );
}

#[test]
fn absent_environment_trace_attrs_keep_empty_defaults() {
    let config = resolve_ok(&json!({}), &BTreeMap::new());
    assert!(config.metadata.is_empty());
    assert!(config.tags.is_empty());
}

#[test]
fn empty_environment_trace_tags_yield_no_tags() {
    for text in ["", "   ", " , , "] {
        let config = resolve_ok(
            &json!({}),
            &BTreeMap::from([("LANGFUSE_TAGS".to_string(), text.to_string())]),
        );
        assert!(config.tags.is_empty(), "空串 {text:?} 得到空列表");
    }
}

#[test]
fn invalid_environment_trace_metadata_degrades_to_empty_default_without_echoing_values() {
    for text in [
        "secret-metadata-sentinel",
        r#"["secret-metadata-sentinel"]"#,
        r#""secret-metadata-sentinel""#,
        "",
    ] {
        let log = WarnLog::default();
        let config = tracing::subscriber::with_default(log.clone(), || {
            resolve_ok(
                &json!({}),
                &BTreeMap::from([("LANGFUSE_METADATA".to_string(), text.to_string())]),
            )
        });
        assert!(config.metadata.is_empty(), "{text} 非法时回落空默认值");
        let lines = log.lines();
        assert_eq!(lines.len(), 1, "{text} 必须告警一次：{lines:?}");
        assert!(lines[0].contains("LANGFUSE_METADATA"), "{text}: {lines:?}");
        assert!(lines[0].contains("Environment"), "{text}: {lines:?}");
        assert!(
            lines[0].contains("must be a JSON object"),
            "{text}: {lines:?}"
        );
        for rendered in &lines {
            assert!(
                !rendered.contains("secret-metadata-sentinel"),
                "告警输出不得回显配置值：{rendered}"
            );
        }
    }
}
