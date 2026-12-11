//! 全局/工作区配置合并。

use super::*;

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
