//! meta_harness 基础语义与行为策略键。

use super::*;

#[test]
fn meta_harness_defaults_to_none() {
    let cfg = AppConfig::default();
    assert_eq!(cfg.meta_harness, None);
    // 缺省不改变旧配置解析
    let json = r#"{"active_alias":"haiku"}"#;
    let parsed: AppConfig = serde_json::from_str(json).unwrap();
    assert_eq!(parsed.meta_harness, None);
    // serde roundtrip：None 不序列化该字段
    let value = serde_json::to_value(&cfg).unwrap();
    assert!(!value.as_object().unwrap().contains_key("meta_harness"));
}

#[test]
fn meta_harness_deserializes_bool_entries() {
    let json = r#"{
        "meta_harness": {
            "01_intro": true,
            "05_using_tools": false,
            "web": false,
            "workspace": true
        }
    }"#;
    let cfg: AppConfig = serde_json::from_str(json).unwrap();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(map.get("01_intro"), Some(&true));
    assert_eq!(map.get("05_using_tools"), Some(&false));
    assert_eq!(map.get("web"), Some(&false));
    assert_eq!(map.get("workspace"), Some(&true));
}

#[test]
fn meta_harness_roundtrip_preserves_values() {
    let cfg = AppConfig {
        meta_harness: Some(mh(&[
            ("01_intro", true),
            ("web", false),
            ("10_hitl", false),
        ])),
        ..Default::default()
    };
    let json = serde_json::to_string(&cfg).unwrap();
    let back: AppConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.meta_harness, cfg.meta_harness);
}

#[test]
fn meta_harness_merges_per_key() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("01_intro", true), ("web", false)])),
        ..make_global()
    };
    let workspace = AppConfig {
        meta_harness: Some(mh(&[
            ("01_intro", false),  // 同 key：workspace 覆盖 global
            ("workspace", false), // 新 key：保留并追加
        ])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    let map = global.meta_harness.unwrap();
    assert_eq!(
        map.get("01_intro"),
        Some(&false),
        "workspace 同 key 覆盖 global"
    );
    assert_eq!(map.get("workspace"), Some(&false));
    assert_eq!(map.get("web"), Some(&false), "global 其余 key 保留");
}

#[test]
fn meta_harness_false_overrides_true() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("web", true)])),
        ..make_global()
    };
    let workspace = AppConfig {
        meta_harness: Some(mh(&[("web", false)])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert_eq!(global.meta_harness.unwrap().get("web"), Some(&false));
}

#[test]
fn meta_harness_true_restores_middleware() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("web", false)])),
        ..make_global()
    };
    let workspace = AppConfig {
        meta_harness: Some(mh(&[("web", true)])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert_eq!(global.meta_harness.unwrap().get("web"), Some(&true));
}

#[test]
fn section_false_is_valid() {
    // 段落 ID + false = 显式不覆盖，合法保留（双向语义，设计 §2.1）
    let json = r#"{"meta_harness":{"01_intro":false}}"#;
    let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
    cfg.validate_meta_harness();
    assert_eq!(cfg.meta_harness.unwrap().get("01_intro"), Some(&false));
}

#[test]
fn middleware_true_is_valid() {
    // 能力名 + true = 显式恢复装配，合法保留
    let json = r#"{"meta_harness":{"web":true}}"#;
    let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
    cfg.validate_meta_harness();
    assert_eq!(cfg.meta_harness.unwrap().get("web"), Some(&true));
}

#[test]
fn board_can_be_disabled_independently_of_builtin_mcp() {
    let mut cfg: AppConfig = serde_json::from_str(r#"{"meta_harness":{"board":false}}"#).unwrap();
    cfg.validate_meta_harness();
    assert_eq!(cfg.meta_harness.unwrap().get("board"), Some(&false));
}

#[test]
fn behavior_policy_keys_are_known_and_retain_both_values() {
    use peri_acp_types::meta_harness::{PREDICTION_KEY, SESSION_TITLE_KEY};

    for enabled in [true, false] {
        let json = format!(
            r#"{{"meta_harness":{{"{SESSION_TITLE_KEY}":{enabled},"{PREDICTION_KEY}":{enabled}}}}}"#
        );
        let mut cfg: AppConfig = serde_json::from_str(&json).unwrap();
        cfg.validate_meta_harness();
        let map = cfg.meta_harness.unwrap();
        assert_eq!(map.get(SESSION_TITLE_KEY), Some(&enabled));
        assert_eq!(map.get(PREDICTION_KEY), Some(&enabled));
        assert_eq!(map.len(), 2, "行为策略键不得被当作未知键剔除");
    }
}

#[test]
fn behavior_policy_keys_reject_non_boolean_values() {
    for json in [
        r#"{"meta_harness":{"SessionTitle":"off"}}"#,
        r#"{"meta_harness":{"Prediction":0}}"#,
    ] {
        let error = serde_json::from_str::<AppConfig>(json).unwrap_err();
        assert!(
            error.to_string().contains("expected a boolean"),
            "非布尔值必须沿用既有解析错误路径：{error}"
        );
    }
}

#[test]
fn behavior_policy_keys_merge_workspace_over_global() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("SessionTitle", true), ("Prediction", false)])),
        ..make_global()
    };
    let workspace = AppConfig {
        meta_harness: Some(mh(&[("SessionTitle", false)])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    let map = global.meta_harness.unwrap();
    assert_eq!(map.get("SessionTitle"), Some(&false), "工作区覆盖全局");
    assert_eq!(map.get("Prediction"), Some(&false), "未覆盖的全局键保留");
}
