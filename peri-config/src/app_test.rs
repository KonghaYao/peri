use std::collections::HashMap;

use peri_acp_types::meta_harness::{BUILTIN_INSTANCE_POLICY_KEYS, MIDDLEWARE_NAMES};

use super::unknown_profile_slots_in;
use super::warn_unknown_profile_slots;
use super::AppConfig;
use super::PeriConfig;
use super::ProfileConfig;
use super::Profiles;
use super::ProviderAuthConfig;
use super::ProviderConfig;
use super::ProviderModels;

#[test]
fn removed_skills_dir_keys_are_only_opaque_unknown_fields() {
    let baseline: AppConfig = serde_json::from_value(serde_json::json!({})).unwrap();
    let serialized = serde_json::to_value(&baseline).unwrap();
    assert!(serialized.get("skills_dir").is_none());
    assert!(serialized.get("skillsDir").is_none());
    for key in ["skills_dir", "skillsDir"] {
        let parsed: AppConfig =
            serde_json::from_value(serde_json::json!({key: "/obsolete/skills"})).unwrap();
        assert_eq!(parsed.extra[key], "/obsolete/skills");
        let mut known_fields = parsed.clone();
        known_fields.extra.clear();
        assert_eq!(known_fields, baseline);
        let mut merged = baseline.clone();
        merged.merge_overrides(parsed);
        let extracted = merged.extract_overrides(&baseline);
        assert_eq!(extracted.extra[key], "/obsolete/skills");
        merged.extra.clear();
        assert_eq!(merged, baseline);
    }
}

/// 「已知 MetaHarness 键全集」= 链槽位名 ∪ builtin 旧策略键（兼容 adapter）∪ v5 能力名。
///
/// 测试用它构造「全关」输入：三张表都进入关闭集，保险丝判定面缺项即失败。
fn all_known_middleware_keys() -> Vec<&'static str> {
    MIDDLEWARE_NAMES
        .iter()
        .chain(BUILTIN_INSTANCE_POLICY_KEYS.iter())
        .copied()
        .chain(
            peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES
                .iter()
                .map(|capability| capability.name),
        )
        .collect()
}

#[test]
fn all_disabled_detects_canonical_and_legacy_capability_switches() {
    let middleware = MIDDLEWARE_NAMES
        .iter()
        .map(|name| ((*name).to_owned(), false));
    for switches in [
        peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES
            .iter()
            .map(|capability| capability.name)
            .collect::<Vec<_>>(),
        peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES
            .iter()
            .map(|capability| capability.legacy_policy_key)
            .collect::<Vec<_>>(),
    ] {
        let mut map: HashMap<String, bool> = middleware.clone().collect();
        map.extend(switches.into_iter().map(|name| (name.to_owned(), false)));
        assert!(super::all_middleware_disabled(&map));
        map.insert("web".to_owned(), true);
        map.insert("WebMiddleware".to_owned(), true);
        assert!(!super::all_middleware_disabled(&map));
    }
}

fn make_global() -> AppConfig {
    AppConfig {
        active_alias: "sonnet".to_string(),
        providers: vec![ProviderConfig {
            id: "openai-1".to_string(),
            provider_type: "openai".to_string(),
            api_key: "sk-global".to_string(),
            ..Default::default()
        }],
        profiles: Profiles {
            sonnet: ProfileConfig {
                effort: "medium".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        language: Some("zh".to_string()),
        ..Default::default()
    }
}

#[test]
fn test_merge_workspace_default_preserves_most_fields() {
    let mut global = make_global();
    let workspace = AppConfig::default();
    global.merge_overrides(workspace);
    assert_eq!(global.active_alias, "sonnet");
    assert_eq!(global.providers.len(), 1);
    assert_eq!(global.profiles.sonnet.effort, "medium");
}

#[test]
fn test_merge_workspace_complete_overrides_all() {
    let mut global = make_global();
    let workspace = AppConfig {
        active_alias: "opus".to_string(),
        providers: vec![ProviderConfig {
            id: "anthro-1".to_string(),
            provider_type: "anthropic".to_string(),
            api_key: "sk-ws".to_string(),
            ..Default::default()
        }],
        language: Some("en".to_string()),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert_eq!(global.active_alias, "opus");
    assert_eq!(global.providers.len(), 1);
    assert_eq!(global.providers[0].provider_type, "anthropic");
    assert_eq!(global.language, Some("en".to_string()));
    assert_eq!(global.profiles.sonnet.effort, "medium");
}

#[test]
fn test_merge_providers_empty_array_does_not_override() {
    let mut global = make_global();
    let workspace = AppConfig {
        providers: vec![],
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert_eq!(global.providers.len(), 1);
    assert_eq!(global.providers[0].api_key, "sk-global");
}

#[test]
fn test_merge_workspace_provider_inherits_global_api_key_by_id() {
    let mut global = make_global();
    let workspace = AppConfig {
        providers: vec![
            ProviderConfig {
                id: "openai-1".to_string(),
                provider_type: "openai".to_string(),
                ..Default::default()
            },
            ProviderConfig {
                id: "ws-only".to_string(),
                api_key: "sk-ws".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert_eq!(global.providers[0].api_key, "sk-global");
    assert_eq!(global.providers[1].api_key, "sk-ws");
}

#[test]
fn test_merge_workspace_provider_does_not_inherit_api_key_across_endpoints() {
    let mut global = make_global();
    let workspace = AppConfig {
        providers: vec![ProviderConfig {
            id: "openai-1".to_string(),
            provider_type: "openai".to_string(),
            base_url: "https://proxy.example.test/v1".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert!(
        global.providers[0].api_key.is_empty(),
        "同 id 但 endpoint 不同不得继承全局密钥"
    );
    assert_eq!(
        global.providers[0].base_url,
        "https://proxy.example.test/v1"
    );
}

#[test]
fn test_merge_workspace_provider_does_not_inherit_api_key_across_types() {
    let mut global = make_global();
    let workspace = AppConfig {
        providers: vec![ProviderConfig {
            id: "openai-1".to_string(),
            provider_type: "anthropic".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert!(
        global.providers[0].api_key.is_empty(),
        "同 id 但 provider type 不同不得继承全局密钥"
    );
}

#[test]
fn test_merge_workspace_provider_does_not_inherit_api_key_across_auth_modes() {
    let mut global = make_global();
    global.providers[0].provider_type = "openai_responses".to_string();
    global.providers[0].base_url = "https://api.openai.com/v1/responses".to_string();
    global.providers[0].auth = Some(ProviderAuthConfig::ApiKey);
    let workspace = AppConfig {
        providers: vec![ProviderConfig {
            id: "openai-1".to_string(),
            provider_type: "openai_responses".to_string(),
            base_url: "https://api.openai.com/v1/responses".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert!(
        global.providers[0].api_key.is_empty(),
        "同 id 但 auth 上下文不同不得继承全局密钥"
    );
}

#[test]
fn test_merge_workspace_chatgpt_plan_does_not_inherit_api_key() {
    let mut global = make_global();
    global.providers[0].provider_type = "openai_responses".to_string();
    global.providers[0].base_url = "https://api.openai.com/v1/responses".to_string();
    global.providers[0].auth = Some(ProviderAuthConfig::ApiKey);
    let workspace = AppConfig {
        providers: vec![ProviderConfig {
            id: "openai-1".to_string(),
            provider_type: "openai_responses".to_string(),
            base_url: "https://api.openai.com/v1/responses".to_string(),
            auth: Some(ProviderAuthConfig::ChatGptPlan {
                store: std::path::PathBuf::from("/tmp/peri-credentials"),
                account: "account".to_string(),
                subject: "subject".to_string(),
                client_id: "client".to_string(),
            }),
            ..Default::default()
        }],
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert!(
        global.providers[0].api_key.is_empty(),
        "ChatGPT plan 必须以空 apiKey 表示，不能继承 API key"
    );
}

#[test]
fn test_merge_single_field_override() {
    let mut global = make_global();
    let workspace = AppConfig {
        active_alias: "haiku".to_string(),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert_eq!(global.active_alias, "haiku");
    assert_eq!(global.providers.len(), 1);
    assert_eq!(global.providers[0].api_key, "sk-global");
}

#[test]
fn test_merge_env_override() {
    let mut global = AppConfig {
        env: Some(HashMap::from([("FOO".to_string(), "bar".to_string())])),
        ..make_global()
    };
    let workspace = AppConfig {
        env: Some(HashMap::from([("BAZ".to_string(), "qux".to_string())])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    let env = global.env.unwrap();
    assert!(!env.contains_key("FOO"));
    assert_eq!(env.get("BAZ"), Some(&"qux".to_string()));
}

#[test]
fn test_merge_json_workspace_overrides_single_field() {
    let mut global = make_global(); // active_alias: "sonnet"
    let json = r#"{"active_alias":"haiku"}"#;
    let workspace: AppConfig = serde_json::from_str(json).unwrap();
    global.merge_overrides(workspace);
    assert_eq!(global.active_alias, "haiku");
    // show_cache_warning: workspace 未显式设置（None）→ 保留全局值，不被默认覆盖
    assert_eq!(global.show_cache_warning, None);
    // Other fields preserved from global
    assert_eq!(global.providers.len(), 1);
    assert_eq!(global.profiles.sonnet.effort, "medium");
}

#[test]
fn test_merge_workspace_not_set_preserves_global_cache_warning() {
    let mut global = make_global();
    global.show_cache_warning = Some(true);
    // workspace 只设置 active_alias，未写 show_cache_warning
    let json = r#"{"active_alias":"haiku"}"#;
    let workspace: AppConfig = serde_json::from_str(json).unwrap();
    global.merge_overrides(workspace);
    assert_eq!(
        global.show_cache_warning,
        Some(true),
        "workspace 未设置时不应覆盖全局 true"
    );
}

#[test]
fn test_merge_workspace_explicit_false_overrides_global_true() {
    let mut global = make_global();
    global.show_cache_warning = Some(true);
    let json = r#"{"show_cache_warning":false}"#;
    let workspace: AppConfig = serde_json::from_str(json).unwrap();
    global.merge_overrides(workspace);
    assert_eq!(
        global.show_cache_warning,
        Some(false),
        "workspace 显式 false 应覆盖全局 true"
    );
}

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

// ─── meta_harness（设计 §2.1）───────────────────────────────────────────────

fn mh(entries: &[(&str, bool)]) -> HashMap<String, bool> {
    entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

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

#[test]
fn unknown_key_warns_and_is_ignored() {
    let json = r#"{"meta_harness":{"NotAMiddleware":false,"01_intro":true}}"#;
    let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert!(!map.contains_key("NotAMiddleware"), "未知 key 被移除");
    assert_eq!(map.get("01_intro"), Some(&true), "已知 key 保留");
}

#[test]
fn legacy_and_v5_capability_keys_are_both_valid_meta_harness_keys() {
    // 旧键保留为确定性映射 adapter（#409 §8.6），v5 能力名是开关身份。
    let json = r#"{"meta_harness":{"web":false,"WorkspaceMiddleware":false,"WorkflowMiddleware":true,"unknown":false}}"#;
    let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(map.get("web"), Some(&false), "v5 能力名必须保留");
    assert_eq!(
        map.get("WorkspaceMiddleware"),
        Some(&false),
        "旧键必须映射到 workspace，不能 silent no-op"
    );
    assert_eq!(map.get("WorkflowMiddleware"), Some(&true));
    assert!(!map.contains_key("unknown"));

    let mapped = peri_acp_types::builtin_mcp::capability_of_switch("WorkspaceMiddleware").unwrap();
    assert_eq!(mapped.name, "workspace");
}

#[test]
fn unknown_key_only_in_workspace_is_ignored_on_merge() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("01_intro", true)])),
        ..make_global()
    };
    // workspace 经 load_from 已校验，未知 key 不存在；merge 本身只做逐 key 覆盖
    let workspace = AppConfig {
        meta_harness: Some(mh(&[("01_intro", false)])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    assert_eq!(global.meta_harness.unwrap().get("01_intro"), Some(&false));
}

#[test]
fn env_still_replaces_whole_map() {
    // 对照：meta_harness 逐 key 合并是专属特例，env 仍整体覆盖
    let mut global = AppConfig {
        env: Some(HashMap::from([("FOO".to_string(), "bar".to_string())])),
        meta_harness: Some(mh(&[("01_intro", true), ("web", false)])),
        ..make_global()
    };
    let workspace = AppConfig {
        env: Some(HashMap::from([("BAZ".to_string(), "qux".to_string())])),
        meta_harness: Some(mh(&[("01_intro", false)])),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    let env = global.env.unwrap();
    assert!(!env.contains_key("FOO"), "env 整体覆盖，global FOO 消失");
    assert_eq!(env.get("BAZ"), Some(&"qux".to_string()));
    let mh_map = global.meta_harness.unwrap();
    assert_eq!(mh_map.get("01_intro"), Some(&false));
    assert_eq!(
        mh_map.get("web"),
        Some(&false),
        "meta_harness 逐 key 合并，global key 保留"
    );
}

#[test]
fn meta_harness_project_none_preserves_global() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("01_intro", true)])),
        ..make_global()
    };
    let workspace = AppConfig::default(); // meta_harness = None
    global.merge_overrides(workspace);
    assert_eq!(global.meta_harness.unwrap().get("01_intro"), Some(&true));
}

#[test]
fn meta_harness_project_empty_does_not_delete_global_keys() {
    let mut global = AppConfig {
        meta_harness: Some(mh(&[("01_intro", true), ("web", false)])),
        ..make_global()
    };
    // workspace 显式空 map：不提供删除语义，global key 全部保留
    let workspace = AppConfig {
        meta_harness: Some(HashMap::new()),
        ..Default::default()
    };
    global.merge_overrides(workspace);
    let map = global.meta_harness.unwrap();
    assert_eq!(map.get("01_intro"), Some(&true));
    assert_eq!(map.get("web"), Some(&false));
}

#[test]
fn meta_harness_empty_map_kept_as_some() {
    // serde roundtrip 不隐式改写用户配置：空 map 保留为 Some(empty)
    let json = r#"{"meta_harness":{}}"#;
    let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
    cfg.validate_meta_harness();
    assert_eq!(cfg.meta_harness, Some(HashMap::new()));
}

#[test]
fn all_middleware_false_is_kept_but_warns() {
    // [回归保险丝] 全部 middleware=false = 功能全关（疑似配置污染，曾真实发生：
    // 项目级配置被写入全 false 后经 load() 合并透传写回全局配置）。
    // 校验语义与设计 §2.1 一致：warn 不 fail、不改变值——但必须显著告警。
    //
    // v4-part-2 A7：判定面是「链槽位名 ∪ builtin 实例策略键」两表并集，因此夹具
    // 也按并集构造（否则 builtin 策略键缺失 ⇒ 保险丝不触发，测试名与事实背离）。
    let keys = all_known_middleware_keys();
    let entries: Vec<(&str, bool)> = keys.iter().map(|name| (*name, false)).collect();
    let mut cfg = AppConfig {
        meta_harness: Some(mh(&entries)),
        ..Default::default()
    };
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.expect("全 false 保留（warn 不 fail）");
    assert_eq!(map.len(), keys.len(), "两表并集个键全部保留");
    assert!(keys.iter().all(|n| map.get(*n) == Some(&false)));
}

#[test]
fn partial_middleware_false_does_not_trigger_fuse() {
    // 只关一个 middleware（文档示例场景）不触发保险丝
    let mut cfg = AppConfig {
        meta_harness: Some(mh(&[("web", false)])),
        ..Default::default()
    };
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(map.get("web"), Some(&false));
    assert_eq!(map.len(), 1);
}

#[test]
fn all_middleware_false_plus_section_keys_still_triggers_fuse() {
    // 全 false + 段落 key 混合：middleware 面仍是全关，保险丝照常触发
    let keys = all_known_middleware_keys();
    let mut entries: Vec<(&str, bool)> = keys.iter().map(|name| (*name, false)).collect();
    entries.push(("01_intro", true));
    let mut cfg = AppConfig {
        meta_harness: Some(mh(&entries)),
        ..Default::default()
    };
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(map.get("01_intro"), Some(&true));
}

/// v5 能力名是 builtin 关闭的已知键；旧 `*Middleware` key 已退役。
#[test]
fn capability_names_are_known_meta_harness_keys() {
    let entries: Vec<(&str, bool)> = peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES
        .iter()
        .map(|capability| (capability.name, false))
        .collect();
    let mut cfg = AppConfig {
        meta_harness: Some(mh(&entries)),
        ..Default::default()
    };
    cfg.validate_meta_harness();
    let map = cfg.meta_harness.unwrap();
    assert_eq!(
        map.len(),
        peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES.len(),
        "能力名全部保留"
    );
    for capability in peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES {
        assert_eq!(
            map.get(capability.name),
            Some(&false),
            "{} 是已知键，必须保留",
            capability.name
        );
        assert!(
            !MIDDLEWARE_NAMES.contains(&capability.name),
            "{} 不应在链槽位名表内",
            capability.name
        );
    }
}

#[test]
fn retired_meta_harness_keys_are_ignored() {
    for enabled in [true, false] {
        let mut cfg = AppConfig {
            meta_harness: Some(mh(&[
                ("15_channel", enabled),
                ("AgentDefineMiddleware", enabled),
                ("FilesystemMiddleware", enabled),
                ("TerminalMiddleware", enabled),
                ("GitWatchMiddleware", enabled),
                ("WorkspaceMiddleware", enabled),
                ("01_intro", true),
            ])),
            ..Default::default()
        };
        cfg.validate_meta_harness();
        assert_eq!(
            cfg.meta_harness.unwrap(),
            mh(&[("01_intro", true), ("WorkspaceMiddleware", enabled)]),
            "未知旧键整体丢弃；builtin 旧键保留为能力映射 adapter"
        );
    }
}

// ─── extract_overrides（与 merge_overrides 严格互逆，分层写回契约）─────────

/// roundtrip 恒等式：merge(global, extract(merge(global, ws), global)) == merge(global, ws)
fn assert_roundtrip(global: &AppConfig, ws: &AppConfig) {
    let mut merged = global.clone();
    merged.merge_overrides(ws.clone());
    let extracted = merged.extract_overrides(global);
    let mut back = global.clone();
    back.merge_overrides(extracted);
    assert_eq!(
        back, merged,
        "extract 必须与 merge 严格互逆（分层写回 roundtrip 破坏）"
    );
}

#[test]
fn extract_overrides_roundtrip_providers_and_alias() {
    let global = AppConfig {
        active_alias: "sonnet".into(),
        providers: vec![serde_json::from_value(serde_json::json!({
            "id": "g1", "type": "openai", "apiKey": "sk-global"
        }))
        .unwrap()],
        ..Default::default()
    };
    // 工作区只覆盖 provider（active_alias 保持全局值）
    let ws = AppConfig {
        providers: vec![serde_json::from_value(serde_json::json!({
            "id": "w1", "type": "anthropic", "apiKey": "sk-workspace"
        }))
        .unwrap()],
        ..Default::default()
    };
    assert_roundtrip(&global, &ws);

    // 工作区把 active_alias 改回与全局相同 → 仍收录（分层豁免：解析期缺省
    // "opus" 与未声明不可区分，恒收录保证 roundtrip）
    let ws2 = AppConfig {
        active_alias: "sonnet".into(),
        ..Default::default()
    };
    let mut merged = global.clone();
    merged.merge_overrides(ws2.clone());
    let extracted = merged.extract_overrides(&global);
    assert_eq!(
        extracted.active_alias, "sonnet",
        "active_alias 恒收录（豁免分层）"
    );
    assert_roundtrip(&global, &ws2);
}

#[test]
fn extract_overrides_strips_inherited_api_key_but_keeps_workspace_key() {
    let global = make_global();
    let mut merged = global.clone();
    merged.providers[0].name = Some("Global".to_string());
    merged.providers.push(ProviderConfig {
        id: "ws-only".to_string(),
        provider_type: "anthropic".to_string(),
        api_key: "sk-ws".to_string(),
        ..Default::default()
    });

    let extracted = merged.extract_overrides(&global);
    assert_eq!(extracted.providers[0].api_key, "");
    assert_eq!(extracted.providers[0].name.as_deref(), Some("Global"));
    assert_eq!(extracted.providers[1].api_key, "sk-ws");

    let mut back = global.clone();
    back.merge_overrides(extracted);
    assert_eq!(back, merged, "剥离凭据后读取必须还原生效配置");
}

#[test]
fn extract_overrides_drops_key_when_binding_context_changes() {
    let global = make_global();
    let mut merged = global.clone();
    merged.providers[0].base_url = "https://proxy.example.test/v1".to_string();

    let extracted = merged.extract_overrides(&global);
    assert_eq!(
        extracted.providers[0].api_key, "",
        "全局同值密钥不得写进工作区"
    );
    assert_eq!(
        extracted.providers[0].base_url,
        "https://proxy.example.test/v1"
    );

    let mut back = global.clone();
    back.merge_overrides(extracted);
    assert!(
        back.providers[0].api_key.is_empty(),
        "endpoint 改写后不得回填全局密钥"
    );
    assert_eq!(back.providers[0].base_url, "https://proxy.example.test/v1");
}

#[test]
fn extract_overrides_keeps_workspace_api_key_override() {
    let global = make_global();
    let mut merged = global.clone();
    merged.providers[0].api_key = "sk-ws-override".to_string();

    let extracted = merged.extract_overrides(&global);
    assert_eq!(extracted.providers[0].api_key, "sk-ws-override");

    let mut back = global.clone();
    back.merge_overrides(extracted);
    assert_eq!(back, merged);
}

#[test]
fn extract_overrides_roundtrip_profiles() {
    let global = AppConfig {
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
    assert_roundtrip(&global, &ws);

    // 工作区档位与全局相同 → extract 剔除该档位
    let mut ws_same = AppConfig::default();
    ws_same.profiles.get_mut("opus").unwrap().effort = "high".into();
    let mut merged = global.clone();
    merged.merge_overrides(ws_same);
    let extracted = merged.extract_overrides(&global);
    assert_eq!(
        extracted.profiles.opus,
        ProfileConfig::default(),
        "与全局相同的档位应剔除"
    );
}

#[test]
fn extract_overrides_roundtrip_meta_harness_and_extra() {
    let global = AppConfig {
        meta_harness: Some(mh(&[("01_intro", true), ("web", false)])),
        extra: {
            let mut m = serde_json::Map::new();
            m.insert("legacy_a".into(), serde_json::json!(1));
            m
        },
        ..Default::default()
    };
    let ws = AppConfig {
        // 01_intro 与全局同值（true）、WorkspaceMiddleware 为工作区新增
        meta_harness: Some(mh(&[("01_intro", true), ("workspace", false)])),
        ..Default::default()
    };
    assert_roundtrip(&global, &ws);

    // 逐 key 差异：与全局同值 key 剔除，新增 key 保留
    let mut merged = global.clone();
    merged.merge_overrides(ws);
    let extracted = merged.extract_overrides(&global);
    let mh = extracted.meta_harness.as_ref().unwrap();
    assert!(!mh.contains_key("01_intro"), "与全局同值 key 应剔除");
    assert!(mh.contains_key("workspace"));
    assert!(!mh.contains_key("web"), "全局 key 不收录");
    assert_eq!(mh.len(), 1);
    assert_roundtrip(
        &global,
        &AppConfig {
            meta_harness: extracted.meta_harness.clone(),
            ..Default::default()
        },
    );
}

#[test]
fn extract_overrides_global_only_roundtrip() {
    // 工作区为空（未声明任何字段）：extract 后 merged 不变
    let global = AppConfig {
        active_alias: "opus".into(),
        language: Some("zh".into()),
        ..Default::default()
    };
    assert_roundtrip(&global, &AppConfig::default());

    // 空工作区 extract 结果：仅 active_alias（分层豁免字段，恒收录）
    let merged = global.clone();
    let extracted = merged.extract_overrides(&global);
    let expected = AppConfig {
        active_alias: "opus".into(),
        ..Default::default()
    };
    assert_eq!(extracted, expected);
}

/// [回归测试] 旧配置里已删除的 compact 键必须被识别（本次 L4 迁移诊断），
/// 新配置与无关文档保持静默——不静默换语义，也不误报。
#[test]
fn removed_compact_keys_are_reported_once_and_only_when_present() {
    let legacy = serde_json::json!({
        "config": { "compact": { "ptl_max_retries": 5, "summary_max_tokens": 8000 } }
    });
    assert_eq!(
        super::legacy_compact_keys_in(&legacy),
        vec!["ptl_max_retries"]
    );

    for silent in [
        serde_json::json!({ "config": { "compact": { "summary_max_tokens": 8000 } } }),
        serde_json::json!({ "config": {} }),
        serde_json::json!({}),
        serde_json::json!({ "config": { "compact": 7 } }),
    ] {
        assert!(
            super::legacy_compact_keys_in(&silent).is_empty(),
            "无旧键的文档不得产生迁移诊断：{silent}"
        );
    }
}

#[test]
fn duplicate_meta_harness_sections_are_rejected_before_freeze() {
    let error = serde_json::from_str::<super::AppConfig>(
        r#"{"meta_harness":{"13_skills":true,"13_skills":false}}"#,
    )
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("duplicate meta_harness key '13_skills'"));
}

/// [回归测试] 未知 `profiles.*` 槽名必须可见：类型化模型只认四个固定槽，
/// 其余键被 serde 丢弃；诊断只列键名，不返回值（避免把凭据写进日志）。
#[test]
fn unknown_profile_slots_are_reported_without_values() {
    let document = serde_json::json!({
        "config": {
            "profiles": {
                "sonnet": { "provider": "p", "model": "m" },
                "custom": { "provider": "p", "model": "m", "apiKey": "must-not-be-logged" }
            }
        }
    });
    assert_eq!(
        unknown_profile_slots_in(&document),
        vec!["custom".to_owned()]
    );

    let config: PeriConfig = serde_json::from_value(document.clone()).unwrap();
    assert!(
        config.config.profiles.get("custom").is_none(),
        "未知槽不得进入类型化配置"
    );
    assert_eq!(config.config.profiles.sonnet.model.as_deref(), Some("m"));
    let reported = unknown_profile_slots_in(&document).join(", ");
    assert!(!reported.contains("must-not-be-logged"));
    // 诊断入口不拒收文档，只发一条 warn。
    warn_unknown_profile_slots(&document);

    for silent in [
        serde_json::json!({ "config": { "profiles": { "opus": { "model": "m" } } } }),
        serde_json::json!({ "config": {} }),
        serde_json::json!({}),
        serde_json::json!({ "config": { "profiles": 7 } }),
    ] {
        assert!(
            unknown_profile_slots_in(&silent).is_empty(),
            "无未知槽的文档不得产生诊断：{silent}"
        );
    }
}

/// 同一份 `Profiles` 投影：只有声明非默认值的固定槽参与路由/预检。
#[test]
fn configured_profiles_follow_the_fixed_slots_in_canonical_order() {
    let profiles: Profiles = serde_json::from_value(serde_json::json!({
        "sonnet": { "provider": "p", "model": "m" },
        "custom": { "provider": "p", "model": "m" }
    }))
    .unwrap();
    assert_eq!(
        profiles
            .configured()
            .map(|(alias, _)| alias)
            .collect::<Vec<_>>(),
        vec!["sonnet"]
    );
    assert_eq!(Profiles::ALL, ["fable", "opus", "sonnet", "haiku"]);
}
