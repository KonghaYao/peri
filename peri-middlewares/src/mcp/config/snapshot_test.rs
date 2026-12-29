use std::path::Path;

use peri_config::{ConfigurationInputs, ConfigurationScope, ConfigurationSnapshot};

use super::HashMap;
use super::McpCachePolicy;
use super::McpConfigError;
use super::MCP_CACHE_ENV;

fn snapshot_for(
    cwd: &Path,
    global_path: &Path,
    global: &str,
    project: &str,
    environment: HashMap<String, String>,
) -> ConfigurationSnapshot {
    let scope = ConfigurationScope::try_new(cwd.to_path_buf(), global_path.to_path_buf()).unwrap();
    ConfigurationSnapshot::resolve(
        scope,
        ConfigurationInputs {
            global_mcp: Some(global.to_string()),
            project: Some(project.to_string()),
            environment: environment.into_iter().collect(),
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn frozen_assembly_mode_overrides_current_snapshot_mode() {
    use peri_acp_types::builtin_mcp::BuiltinAssemblyMode;

    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let claude_home = temp.path().join("claude");
    let global_path = temp.path().join("settings.json");
    for (current, frozen, expected, absent) in [
        ("v5", BuiltinAssemblyMode::LegacyInstances, "cron", "peri"),
        ("legacy", BuiltinAssemblyMode::SingleExit, "peri", "cron"),
    ] {
        let snapshot = snapshot_for(
            &cwd,
            &global_path,
            "{}",
            "{}",
            HashMap::from([("PERI_MCP_BUILTIN".to_owned(), current.to_owned())]),
        );
        let (config, _) = super::load_merged_config_from_snapshot_with_policy(
            &cwd,
            &claude_home,
            &snapshot,
            true,
            false,
            false,
            Some(frozen),
        )
        .unwrap();
        assert!(config.mcp_servers.contains_key(expected));
        assert!(!config.mcp_servers.contains_key(absent));
    }
}

fn install_enabled_plugin(claude_home: &Path) {
    use crate::plugin::types::{InstallScope, InstalledPlugin, InstalledPlugins};
    use crate::plugin::PluginOrigin;

    let plugin_dir = claude_home.join("plugins/cache/market/sample/1.0.0");
    std::fs::create_dir_all(plugin_dir.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin_dir.join(".claude-plugin/plugin.json"),
        r#"{"name":"sample","version":"1.0.0","mcpServers":{"duplicate":{"command":"frozen-global"},"unique":{"command":"frozen-plugin"}}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(claude_home.join("plugins")).unwrap();
    let installed = InstalledPlugins {
        version: 2,
        plugins: vec![InstalledPlugin {
            id: "sample@market".to_string(),
            name: "sample".to_string(),
            version: "1.0.0".to_string(),
            marketplace: "market".to_string(),
            install_path: plugin_dir,
            scope: InstallScope::User,
            project_path: None,
            origin: PluginOrigin::PeriInstalled,
        }],
    };
    std::fs::write(
        claude_home.join("plugins/installed_plugins.json"),
        serde_json::to_string(&installed).unwrap(),
    )
    .unwrap();
    std::fs::write(
        claude_home.join("settings.json"),
        r#"{"enabledPlugins":["sample@market"]}"#,
    )
    .unwrap();
}

/// 同形安装，但插件 MCP 声明非法（严格路径必须失败，M6 关闭位下不得被解析）。
fn poison_plugin_mcp_config(claude_home: &Path) {
    install_enabled_plugin(claude_home);
    let manifest = claude_home.join("plugins/cache/market/sample/1.0.0/.claude-plugin/plugin.json");
    std::fs::write(
        manifest,
        r#"{"name":"sample","version":"1.0.0","mcpServers":{"broken":{"system_mcp_tools":["Read"]}}}"#,
    )
    .unwrap();
}

#[test]
fn deployment_can_skip_plugin_discovery_and_builtin_overlay() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let claude_home = temp.path().join("claude");
    install_enabled_plugin(&claude_home);
    let snapshot = snapshot_for(
        &cwd,
        &temp.path().join("settings.json"),
        "{}",
        "{}",
        HashMap::new(),
    );
    let (config, plugin_sources) = super::load_merged_config_from_snapshot_with_capabilities(
        &cwd,
        &claude_home,
        &snapshot,
        false,
        false,
        false,
    )
    .unwrap();
    assert!(config.mcp_servers.is_empty());
    assert!(plugin_sources.is_empty());
}

#[test]
fn failed_session_plugin_preparation_skips_valid_plugin_mcp_servers() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let claude_home = temp.path().join("claude");
    install_enabled_plugin(&claude_home);
    let snapshot = snapshot_for(
        &cwd,
        &temp.path().join("settings.json"),
        r#"{"mcpServers":{"global":{"command":"global"}}}"#,
        "{}",
        HashMap::new(),
    );
    let pool = crate::mcp::McpClientPool::new_pending();
    let (enabled, _) = super::load_merged_config_from_snapshot_with_capabilities(
        &cwd,
        &claude_home,
        &snapshot,
        false,
        pool.plugin_sources_available(),
        false,
    )
    .unwrap();
    assert!(enabled
        .mcp_servers
        .keys()
        .any(|name| name.starts_with("plugin:")));

    pool.set_plugin_source_failed(true).unwrap();
    let (degraded, sources) = super::load_merged_config_from_snapshot_with_capabilities(
        &cwd,
        &claude_home,
        &snapshot,
        false,
        pool.plugin_sources_available(),
        false,
    )
    .unwrap();
    assert!(degraded.mcp_servers.contains_key("global"));
    assert!(!degraded
        .mcp_servers
        .keys()
        .any(|name| name.starts_with("plugin:")));
    assert!(sources.is_empty());
}

#[test]
fn snapshot_loader_accepts_the_same_directory_with_canonical_or_alternate_spelling() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    std::fs::create_dir_all(cwd.join("nested")).unwrap();
    let global_path = temp.path().join("settings.json");
    let snapshot = snapshot_for(
        &cwd,
        &global_path,
        r#"{"mcpServers":{"frozen":{"command":"frozen-command"}}}"#,
        "{}",
        HashMap::new(),
    );
    std::fs::write(&global_path, "invalid replacement settings").unwrap();
    for spelling in [cwd.canonicalize().unwrap(), cwd.join("nested/..")] {
        let (config, _) = super::load_merged_config_from_snapshot_with_capabilities(
            &spelling,
            &temp.path().join("claude"),
            &snapshot,
            false,
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            config.mcp_servers["frozen"].command.as_deref(),
            Some("frozen-command")
        );
    }
    let other_cwd = temp.path().join("other");
    std::fs::create_dir_all(&other_cwd).unwrap();
    assert!(matches!(
        super::load_merged_config_from_snapshot_with_capabilities(
            &other_cwd,
            &temp.path().join("claude"),
            &snapshot,
            false,
            false,
            false,
        ),
        Err(McpConfigError::SnapshotScopeMismatch { .. })
    ));
}

#[test]
fn snapshot_loader_rejects_a_mismatched_workspace_before_loading_plugins() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    let other_cwd = temp.path().join("other");
    let global_path = temp.path().join("settings.json");
    let snapshot = snapshot_for(&cwd, &global_path, "{}", "{}", HashMap::new());
    let error = super::load_merged_config_from_snapshot(
        &other_cwd,
        &temp.path().join("missing-plugins"),
        &snapshot,
    )
    .unwrap_err();
    assert!(matches!(
        error,
        McpConfigError::SnapshotScopeMismatch { .. }
    ));
}

#[test]
fn snapshot_loader_freezes_files_and_environment_and_merges_plugins() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "mcp::config::snapshot_tests::snapshot_loader_process_probe",
            "--ignored",
        ])
        .env("PERI_MCP_CACHE", "on")
        .env("PERI_MCP_BUILTIN", "on")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "invoked in an isolated process by the snapshot freeze test"]
fn snapshot_loader_process_probe() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    let claude_home = temp.path().join("claude");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&claude_home).unwrap();
    let global_path = temp.path().join("settings.json");
    let project_path = cwd.join(".mcp.json");
    let plugin_dir = claude_home.join("plugins/cache/market/sample/1.0.0");
    let plugin_data = plugin_dir.join(".claude-plugin").join("data");
    let global = serde_json::json!({
        "mcpServers": {
            "global": {
                "command": "frozen-global",
                "env": {
                    "CLAUDE_PLUGIN_ROOT": plugin_dir.to_string_lossy(),
                    "CLAUDE_PLUGIN_DATA": plugin_data.to_string_lossy()
                }
            },
            "shared": {"command": "global-shared"}
        },
        "mcpCache": true
    })
    .to_string();
    let project = r#"{"mcpServers":{"project":{"command":"frozen-project"},"shared":{"command":"project-shared"}}}"#;
    std::fs::write(&global_path, &global).unwrap();
    std::fs::write(&project_path, project).unwrap();
    install_enabled_plugin(&claude_home);
    let snapshot = snapshot_for(
        &cwd,
        &global_path,
        &global,
        project,
        HashMap::from([
            (MCP_CACHE_ENV.to_string(), "off".to_string()),
            ("PERI_MCP_BUILTIN".to_string(), "off".to_string()),
        ]),
    );
    std::fs::write(&global_path, "invalid-global-after-snapshot").unwrap();
    std::fs::write(&project_path, "invalid-project-after-snapshot").unwrap();

    let (config, plugin_sources) =
        super::load_merged_config_from_snapshot(&cwd, &claude_home, &snapshot).unwrap();
    assert_eq!(config.mcp_cache, Some(false));
    assert_eq!(
        McpCachePolicy::from_setting(config.mcp_cache),
        McpCachePolicy::Disabled
    );
    assert_eq!(
        config.mcp_servers["global"].command.as_deref(),
        Some("frozen-global")
    );
    assert_eq!(
        config.mcp_servers["project"].command.as_deref(),
        Some("frozen-project")
    );
    assert_eq!(
        config.mcp_servers["shared"].command.as_deref(),
        Some("project-shared")
    );
    assert!(config.mcp_servers.contains_key("plugin:sample:unique"));
    assert!(!config.mcp_servers.contains_key("plugin:sample:duplicate"));
    assert_eq!(
        plugin_sources.get("plugin:sample:unique").unwrap(),
        "sample@market"
    );
    assert!(!config.mcp_servers.contains_key("workspace"));

    let bare = super::load_bare_config_from_snapshot(&snapshot).unwrap();
    assert_eq!(bare.mcp_cache, Some(false));
    assert!(bare.mcp_servers.is_empty());

    let enabled_snapshot = snapshot_for(
        &cwd,
        &global_path,
        "{}",
        "{}",
        HashMap::from([
            (MCP_CACHE_ENV.to_string(), "off".to_string()),
            ("PERI_MCP_BUILTIN".to_string(), "on".to_string()),
        ]),
    );
    let enabled_bare = super::load_bare_config_from_snapshot(&enabled_snapshot).unwrap();
    assert!(enabled_bare.mcp_servers.contains_key("peri"));
    assert_eq!(enabled_bare.mcp_servers.len(), 1);
    assert_eq!(
        enabled_bare.mcp_servers["peri"]
            .env
            .as_ref()
            .and_then(|env| env.get("PERI_MCP_V5_CAPABILITIES"))
            .map(String::as_str),
        Some("workspace"),
        "bare 只启用 workspace 能力"
    );
}

/// M6：插件来源闭合位在 MCP 合并路径上的真实回归。
///
/// 同一份磁盘事实（已启用插件声明了合法 MCP server），关闭位从 `false` 变为
/// `true` 时 `collect_plugin_mcp_servers` 收集到的 server 与 `plugin_sources`
/// 必须同批归零——关闭的会话也不因此读取插件目录（严格路径不被触发）。
#[test]
fn closed_plugin_face_skips_plugin_mcp_merging() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let claude_home = temp.path().join("claude");
    install_enabled_plugin(&claude_home);
    let snapshot = snapshot_for(
        &cwd,
        &temp.path().join("settings.json"),
        r#"{"mcpServers":{"global":{"command":"global"}}}"#,
        "{}",
        HashMap::new(),
    );

    let (open, open_sources) = super::load_merged_config_from_snapshot_with_capabilities(
        &cwd,
        &claude_home,
        &snapshot,
        false,
        true,
        false,
    )
    .unwrap();
    assert!(open.mcp_servers.contains_key("plugin:sample:unique"));
    assert!(open_sources.contains_key("plugin:sample:unique"));

    let (closed, closed_sources) = super::load_merged_config_from_snapshot_with_capabilities(
        &cwd,
        &claude_home,
        &snapshot,
        false,
        true,
        true,
    )
    .unwrap();
    assert!(
        !closed
            .mcp_servers
            .keys()
            .any(|name| name.starts_with("plugin:")),
        "关闭位下不得留下插件来源 server：{:?}",
        closed.mcp_servers.keys().collect::<Vec<_>>()
    );
    assert!(closed_sources.is_empty());
    // 非插件来源不受关闭位影响（global 仍在）。
    assert!(closed.mcp_servers.contains_key("global"));

    // 非法插件 MCP 声明不得阻止其他来源启动；关闭位下连目录也不读取。
    let poisoned = temp.path().join("poisoned-claude");
    poison_plugin_mcp_config(&poisoned);
    let (degraded, sources) = super::load_merged_config_from_snapshot_with_capabilities(
        &cwd, &poisoned, &snapshot, false, true, false,
    )
    .unwrap();
    assert!(degraded.mcp_servers.contains_key("global"));
    assert!(!degraded
        .mcp_servers
        .keys()
        .any(|name| name.starts_with("plugin:")));
    assert!(sources.is_empty());
    assert!(super::load_merged_config_from_snapshot_with_capabilities(
        &cwd, &poisoned, &snapshot, false, true, true,
    )
    .is_ok());
}
