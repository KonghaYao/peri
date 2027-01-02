use std::env;
use std::sync::Mutex;

use peri_acp_types::compact::CompactConfig;

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn test_default_values() {
    let config = CompactConfig::default();
    assert!(config.async_compact_enabled);
    assert!((config.async_compact_threshold - 0.65).abs() < 0.001);
    assert_eq!(config.compact_user_message_max_tokens, 20_000);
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

    let config: CompactConfig = serde_json::from_str(r#"{"async_compact_threshold":0.65}"#)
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
        async_compact_threshold: 0.65,
        summary_max_tokens: 8000,
        summary_max_requests: 5,
        ..Default::default()
    };
    let json = serde_json::to_string(&config)
        .expect("to_string must accept this test fixture representation");
    assert!(json.contains("\"async_compact_threshold\""));
    assert!(!json.contains("auto_compact"));
    let deserialized: CompactConfig =
        serde_json::from_str(&json).expect("from_str must accept this test fixture representation");
    assert!((deserialized.async_compact_threshold - 0.65).abs() < 0.001);
    assert_eq!(deserialized.summary_max_tokens, 8000);
    assert_eq!(deserialized.summary_max_requests, 5);
}

#[test]
fn test_serde_partial_deserialize() {
    let json = r#"{"async_compact_threshold": 0.65}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.async_compact_threshold - 0.65).abs() < 0.001);
    assert!(config.async_compact_enabled);
    assert_eq!(config.summary_max_requests, 3);
}

#[test]
fn test_serde_empty_object() {
    let json = "{}";
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!(config.async_compact_enabled);
    assert!((config.async_compact_threshold - 0.65).abs() < 0.001);
}

#[test]
fn test_compact_user_message_max_tokens_default_and_override() {
    let config = CompactConfig::default();
    assert_eq!(config.compact_user_message_max_tokens, 20_000);
    let custom: CompactConfig = serde_json::from_str(r#"{"compact_user_message_max_tokens":4096}"#)
        .expect("from_str must accept this test fixture representation");
    assert_eq!(custom.compact_user_message_max_tokens, 4096);
    let zero: CompactConfig = serde_json::from_str(r#"{"compact_user_message_max_tokens":0}"#)
        .expect("from_str must accept this test fixture representation");
    assert_eq!(zero.compact_user_message_max_tokens, 0);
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
        async_compact_threshold: 0.65,
        ..Default::default()
    };
    config.apply_env_overrides();
    env::remove_var("COMPACT_THRESHOLD");
    assert!((config.async_compact_threshold - 0.80).abs() < 0.001);
}

#[test]
fn test_excluded_tools_are_explicit_additional_protection() {
    let config: CompactConfig = serde_json::from_str(r#"{"micro_excluded_tools":["CustomTool"]}"#)
        .expect("from_str must accept this test fixture representation");
    assert_eq!(config.excluded_tools, vec!["CustomTool"]);
    assert!(CompactConfig::default().excluded_tools.is_empty());
}

#[test]
fn test_async_compact_threshold_clamps_out_of_range() {
    // 超过硬顶 0.95 → clamp 到 0.95
    let json = r#"{"async_compact_threshold": 1.5}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.async_compact_threshold - 0.95).abs() < 0.001);

    let json = r#"{"async_compact_threshold": 0.96}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.async_compact_threshold - 0.95).abs() < 0.001);

    // 负数/非法值不再 clamp 成 0.0 病态值，回落到文档默认 0.65
    for invalid in ["-0.5", "-1.5"] {
        let json = format!(r#"{{"async_compact_threshold": {invalid}}}"#);
        let config: CompactConfig = serde_json::from_str(&json)
            .expect("from_str must accept this test fixture representation");
        assert!((config.async_compact_threshold - 0.65).abs() < 0.001);
    }
}

#[test]
fn test_async_compact_threshold_normal_values_unchanged() {
    // 合法范围内的值保持不变（显式 0.90 仍被尊重）
    let json = r#"{"async_compact_threshold": 0.90}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.async_compact_threshold - 0.90).abs() < 0.001);

    let json = r#"{"async_compact_threshold": 0.80}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.async_compact_threshold - 0.80).abs() < 0.001);

    let json = r#"{"async_compact_threshold": 0.95}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.async_compact_threshold - 0.95).abs() < 0.001);

    let json = r#"{"async_compact_threshold": 0.0}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.async_compact_threshold - 0.0).abs() < 0.001);

    let json = r#"{"async_compact_threshold": 1.0}"#;
    let config: CompactConfig =
        serde_json::from_str(json).expect("from_str must accept this test fixture representation");
    assert!((config.async_compact_threshold - 0.95).abs() < 0.001);
}

#[test]
fn test_async_compact_threshold_default_is_valid() {
    let config = CompactConfig::default();
    assert!((config.async_compact_threshold - 0.65).abs() < 0.001);
    assert!(config.async_compact_threshold >= 0.0 && config.async_compact_threshold <= 0.95);
}

#[test]
fn test_effective_async_compact_threshold_defaults_and_clamps() {
    assert!((CompactConfig::default().effective_async_compact_threshold() - 0.65).abs() < 0.001);
    let explicit = CompactConfig {
        async_compact_threshold: 0.90,
        ..Default::default()
    };
    assert!((explicit.effective_async_compact_threshold() - 0.90).abs() < 0.001);
    let clamped = CompactConfig {
        async_compact_threshold: 1.5,
        ..Default::default()
    };
    assert!((clamped.effective_async_compact_threshold() - 0.95).abs() < 0.001);
    let invalid = CompactConfig {
        async_compact_threshold: -0.5,
        ..Default::default()
    };
    assert!((invalid.effective_async_compact_threshold() - 0.65).abs() < 0.001);
}

#[test]
fn test_legacy_auto_compact_keys_are_accepted_as_aliases() {
    let config: CompactConfig =
        serde_json::from_str(r#"{"auto_compact_enabled":false,"auto_compact_threshold":0.9}"#)
            .expect("legacy auto_compact_* keys must remain readable");
    assert!(!config.async_compact_enabled);
    assert!((config.async_compact_threshold - 0.9).abs() < 0.001);

    let clamped: CompactConfig = serde_json::from_str(r#"{"auto_compact_threshold":1.5}"#)
        .expect("legacy threshold must still be clamped");
    assert!((clamped.async_compact_threshold - 0.95).abs() < 0.001);
    let invalid: CompactConfig = serde_json::from_str(r#"{"auto_compact_threshold":-0.5}"#)
        .expect("legacy invalid threshold must fall back to default");
    assert!((invalid.async_compact_threshold - 0.65).abs() < 0.001);
}

#[test]
fn test_deprecated_auto_compact_target_key_is_ignored() {
    // 废弃的目标水位键不报错，也不影响任何有效配置。
    let config: CompactConfig = serde_json::from_str(r#"{"auto_compact_target":0.5}"#)
        .expect("deprecated target key must be ignored, not rejected");
    assert!((config.async_compact_threshold - 0.65).abs() < 0.001);

    for target in ["1.5", "-0.2"] {
        let config: CompactConfig =
            serde_json::from_str(&format!(r#"{{"auto_compact_target":{target}}}"#))
                .expect("out-of-range target value must also be ignored");
        assert!((config.async_compact_threshold - 0.65).abs() < 0.001);
    }

    let config: CompactConfig =
        serde_json::from_str(r#"{"auto_compact_threshold":0.9,"auto_compact_target":0.4}"#)
            .expect("deprecated target key alongside legacy threshold must parse");
    assert!((config.async_compact_threshold - 0.9).abs() < 0.001);

    let serialized = serde_json::to_string(&config)
        .expect("to_string must accept this test fixture representation");
    assert!(!serialized.contains("auto_compact_target"));
}
