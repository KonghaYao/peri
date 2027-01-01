use std::env;
use std::sync::Mutex;

use peri_acp_types::compact::CompactConfig;

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn test_default_values() {
    let config = CompactConfig::default();
    assert!(config.auto_compact_enabled);
    assert!((config.auto_compact_threshold - 0.95).abs() < 0.001);
    assert!((config.auto_compact_target - 0.60).abs() < 0.001);
    assert!(
        config.excluded_tools.is_empty(),
        "工具目录提供语义保护，不按名字永久豁免"
    );
    assert_eq!(config.summary_max_tokens, 16000);
    assert_eq!(config.summary_max_requests, 3);
    assert_eq!(
        config.max_resident_history_bytes,
        128 * 1024 * 1024,
        "驻留预算默认 128 MiB"
    );
}

#[test]
fn test_max_resident_history_bytes_default_deserialize_and_override() {
    assert_eq!(
        CompactConfig::default().max_resident_history_bytes,
        134_217_728
    );

    let config: CompactConfig = serde_json::from_str(r#"{"auto_compact_threshold":0.9}"#)
        .expect("from_str must accept this test fixture representation");
    assert_eq!(
        config.max_resident_history_bytes, 134_217_728,
        "缺省 JSON 字段使用 128 MiB 默认值"
    );

    let config: CompactConfig = serde_json::from_str(r#"{"max_resident_history_bytes":4096}"#)
        .expect("from_str must accept this test fixture representation");
    assert_eq!(config.max_resident_history_bytes, 4096);

    let config: CompactConfig = serde_json::from_str(r#"{"max_resident_history_bytes":0}"#)
        .expect("from_str must accept this test fixture representation");
    assert_eq!(config.max_resident_history_bytes, 0, "0 表示关闭驻留门控");

    let serialized = serde_json::to_string(&CompactConfig {
        max_resident_history_bytes: 8192,
        ..Default::default()
    })
    .expect("to_string must accept this test fixture representation");
    let back: CompactConfig = serde_json::from_str(&serialized)
        .expect("from_str must accept this test fixture representation");
    assert_eq!(back.max_resident_history_bytes, 8192);
}

#[test]
fn test_serde_roundtrip() {
    let config = CompactConfig {
        auto_compact_threshold: 0.90,
        summary_max_tokens: 8000,
        summary_max_requests: 5,
        ..Default::default()
    };
    let json = serde_json::to_string(&config)
        .expect("to_string must accept this test fixture representation");
    let deserialized: CompactConfig =
        serde_json::from_str(&json).expect("from_str must accept this test fixture representation");
    assert!((deserialized.auto_compact_threshold - 0.90).abs() < 0.001);
    assert_eq!(deserialized.summary_max_tokens, 8000);
    assert_eq!(deserialized.summary_max_requests, 5);
}

#[test]
fn test_serde_partial_deserialize() {
    let json = r#"{"auto_compact_threshold": 0.90}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_threshold - 0.90).abs() < 0.001);
    assert!(config.auto_compact_enabled);
    assert_eq!(config.summary_max_requests, 3);
}

#[test]
fn test_serde_empty_object() {
    let json = "{}";
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!(config.auto_compact_enabled);
    assert!((config.auto_compact_threshold - 0.95).abs() < 0.001);
}

#[test]
fn test_apply_env_overrides_on_custom_config() {
    let _lock = ENV_LOCK
        .lock()
        .expect("ENV LOCK lock mutex must remain unpoisoned throughout the test");
    env::remove_var("DISABLE_COMPACT");
    env::remove_var("DISABLE_AUTO_COMPACT");
    env::set_var("COMPACT_THRESHOLD", "0.80");
    let mut config = CompactConfig {
        auto_compact_threshold: 0.90,
        ..Default::default()
    };
    config.apply_env_overrides();
    env::remove_var("COMPACT_THRESHOLD");
    assert!((config.auto_compact_threshold - 0.80).abs() < 0.001);
}

#[test]
fn test_excluded_tools_are_explicit_additional_protection() {
    let config: CompactConfig = serde_json::from_str(r#"{"micro_excluded_tools":["CustomTool"]}"#)
        .expect("from_str must accept this test fixture representation");
    assert_eq!(config.excluded_tools, vec!["CustomTool"]);
    assert!(CompactConfig::default().excluded_tools.is_empty());
}

#[test]
fn test_auto_compact_threshold_clamps_out_of_range() {
    // 超出 1.0 → clamp 到 1.0
    let json = r#"{"auto_compact_threshold": 1.5}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_threshold - 1.0).abs() < 0.001);

    // 负数 → clamp 到 0.0
    let json = r#"{"auto_compact_threshold": -0.5}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_threshold - 0.0).abs() < 0.001);
}

#[test]
fn test_auto_compact_threshold_normal_values_unchanged() {
    // 合法范围内的值保持不变
    let json = r#"{"auto_compact_threshold": 0.80}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_threshold - 0.80).abs() < 0.001);

    let json = r#"{"auto_compact_threshold": 0.95}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_threshold - 0.95).abs() < 0.001);

    let json = r#"{"auto_compact_threshold": 0.0}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_threshold - 0.0).abs() < 0.001);

    let json = r#"{"auto_compact_threshold": 1.0}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_threshold - 1.0).abs() < 0.001);
}

#[test]
fn test_auto_compact_threshold_default_is_valid() {
    let config = CompactConfig::default();
    assert!((config.auto_compact_threshold - 0.95).abs() < 0.001);
    assert!(config.auto_compact_threshold >= 0.0 && config.auto_compact_threshold <= 1.0);
}

#[test]
fn test_auto_compact_target_default_deserialize_and_clamp() {
    let config: CompactConfig = serde_json::from_str(r#"{"auto_compact_threshold":0.9}"#)
        .expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_target - 0.60).abs() < 0.001);

    let config: CompactConfig = serde_json::from_str(r#"{"auto_compact_target":0.5}"#)
        .expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_target - 0.5).abs() < 0.001);

    let config: CompactConfig = serde_json::from_str(r#"{"auto_compact_target":1.5}"#)
        .expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_target - 1.0).abs() < 0.001);

    let config: CompactConfig = serde_json::from_str(r#"{"auto_compact_target":-0.2}"#)
        .expect("from_str must accept this test fixture representation");
    assert!((config.auto_compact_target - 0.0).abs() < 0.001);

    let serialized = serde_json::to_string(&CompactConfig {
        auto_compact_target: 0.45,
        ..Default::default()
    })
    .expect("to_string must accept this test fixture representation");
    let back: CompactConfig = serde_json::from_str(&serialized)
        .expect("from_str must accept this test fixture representation");
    assert!((back.auto_compact_target - 0.45).abs() < 0.001);
}
