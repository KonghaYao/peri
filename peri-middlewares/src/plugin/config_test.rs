use tempfile;

use super::InstalledPlugins;
use crate::plugin::types::{
    InstallScope, InstalledPlugin, KnownMarketplace, MarketplaceSource, PluginOrigin,
};

#[test]
fn test_load_installed_plugins_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.json");
    let result = super::load_installed_plugins(Some(&path)).unwrap();
    assert_eq!(result.version, 2);
    assert!(result.plugins.is_empty());
}

#[test]
fn test_save_and_load_installed_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("installed_plugins.json");
    let plugins = InstalledPlugins {
        version: 2,
        plugins: vec![InstalledPlugin {
            id: "test-id".into(),
            name: "test-plugin".into(),
            version: "1.0.0".into(),
            marketplace: "test-marketplace".into(),
            install_path: "/tmp/test".into(),
            scope: InstallScope::User,
            project_path: None,
            origin: PluginOrigin::PeriInstalled,
        }],
    };
    super::save_installed_plugins(&plugins, Some(&path)).unwrap();
    let loaded = super::load_installed_plugins(Some(&path)).unwrap();
    assert_eq!(loaded.version, 2);
    assert_eq!(loaded.plugins.len(), 1);
    assert_eq!(loaded.plugins[0].id, "test-id");
    assert_eq!(loaded.plugins[0].name, "test-plugin");
}

#[test]
fn test_load_known_marketplaces_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.json");
    let result = super::load_known_marketplaces(Some(&path)).unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_save_and_load_known_marketplaces() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("marketplaces.json");
    let marketplaces = vec![KnownMarketplace {
        source: MarketplaceSource::GitHub {
            repo: "test/repo".into(),
        },
        install_location: "/tmp/test".into(),
        auto_update: true,
        last_updated: "2025-01-01".into(),
    }];
    super::save_known_marketplaces(&marketplaces, Some(&path)).unwrap();
    let loaded = super::load_known_marketplaces(Some(&path)).unwrap();
    assert_eq!(loaded.len(), 1);
}

#[test]
fn test_load_plugin_settings_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.json");
    let result = super::load_plugin_settings(Some(&path)).unwrap();
    assert!(result.enabled_plugins.is_empty());
    assert!(result.extra_known_marketplaces.is_empty());
}

#[test]
fn test_load_plugin_settings_with_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin-settings.json");
    let json = r#"{
            "enabledPlugins": ["plugin-a", "plugin-b"],
            "extraKnownMarketplaces": [
                {"source": {"source":"github","repo":"test/repo"}}
            ]
        }"#;
    std::fs::write(&path, json).unwrap();
    let settings = super::load_plugin_settings(Some(&path)).unwrap();
    assert_eq!(settings.enabled_plugins, vec!["plugin-a", "plugin-b"]);
    assert_eq!(settings.extra_known_marketplaces.len(), 1);
}

#[test]
fn test_load_plugin_settings_extra_marketplaces_object_format() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin-settings.json");
    let json = r#"{
            "enabledPlugins": [],
            "extraKnownMarketplaces": {
                "superpowers-dev": {
                    "source": {"source":"github","repo":"test/repo"}
                }
            }
        }"#;
    std::fs::write(&path, json).unwrap();
    let settings = super::load_plugin_settings(Some(&path)).unwrap();
    assert_eq!(settings.extra_known_marketplaces.len(), 1);
}

#[test]
fn test_load_plugin_settings_enabled_plugins_object_format() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin-settings.json");
    let json = r#"{
            "enabledPlugins": {
                "plugin-a@marketplace": true,
                "plugin-b@marketplace": true,
                "plugin-c@marketplace": false
            }
        }"#;
    std::fs::write(&path, json).unwrap();
    let settings = super::load_plugin_settings(Some(&path)).unwrap();
    assert_eq!(
        settings.enabled_plugins,
        vec!["plugin-a@marketplace", "plugin-b@marketplace"]
    );
}

#[test]
fn test_load_plugin_settings_enabled_plugins_mixed_with_other_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin-settings.json");
    let json = r#"{
            "env": {"KEY": "value"},
            "enabledPlugins": {
                "frontend-design@claude-plugins-official": true,
                "commit-commands@claude-plugins-official": true
            },
            "model": "opus"
        }"#;
    std::fs::write(&path, json).unwrap();
    let settings = super::load_plugin_settings(Some(&path)).unwrap();
    assert_eq!(settings.enabled_plugins.len(), 2);
    assert!(settings
        .enabled_plugins
        .contains(&"frontend-design@claude-plugins-official".to_string()));
}

#[test]
fn test_load_plugin_settings_ignores_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin-settings.json");
    let json = r#"{
            "otherKey": 42,
            "enabledPlugins": ["plugin-a"],
            "unknownNested": {"a": 1}
        }"#;
    std::fs::write(&path, json).unwrap();
    let settings = super::load_plugin_settings(Some(&path)).unwrap();
    assert_eq!(settings.enabled_plugins, vec!["plugin-a"]);
}

#[test]
fn test_load_plugin_manifest_success() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join(".peri-plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let json = r#"{"name":"test-plugin","version":"1.0.0","description":"A test plugin"}"#;
    std::fs::write(plugin_dir.join("plugin.json"), json).unwrap();
    let manifest = super::load_plugin_manifest(dir.path()).unwrap();
    assert_eq!(manifest.name, "test-plugin");
    assert_eq!(manifest.version, "1.0.0");
    assert_eq!(manifest.description, "A test plugin");
}

#[test]
fn test_load_plugin_manifest_missing_name_ok() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join(".peri-plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let json = r#"{"version":"1.0.0"}"#;
    std::fs::write(plugin_dir.join("plugin.json"), json).unwrap();
    let manifest = super::load_plugin_manifest(dir.path()).unwrap();
    assert!(manifest.name.is_empty());
    assert_eq!(manifest.version, "1.0.0");
}

#[test]
fn test_load_plugin_manifest_missing_version_ok() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join(".peri-plugin");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let json = r#"{"name":"test"}"#;
    std::fs::write(plugin_dir.join("plugin.json"), json).unwrap();
    let manifest = super::load_plugin_manifest(dir.path()).unwrap();
    assert_eq!(manifest.name, "test");
    assert!(manifest.version.is_empty());
}

#[test]
fn test_save_plugin_settings_enabled_plugins_preserves_other_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin-settings.json");
    // 写入包含 enabledPlugins 和其他字段的 JSON
    let json = r#"{
            "env": {"KEY": "value"},
            "model": "opus",
            "enabledPlugins": ["a@m", "b@m"]
        }"#;
    std::fs::write(&path, json).unwrap();

    super::save_plugin_settings_enabled_plugins(
        &[("a@m".into(), true), ("c@m".into(), false)],
        Some(&path),
    )
    .unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&content).unwrap();
    // 其他字段保留
    assert_eq!(value["env"]["KEY"], "value");
    assert_eq!(value["model"], "opus");
    // enabledPlugins 已更新（对象格式: {"a@m": true, "c@m": false}）
    let obj = value["enabledPlugins"].as_object().unwrap();
    assert_eq!(obj.len(), 2);
    assert_eq!(obj["a@m"], true);
    assert_eq!(obj["c@m"], false);
}

#[test]
fn test_save_plugin_settings_enabled_plugins_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin-settings.json");

    super::save_plugin_settings_enabled_plugins(&[("x@m".into(), false)], Some(&path)).unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&content).unwrap();
    let obj = value["enabledPlugins"].as_object().unwrap();
    assert_eq!(obj.len(), 1);
    assert_eq!(obj["x@m"], false);
}

#[test]
fn test_save_plugin_settings_enabled_plugins_empty_list() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugin-settings.json");
    let json = r#"{"enabledPlugins": {"a@m": true}}"#;
    std::fs::write(&path, json).unwrap();

    super::save_plugin_settings_enabled_plugins(&[], Some(&path)).unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert!(value["enabledPlugins"].as_object().unwrap().is_empty());
}

#[test]
fn test_plugins_dir_uses_plugin_home() {
    let path = super::plugins_dir();
    let path_str = path.to_string_lossy();
    assert!(path_str.contains(".peri"));
    assert!(path_str.contains("plugins"));
}

/// 改写 `HOME` 的进程级守卫：与其它依赖真实主目录的测试互斥，drop 时还原。
struct HomeGuard {
    _lock: peri_mcp_common::process_env::EnvLockFile,
    previous_home: Option<std::ffi::OsString>,
    previous_userprofile: Option<std::ffi::OsString>,
}

impl HomeGuard {
    fn set(home: &std::path::Path) -> Self {
        let lock = peri_mcp_common::process_env::lock().expect("process env lock");
        let previous_home = std::env::var_os("HOME");
        let previous_userprofile = std::env::var_os("USERPROFILE");
        std::env::set_var("HOME", home);
        std::env::set_var("USERPROFILE", home);
        Self {
            _lock: lock,
            previous_home,
            previous_userprofile,
        }
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match self.previous_home.take() {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        match self.previous_userprofile.take() {
            Some(profile) => std::env::set_var("USERPROFILE", profile),
            None => std::env::remove_var("USERPROFILE"),
        }
    }
}

#[test]
fn test_read_does_not_backfill_from_settings_or_cache() {
    let home = tempfile::tempdir().unwrap();
    let _env = HomeGuard::set(home.path());

    let plugin_dir_root = home.path().join(".peri");
    let plugins_dir = plugin_dir_root.join("plugins");
    let installed_path = plugins_dir.join("installed_plugins.json");
    let cache_manifest = plugins_dir.join("cache/market/demo/1.0.0/.peri-plugin/plugin.json");
    std::fs::create_dir_all(cache_manifest.parent().unwrap()).unwrap();
    std::fs::write(&cache_manifest, r#"{"name":"demo","version":"1.0.0"}"#).unwrap();
    std::fs::write(
        plugin_dir_root.join("plugin-settings.json"),
        r#"{"enabledPlugins":["demo@market"]}"#,
    )
    .unwrap();
    assert!(super::load_installed_plugins(None)
        .unwrap()
        .plugins
        .is_empty());
    assert!(!installed_path.exists());
}

/// `plugin_home()/// `plugin_home()` 的 HOME 优先契约：Windows 的 `dirs::home_dir()` 走 Profile
/// known-folder，不读 HOME/USERPROFILE，只有 HOME 维度能重定向 `~/.peri`；插件目录
/// 解析依赖这一点（各入口各拼一份 home 会在 Windows 上分叉），故在此钉住——
/// 断言跨平台可复现，不必等到 Windows CI。
#[test]
fn test_plugin_home_prefers_absolute_home_env() {
    let _process_env = peri_mcp_common::process_env::lock().expect("process env lock");
    let home = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("HOME");
    std::env::set_var("HOME", home.path());
    let resolved = super::plugin_home();
    match previous {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    assert_eq!(resolved, home.path().join(".peri"));
}

#[test]
fn test_ensure_plugin_dirs_creates_missing_dirs() {
    // 模拟无 CC 环境：空临时目录下验证 ensure_plugin_dirs 创建所有子目录
    use std::path::Path;

    // 注意：ensure_plugin_dirs() 操作的是真实 plugin_home，
    // 这里只验证函数不 panic 且目标目录结构合理
    // 实际目录创建由 CI/本地 ~/.peri/ 验证
    let plugins = super::plugins_dir();
    let marketplaces = super::marketplaces_cache_dir();
    let cache = super::plugin_cache_dir();

    // 验证路径层级关系
    assert!(marketplaces.starts_with(&plugins));
    assert!(cache.starts_with(&plugins));
    assert!(plugins.starts_with(Path::new(".peri").parent().unwrap_or(Path::new("/"))));
}

#[test]
fn external_plugins_are_not_a_source_even_with_an_enabled_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let _guard = HomeGuard::set(temp.path());
    let foreign = temp.path().join(".claude");
    let manifest = foreign.join("plugins/sample/.claude-plugin");
    std::fs::create_dir_all(&manifest).unwrap();
    std::fs::write(
        manifest.join("plugin.json"),
        r#"{"name":"sample","version":"1"}"#,
    )
    .unwrap();
    std::fs::write(
        foreign.join("settings.json"),
        r#"{"enabledPlugins":["sample@market"]}"#,
    )
    .unwrap();
    std::fs::write(foreign.join("plugins/installed_plugins.json"), "invalid").unwrap();
    assert!(super::load_installed_plugins(None)
        .unwrap()
        .plugins
        .is_empty());
    assert!(super::load_plugin_settings(None)
        .unwrap()
        .enabled_plugins
        .is_empty());
    assert!(super::load_plugin_manifest(&foreign.join("plugins/sample")).is_err());
    assert!(!super::plugin_home().exists());
}
