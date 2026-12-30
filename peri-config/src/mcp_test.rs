use std::collections::{BTreeMap, HashMap};

use super::parse_project;
use super::McpCachePolicy;
use super::McpConfigError;
use super::MCP_BUILTIN_ENV;
use super::MCP_CACHE_ENV;

#[test]
fn global_mcp_path_is_settings_sibling() {
    let settings = std::path::Path::new("/home/user/.peri/settings.json");
    assert_eq!(
        super::global_mcp_path(settings),
        std::path::PathBuf::from("/home/user/.peri/.mcp.json")
    );
}

#[test]
fn settings_mcp_fields_are_ignored_by_project_parser() {
    let settings_shape = serde_json::json!({
        "config": {
            "mcpServers": {"chosen": {"command": "echo"}},
            "mcpCache": false
        },
        "mcpServers": {"legacy": {"command": "uvx"}}
    });
    // `.mcp.json` schema 只读顶层；settings 嵌套字段是未知键，被忽略而非报错。
    let parsed = super::parse_project(&settings_shape).unwrap();
    assert!(parsed.mcp_servers.contains_key("legacy"));
    assert!(!parsed.mcp_servers.contains_key("chosen"));
    assert_eq!(parsed.mcp_cache, None);
}

#[test]
fn cache_policy_parses_environment_and_disable_wins() {
    let empty = BTreeMap::new();
    let mut environment = BTreeMap::from([(MCP_CACHE_ENV.to_string(), " ON ".to_string())]);
    let result = super::resolve(
        &serde_json::json!({"mcpCache": true}),
        &serde_json::json!({"mcpCache": false}),
        &HashMap::new(),
        &environment,
    )
    .unwrap();
    assert_eq!(result.mcp_cache, Some(false));
    assert_eq!(
        McpCachePolicy::from_setting(result.mcp_cache),
        McpCachePolicy::Disabled
    );

    environment.insert(MCP_CACHE_ENV.to_string(), "invalid-secret".to_string());
    assert!(matches!(
        super::resolve(
            &serde_json::json!({}),
            &serde_json::json!({}),
            &HashMap::new(),
            &environment
        ),
        Err(McpConfigError::InvalidCacheEnvironment)
    ));
    assert_eq!(
        super::resolve(
            &serde_json::json!({}),
            &serde_json::json!({}),
            &HashMap::new(),
            &empty
        )
        .unwrap()
        .mcp_cache,
        None
    );
}

#[test]
fn builtin_switch_disables_only_for_off_and_zero() {
    assert!(super::builtin_enabled(&BTreeMap::new()));
    for value in ["off", " OFF ", "0"] {
        assert!(!super::builtin_enabled(&BTreeMap::from([(
            MCP_BUILTIN_ENV.to_string(),
            value.to_string(),
        )])));
    }
    for value in ["on", "false", "", "unknown"] {
        assert!(super::builtin_enabled(&BTreeMap::from([(
            MCP_BUILTIN_ENV.to_string(),
            value.to_string(),
        )])));
    }
}

#[test]
fn builtin_assembly_mode_distinguishes_legacy_and_single_exit() {
    use peri_acp_types::builtin_mcp::BuiltinAssemblyMode;

    assert_eq!(
        super::builtin_assembly_mode(&BTreeMap::new()),
        BuiltinAssemblyMode::SingleExit
    );
    for (setting, expected) in [
        ("legacy", BuiltinAssemblyMode::LegacyInstances),
        ("V4", BuiltinAssemblyMode::LegacyInstances),
        ("v5", BuiltinAssemblyMode::SingleExit),
        ("off", BuiltinAssemblyMode::Disabled),
    ] {
        assert_eq!(
            super::builtin_assembly_mode(&BTreeMap::from([(
                MCP_BUILTIN_ENV.to_string(),
                setting.to_string()
            )])),
            expected
        );
    }
}

#[test]
fn plugin_servers_are_namespaced_and_deduplicated_against_manual_servers() {
    assert_eq!(
        super::plugin_server_name("sample", "search"),
        "plugin:sample:search"
    );
    let shared = serde_json::json!({
        "mcpServers": {"manual": {"command": "echo", "args": ["same"]}}
    });
    let plugins = HashMap::from([
        (
            "plugin:sample:duplicate".to_string(),
            serde_json::from_value(serde_json::json!({
                "command": "echo", "args": ["same"]
            }))
            .unwrap(),
        ),
        (
            "plugin:sample:distinct".to_string(),
            serde_json::from_value(serde_json::json!({"command": "other"})).unwrap(),
        ),
    ]);
    let projection =
        super::resolve(&shared, &serde_json::json!({}), &plugins, &BTreeMap::new()).unwrap();
    assert!(!projection
        .mcp_servers
        .contains_key("plugin:sample:duplicate"));
    assert!(projection
        .mcp_servers
        .contains_key("plugin:sample:distinct"));
}

#[test]
fn project_config_rejects_non_boolean_cache_and_invalid_credentials() {
    assert!(super::parse_project(&serde_json::json!({"mcpCache": "false"})).is_err());
    let invalid_credentials = serde_json::json!({
        "mcpServers": {
            "http": {
                "url": "https://example.test",
                "oauth": {"clientSecret": 123}
            }
        }
    });
    assert!(super::parse_project(&invalid_credentials).is_err());
}

#[test]
fn parsing_errors_identify_invalid_fields() {
    for (document, field) in [
        (serde_json::json!({"mcpCache": "hidden-value"}), "mcpCache"),
        (
            serde_json::json!({"mcpServers": {"server": {"env": "hidden-value"}}}),
            "env",
        ),
    ] {
        let error = parse_project(&document).unwrap_err();
        let diagnostic = format!("{error} {error:?}");
        assert!(
            diagnostic.contains(field) || diagnostic.contains("hidden-value"),
            "{error:?}"
        );
    }
}

/// dynamic 是配置字段：global / project / plugin / 覆盖合并均不得丢失。
#[test]
fn dynamic_flag_survives_global_project_and_plugin_merge() {
    let global = serde_json::json!({
        "mcpServers": {
            "global_dynamic": {"command": "echo", "dynamic": true},
            "shared": {"command": "global", "dynamic": true}
        }
    });
    let project = serde_json::json!({
        "mcpServers": {
            "project_dynamic": {"url": "https://example.test/mcp", "dynamic": true},
            "shared": {"command": "project", "dynamic": true}
        }
    });
    let plugin: peri_acp_types::plugin::McpServerConfig =
        serde_json::from_value(serde_json::json!({"command": "plugin", "dynamic": true})).unwrap();
    let plugins = HashMap::from([("plugin:sample:lazy".to_string(), plugin)]);

    let merged = super::resolve(&global, &project, &plugins, &BTreeMap::new()).unwrap();
    assert!(merged.mcp_servers["global_dynamic"].dynamic);
    assert!(merged.mcp_servers["project_dynamic"].dynamic);
    assert!(merged.mcp_servers["plugin:sample:lazy"].dynamic);
    assert!(merged.mcp_servers["shared"].dynamic);
}

/// dynamic = true 与 system_mcp = true 在合并准入期按 server 名拒绝。
#[test]
fn dynamic_with_system_mcp_is_rejected_with_server_name() {
    let conflict = || {
        serde_json::json!({
            "mcpServers": {
                "conflict": {"command": "echo", "dynamic": true, "system_mcp": true}
            }
        })
    };
    for (global, project) in [
        (conflict(), serde_json::json!({})),
        (serde_json::json!({}), conflict()),
    ] {
        let error = super::resolve(&global, &project, &HashMap::new(), &BTreeMap::new())
            .expect_err("system MCP 不得改为延迟连接");
        let diagnostic = format!("{error}");
        assert!(
            diagnostic.contains("conflict"),
            "必须定位到 server 名: {diagnostic}"
        );
        assert!(
            diagnostic.contains("dynamic = true cannot be combined with system_mcp = true"),
            "{diagnostic}"
        );
    }

    let plugin: peri_acp_types::plugin::McpServerConfig = serde_json::from_value(
        serde_json::json!({"command": "echo", "dynamic": true, "system_mcp": true}),
    )
    .unwrap();
    let plugins = HashMap::from([("plugin:sample:conflict".to_string(), plugin)]);
    let error = super::resolve(
        &serde_json::json!({}),
        &serde_json::json!({}),
        &plugins,
        &BTreeMap::new(),
    )
    .expect_err("插件来源同样拒绝");
    let diagnostic = format!("{error}");
    assert!(
        diagnostic.contains("plugin:sample:conflict"),
        "必须定位到插件 server 键: {diagnostic}"
    );
    assert!(
        diagnostic.contains("dynamic = true cannot be combined with system_mcp = true"),
        "{diagnostic}"
    );
}

/// 插件 dynamic 配置与内容相同的 eager 手动配置不是重复项，不得被 hash 去重丢弃。
#[test]
fn dynamic_plugin_config_is_not_deduplicated_against_eager_manual_server() {
    let manual = serde_json::json!({"mcpServers": {"manual": {"command": "echo"}}});
    let plugin: peri_acp_types::plugin::McpServerConfig =
        serde_json::from_value(serde_json::json!({"command": "echo", "dynamic": true})).unwrap();
    let plugins = HashMap::from([("plugin:sample:lazy".to_string(), plugin)]);

    let merged =
        super::resolve(&manual, &serde_json::json!({}), &plugins, &BTreeMap::new()).unwrap();
    assert!(
        merged.mcp_servers.contains_key("plugin:sample:lazy"),
        "dynamic 差异必须保留"
    );
    assert!(merged.mcp_servers["plugin:sample:lazy"].dynamic);
}

fn hash_config(value: serde_json::Value) -> peri_acp_types::plugin::McpServerConfig {
    serde_json::from_value(value).expect("测试配置必须可解析")
}

/// 字段名 tag 让不同字段上的裸布尔值不再产生相同 hash 流：
/// `system_mcp: false`、`defer_loading: false` 与 `dynamic: true` 三者互不相同。
#[test]
fn hash_tags_distinguish_boolean_fields() {
    let system_mcp = super::server_config_hash(&hash_config(
        serde_json::json!({"command": "echo", "system_mcp": false}),
    ));
    let defer_loading = super::server_config_hash(&hash_config(
        serde_json::json!({"command": "echo", "defer_loading": false}),
    ));
    let dynamic = super::server_config_hash(&hash_config(
        serde_json::json!({"command": "echo", "dynamic": true}),
    ));

    assert_ne!(
        system_mcp, defer_loading,
        "system_mcp = false 与 defer_loading = false 必须得到不同 hash"
    );
    assert_ne!(
        dynamic, defer_loading,
        "dynamic = true 与 defer_loading = false 必须得到不同 hash"
    );
    assert_ne!(
        system_mcp, dynamic,
        "system_mcp = false 与 dynamic = true 必须得到不同 hash"
    );
}

/// 相同 `defer_loading: false` 的配置仍按内容去重（字段 tag 不改变重复判定）。
#[test]
fn hash_still_deduplicates_identical_defer_loading_false_configs() {
    let first = super::server_config_hash(&hash_config(
        serde_json::json!({"command": "echo", "defer_loading": false}),
    ));
    let second = super::server_config_hash(&hash_config(
        serde_json::json!({"command": "echo", "defer_loading": false}),
    ));
    assert_eq!(first, second, "相同配置必须保持 hash 相等");
}
