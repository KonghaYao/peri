//! 已移除键、重复段与 profile 槽位校验。

use super::*;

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
