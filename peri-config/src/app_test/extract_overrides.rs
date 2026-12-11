//! 工作区覆盖提取。

use super::*;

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
