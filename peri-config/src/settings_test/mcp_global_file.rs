//! 全局 MCP 文件权威与旧 settings 字段忽略。
//!
//! 从 `settings_test.rs` 拆出的独立测试模块，保持覆盖不变。

use serde_json::Value;

use super::super::ConfigSource;
use super::support;

#[test]
fn global_mcp_file_is_loaded_from_sibling() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("workspace");
    std::fs::create_dir_all(&cwd).unwrap();
    let global_dir = tmp.path().join("global");
    std::fs::create_dir_all(&global_dir).unwrap();
    let global_settings = global_dir.join("settings.json");
    let global_mcp = global_dir.join(".mcp.json");
    std::fs::write(
        &global_settings,
        r#"{"config":{"mcpCache":false,"mcpServers":{"legacy":{"command":"legacy-bin"}}}}"#,
    )
    .unwrap();
    std::fs::write(
        &global_mcp,
        r#"{"mcpServers":{"global":{"command":"global-bin"}},"mcpCache":true}"#,
    )
    .unwrap();

    let source = ConfigSource::load_at(&cwd, global_settings).unwrap();
    let snapshot = source.snapshot().unwrap();
    assert_eq!(
        snapshot.mcp().mcp_servers["global"].command.as_deref(),
        Some("global-bin")
    );
    assert!(!snapshot.mcp().mcp_servers.contains_key("legacy"));
    assert_eq!(snapshot.mcp().mcp_cache, Some(true));
    assert_eq!(
        snapshot.mcp().mcp_servers["global"].source,
        Some(peri_acp_types::plugin::ConfigSource::Global(global_mcp))
    );
}

#[test]
fn settings_mcp_fields_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("workspace");
    std::fs::create_dir_all(&cwd).unwrap();
    let global_dir = tmp.path().join("global");
    std::fs::create_dir_all(&global_dir).unwrap();
    let global_settings = global_dir.join("settings.json");
    std::fs::write(
        &global_settings,
        r#"{
            "mcpServers": {"top": {"command": "top-bin"}},
            "mcpCache": false,
            "config": {
                "mcpServers": {"nested": {"command": "nested-bin"}},
                "mcpCache": false
            }
        }"#,
    )
    .unwrap();

    let source = ConfigSource::load_at(&cwd, global_settings).unwrap();
    let snapshot = source.snapshot().unwrap();
    assert!(snapshot.mcp().mcp_servers.is_empty());
    assert_eq!(snapshot.mcp().mcp_cache, None);
}

#[test]
fn project_mcp_overrides_global_file() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("workspace");
    std::fs::create_dir_all(&cwd).unwrap();
    let global_dir = tmp.path().join("global");
    std::fs::create_dir_all(&global_dir).unwrap();
    let global_settings = global_dir.join("settings.json");
    let global_mcp = global_dir.join(".mcp.json");
    std::fs::write(&global_settings, "{}").unwrap();
    std::fs::write(
        &global_mcp,
        r#"{"mcpServers":{"shared":{"command":"global-bin"},"global-only":{"command":"only-bin"}}}"#,
    )
    .unwrap();
    let project_mcp = cwd.join(".mcp.json");
    std::fs::write(
        &project_mcp,
        r#"{"mcpServers":{"shared":{"command":"project-bin"}}}"#,
    )
    .unwrap();

    let source = ConfigSource::load_at(&cwd, global_settings).unwrap();
    let mcp = source.snapshot().unwrap().mcp().clone();
    assert_eq!(
        mcp.mcp_servers["shared"].command.as_deref(),
        Some("project-bin")
    );
    assert_eq!(
        mcp.mcp_servers["shared"].source,
        Some(peri_acp_types::plugin::ConfigSource::Project(project_mcp))
    );
    assert_eq!(
        mcp.mcp_servers["global-only"].source,
        Some(peri_acp_types::plugin::ConfigSource::Global(global_mcp))
    );
}

#[test]
fn global_settings_save_drops_legacy_mcp_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("workspace");
    std::fs::create_dir_all(&cwd).unwrap();
    let global_dir = tmp.path().join("global");
    std::fs::create_dir_all(&global_dir).unwrap();
    let global_settings = global_dir.join("settings.json");
    std::fs::write(
        &global_settings,
        r#"{
            "$schema": "settings-schema",
            "mcpServers": {"top": {"command": "top-bin"}},
            "mcpCache": false,
            "extension": {"keep": true},
            "config": {
                "active_alias": "sonnet",
                "mcpServers": {"nested": {"command": "nested-bin"}},
                "mcpCache": false,
                "mcpRegistries": {
                    "official": {"url": "https://registry.example.org", "disabled": true}
                }
            }
        }"#,
    )
    .unwrap();

    let source = ConfigSource::load_at(&cwd, global_settings.clone()).unwrap();
    let mut draft = source.loaded_merged();
    draft.config.language = Some("en".into());
    source.save(support::revision(&source), &draft).unwrap();

    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&global_settings).unwrap()).unwrap();
    assert!(saved.get("mcpServers").is_none());
    assert!(saved.get("mcpCache").is_none());
    assert!(saved["config"].get("mcpServers").is_none());
    assert!(saved["config"].get("mcpCache").is_none());
    assert_eq!(
        saved["config"]["mcpRegistries"]["official"]["disabled"],
        true
    );
    assert_eq!(saved["$schema"], "settings-schema");
    assert_eq!(saved["extension"]["keep"], true);
    assert_eq!(saved["config"]["language"], "en");
}
