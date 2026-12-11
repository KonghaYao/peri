//! provider、模型档位与 profile serde。

use super::*;

#[test]
fn provider_models_fable_tier_and_fallback() {
    let m = ProviderModels {
        opus: "claude-opus-4-6".into(),
        sonnet: "claude-sonnet-4-6".into(),
        haiku: "claude-haiku-4-5".into(),
        fable: String::new(),
    };
    // fable 档位为空 → 回退 opus
    assert_eq!(m.model("fable"), Some("claude-opus-4-6"));
    assert_eq!(m.model("FABLE"), Some("claude-opus-4-6"));
    let m2 = ProviderModels {
        fable: "claude-fable-1-0".into(),
        ..m
    };
    assert_eq!(m2.model("fable"), Some("claude-fable-1-0"));
    assert_eq!(m2.model("opus"), Some("claude-opus-4-6"));
    assert_eq!(m2.model("sonnet"), Some("claude-sonnet-4-6"));
    assert_eq!(m2.model("haiku"), Some("claude-haiku-4-5"));
    assert_eq!(m2.model("turbo"), None);
}

#[test]
fn profile_config_defaults() {
    let p = ProfileConfig::default();
    assert_eq!(p.provider, "");
    assert_eq!(p.model, None);
    assert_eq!(p.effort, "xhigh");
    assert_eq!(p.max_tokens, 32000);
    assert!(!p.context_1m);
}

#[test]
fn profiles_serde_roundtrip_four_tiers() {
    let json = r#"{
        "fable":   { "provider": "a", "effort": "max",   "max_tokens": 64000, "context_1m": true },
        "opus":    { "provider": "a" },
        "sonnet":  {},
        "haiku":   { "provider": "b", "model": "gpt-5.6-luna", "effort": "medium", "max_tokens": 16000, "context_1m": false }
    }"#;
    let profiles: Profiles = serde_json::from_str(json).unwrap();
    assert_eq!(profiles.fable.provider, "a");
    assert_eq!(profiles.fable.effort, "max");
    assert!(profiles.fable.context_1m);
    assert_eq!(profiles.opus.effort, "xhigh"); // 缺省字段用默认
    assert_eq!(profiles.opus.max_tokens, 32000);
    assert_eq!(profiles.haiku.model.as_deref(), Some("gpt-5.6-luna"));
    // 序列化：非默认档位完整输出；全默认档位（sonnet）省略——"默认值即未填写"
    let back = serde_json::to_value(&profiles).unwrap();
    assert!(
        back.get("fable").is_some() && back.get("opus").is_some() && back.get("haiku").is_some(),
        "非默认档位必须输出"
    );
    assert!(
        back.get("sonnet").is_none(),
        "全默认档位不落盘（默认值即未填写）"
    );
    // roundtrip：省略的默认档位解析时补全，值不变
    let back_profiles: Profiles = serde_json::from_value(back).unwrap();
    assert_eq!(back_profiles, profiles);
}

#[test]
fn merge_overrides_profile_whole_replacement() {
    let mut global = AppConfig {
        profiles: Profiles {
            opus: ProfileConfig {
                effort: "high".into(),
                max_tokens: 32000,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ws = AppConfig::default();
    ws.profiles.get_mut("opus").unwrap().effort = "max".into();
    ws.profiles.get_mut("opus").unwrap().max_tokens = 64000;
    global.merge_overrides(ws);
    assert_eq!(global.profiles.opus.effort, "max");
    assert_eq!(global.profiles.opus.max_tokens, 64000);
    // 项目级未定义 fable → 保留全局
    assert_eq!(global.profiles.fable.effort, "xhigh");
}

#[test]
fn serde_deprecated_fields_absorbed_into_extra() {
    let json = r#"{"active_alias":"opus","active_provider_id":"a","thinking":{"enabled":true,"effort":"high"},"context_1m":true,"providers":[]}"#;
    let cfg: AppConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.active_alias, "opus");
    assert!(cfg.extra.contains_key("active_provider_id"));
    assert!(cfg.extra.contains_key("thinking"));
    assert!(cfg.extra.contains_key("context_1m"));
}
