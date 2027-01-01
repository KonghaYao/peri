use super::InstallScope;
use super::InstalledPlugin;
use super::InstalledPlugins;
use super::Path;
use super::PathBuf;
use super::PluginCommandEntry;
use super::PluginManifest;
use super::PluginOrigin;

#[test]
fn test_load_no_plugins_aggregated() {
    let result = crate::plugin::loader::load_enabled_plugins_aggregated(
        Path::new("/nonexistent/path"),
        None,
    );
    assert!(result.plugins.is_empty());
    assert!(result.all_skill_roots.is_empty());
    assert!(result.all_mcp_servers.is_empty());
    assert!(result.all_agent_dirs.is_empty());
    assert!(result.all_commands.is_empty());
}

#[test]
fn test_load_enabled_plugins_aggregated() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join("my-plugin");
    std::fs::create_dir_all(plugin_dir.join(".peri-plugin")).unwrap();
    std::fs::write(
        plugin_dir.join(".peri-plugin").join("plugin.json"),
        r#"{"name":"my-plugin","version":"1.0.0"}"#,
    )
    .unwrap();

    std::fs::create_dir_all(dir.path().join("plugins")).unwrap();
    let installed_json = serde_json::to_string(&InstalledPlugins {
        version: 2,
        plugins: vec![InstalledPlugin {
            id: "my-plugin@test".into(),
            name: "my-plugin".into(),
            version: "1.0.0".into(),
            marketplace: "test".into(),
            install_path: plugin_dir.clone(),
            scope: InstallScope::User,
            project_path: None,
            origin: PluginOrigin::PeriInstalled,
        }],
    })
    .unwrap();
    std::fs::write(
        dir.path().join("plugins").join("installed_plugins.json"),
        installed_json,
    )
    .unwrap();

    let settings = r#"{"enabledPlugins":["my-plugin@test"]}"#;
    std::fs::write(dir.path().join("plugin-settings.json"), settings).unwrap();

    // 外部回调配置不参与插件加载，即使文件损坏也不影响原生能力。
    std::fs::create_dir_all(plugin_dir.join("hooks")).unwrap();
    std::fs::write(plugin_dir.join("hooks/hooks.json"), b"invalid").unwrap();

    let result = crate::plugin::loader::load_enabled_plugins_aggregated(dir.path(), None);
    assert_eq!(result.plugins.len(), 1);
    assert_eq!(result.plugins[0].name, "my-plugin");
}

#[test]
fn test_load_plugin_skill_dirs_aggregated() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join("skill-plugin");
    std::fs::create_dir_all(plugin_dir.join(".peri-plugin")).unwrap();
    std::fs::create_dir_all(plugin_dir.join("skills").join("my-skill")).unwrap();
    std::fs::write(
        plugin_dir.join("skills").join("my-skill").join("SKILL.md"),
        "---\n---\n",
    )
    .unwrap();
    std::fs::write(
        plugin_dir.join(".peri-plugin").join("plugin.json"),
        r#"{"name":"skill-plugin","version":"1.0.0","skills":["skills/my-skill"]}"#,
    )
    .unwrap();

    std::fs::create_dir_all(dir.path().join("plugins")).unwrap();
    let installed_json = serde_json::to_string(&InstalledPlugins {
        version: 2,
        plugins: vec![InstalledPlugin {
            id: "skill-plugin@test".into(),
            name: "skill-plugin".into(),
            version: "1.0.0".into(),
            marketplace: "test".into(),
            install_path: plugin_dir.clone(),
            scope: InstallScope::User,
            project_path: None,
            origin: PluginOrigin::PeriInstalled,
        }],
    })
    .unwrap();
    std::fs::write(
        dir.path().join("plugins").join("installed_plugins.json"),
        installed_json,
    )
    .unwrap();

    let settings = r#"{"enabledPlugins":["skill-plugin@test"]}"#;
    std::fs::write(dir.path().join("plugin-settings.json"), settings).unwrap();

    let result = crate::plugin::loader::load_enabled_plugins_aggregated(dir.path(), None);
    assert_eq!(result.all_skill_roots.len(), 1);
    assert!(result.all_skill_roots[0].path.ends_with("my-skill"));
}

#[test]
fn test_extract_commands_string_directory() {
    // 测试 "commands": ["./commands/"] 字符串目录路径格式
    let dir = tempfile::tempdir().unwrap();
    let cmd_dir = dir.path().join("commands");
    std::fs::create_dir_all(&cmd_dir).unwrap();
    std::fs::write(
        cmd_dir.join("deploy.md"),
        "---\ndescription: Deploy to production\n---\nDeploy",
    )
    .unwrap();
    std::fs::write(cmd_dir.join("rollback.md"), "---\n---\nRollback").unwrap();

    // 直接构造 PluginCommandEntry::Path 来测试目录扫描
    let direct_manifest = PluginManifest {
        commands: Some(vec![PluginCommandEntry::Path("commands".into())]),
        ..super::make_manifest_with_commands(vec![])
    };

    let entries = crate::plugin::loader::extract_commands(&direct_manifest, dir.path(), "ecc");
    assert_eq!(entries.len(), 2);
    let mut names: Vec<_> = entries.iter().map(|e| e.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["plugin:ecc:deploy", "plugin:ecc:rollback"]);
    let deploy = entries
        .iter()
        .find(|e| e.name == "plugin:ecc:deploy")
        .unwrap();
    assert_eq!(deploy.description, "Deploy to production");
}

#[test]
fn test_extract_commands_string_directory_nonexistent() {
    let manifest = PluginManifest {
        commands: Some(vec![PluginCommandEntry::Path("nonexistent_dir".into())]),
        ..super::make_manifest_with_commands(vec![])
    };
    let entries = crate::plugin::loader::extract_commands(&manifest, Path::new("/tmp"), "p");
    assert!(entries.is_empty());
}

#[test]
fn test_extract_commands_string_single_file() {
    // 字符串也可以是指向单个 .md 文件的路径
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("standalone.md"), "---\n---\nContent").unwrap();

    let manifest = PluginManifest {
        commands: Some(vec![PluginCommandEntry::Path("standalone.md".into())]),
        ..super::make_manifest_with_commands(vec![])
    };

    let entries = crate::plugin::loader::extract_commands(&manifest, dir.path(), "p");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "plugin:p:standalone");
}

// ===== 项目级插件发现测试 =====

#[test]
fn test_load_enabled_plugins_with_project_settings() {
    // 场景：项目 settings 有 ["a"]，用户 settings 有 ["b"]，只启用 "a"（项目替换用户）
    let dir = tempfile::tempdir().unwrap();
    let plugin_a_dir = dir.path().join("plugin-a");
    let plugin_b_dir = dir.path().join("plugin-b");
    std::fs::create_dir_all(plugin_a_dir.join(".peri-plugin")).unwrap();
    std::fs::write(
        plugin_a_dir.join(".peri-plugin").join("plugin.json"),
        r#"{"name":"plugin-a","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(plugin_b_dir.join(".peri-plugin")).unwrap();
    std::fs::write(
        plugin_b_dir.join(".peri-plugin").join("plugin.json"),
        r#"{"name":"plugin-b","version":"1.0.0"}"#,
    )
    .unwrap();

    // 用户级 plugin-settings.json (plugin_dir_root)
    let plugin_dir_root = dir.path().join("claude");
    std::fs::create_dir_all(plugin_dir_root.join("plugins")).unwrap();
    let installed_json = serde_json::to_string(&InstalledPlugins {
        version: 2,
        plugins: vec![
            InstalledPlugin {
                id: "plugin-a@test".into(),
                name: "plugin-a".into(),
                version: "1.0.0".into(),
                marketplace: "test".into(),
                install_path: plugin_a_dir.clone(),
                scope: InstallScope::User,
                project_path: None,
                origin: PluginOrigin::PeriInstalled,
            },
            InstalledPlugin {
                id: "plugin-b@test".into(),
                name: "plugin-b".into(),
                version: "1.0.0".into(),
                marketplace: "test".into(),
                install_path: plugin_b_dir.clone(),
                scope: InstallScope::User,
                project_path: None,
                origin: PluginOrigin::PeriInstalled,
            },
        ],
    })
    .unwrap();
    std::fs::write(
        plugin_dir_root
            .join("plugins")
            .join("installed_plugins.json"),
        installed_json,
    )
    .unwrap();
    // 用户级启用 "plugin-b@test"
    std::fs::write(
        plugin_dir_root.join("plugin-settings.json"),
        r#"{"enabledPlugins":["plugin-b@test"]}"#,
    )
    .unwrap();

    // 项目级 plugin-settings.json (cwd/.peri/plugin-settings.json)
    let cwd = dir.path().join("project");
    std::fs::create_dir_all(cwd.join(".peri")).unwrap();
    std::fs::write(
        cwd.join(".peri").join("plugin-settings.json"),
        r#"{"enabledPlugins":["plugin-a@test"]}"#,
    )
    .unwrap();

    let loaded = crate::plugin::loader::load_enabled_plugins(&plugin_dir_root, Some(&cwd)).unwrap();
    assert_eq!(loaded.len(), 1, "项目级替换用户级，只应启用 plugin-a");
    assert_eq!(loaded[0].name, "plugin-a");
}

#[test]
fn test_load_enabled_plugins_project_fallback_to_user() {
    // 场景：项目 settings 存在但无 enabledPlugins 字段，回退用户级
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join("my-plugin");
    std::fs::create_dir_all(plugin_dir.join(".peri-plugin")).unwrap();
    std::fs::write(
        plugin_dir.join(".peri-plugin").join("plugin.json"),
        r#"{"name":"my-plugin","version":"1.0.0"}"#,
    )
    .unwrap();

    let plugin_dir_root = dir.path().join("claude");
    std::fs::create_dir_all(plugin_dir_root.join("plugins")).unwrap();
    let installed_json = serde_json::to_string(&InstalledPlugins {
        version: 2,
        plugins: vec![InstalledPlugin {
            id: "my-plugin@test".into(),
            name: "my-plugin".into(),
            version: "1.0.0".into(),
            marketplace: "test".into(),
            install_path: plugin_dir.clone(),
            scope: InstallScope::User,
            project_path: None,
            origin: PluginOrigin::PeriInstalled,
        }],
    })
    .unwrap();
    std::fs::write(
        plugin_dir_root
            .join("plugins")
            .join("installed_plugins.json"),
        installed_json,
    )
    .unwrap();
    std::fs::write(
        plugin_dir_root.join("plugin-settings.json"),
        r#"{"enabledPlugins":["my-plugin@test"]}"#,
    )
    .unwrap();

    // 项目级 settings 存在但没有 enabledPlugins 字段
    let cwd = dir.path().join("project");
    std::fs::create_dir_all(cwd.join(".peri")).unwrap();
    std::fs::write(
        cwd.join(".peri").join("plugin-settings.json"),
        r#"{"hooks": {}}"#,
    )
    .unwrap();

    let loaded = crate::plugin::loader::load_enabled_plugins(&plugin_dir_root, Some(&cwd)).unwrap();
    assert_eq!(loaded.len(), 1, "项目级无 enabledPlugins 应回退用户级");
    assert_eq!(loaded[0].name, "my-plugin");
}

#[test]
fn test_load_enabled_plugins_project_empty_enabled() {
    // 场景：项目 settings enabledPlugins 为空数组，回退用户级
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join("my-plugin");
    std::fs::create_dir_all(plugin_dir.join(".peri-plugin")).unwrap();
    std::fs::write(
        plugin_dir.join(".peri-plugin").join("plugin.json"),
        r#"{"name":"my-plugin","version":"1.0.0"}"#,
    )
    .unwrap();

    let plugin_dir_root = dir.path().join("claude");
    std::fs::create_dir_all(plugin_dir_root.join("plugins")).unwrap();
    let installed_json = serde_json::to_string(&InstalledPlugins {
        version: 2,
        plugins: vec![InstalledPlugin {
            id: "my-plugin@test".into(),
            name: "my-plugin".into(),
            version: "1.0.0".into(),
            marketplace: "test".into(),
            install_path: plugin_dir.clone(),
            scope: InstallScope::User,
            project_path: None,
            origin: PluginOrigin::PeriInstalled,
        }],
    })
    .unwrap();
    std::fs::write(
        plugin_dir_root
            .join("plugins")
            .join("installed_plugins.json"),
        installed_json,
    )
    .unwrap();
    std::fs::write(
        plugin_dir_root.join("plugin-settings.json"),
        r#"{"enabledPlugins":["my-plugin@test"]}"#,
    )
    .unwrap();

    // 项目级 settings 有 enabledPlugins 但为空数组
    let cwd = dir.path().join("project");
    std::fs::create_dir_all(cwd.join(".peri")).unwrap();
    std::fs::write(
        cwd.join(".peri").join("plugin-settings.json"),
        r#"{"enabledPlugins":[]}"#,
    )
    .unwrap();

    let loaded = crate::plugin::loader::load_enabled_plugins(&plugin_dir_root, Some(&cwd)).unwrap();
    assert_eq!(
        loaded.len(),
        1,
        "项目级 enabledPlugins 为空数组应回退用户级"
    );
    assert_eq!(loaded[0].name, "my-plugin");
}

#[test]
fn test_load_enabled_plugins_missing_project() {
    // 场景：cwd=None，仅读用户级 settings（向后兼容）
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join("my-plugin");
    std::fs::create_dir_all(plugin_dir.join(".peri-plugin")).unwrap();
    std::fs::write(
        plugin_dir.join(".peri-plugin").join("plugin.json"),
        r#"{"name":"my-plugin","version":"1.0.0"}"#,
    )
    .unwrap();

    let plugin_dir_root = dir.path().join("claude");
    std::fs::create_dir_all(plugin_dir_root.join("plugins")).unwrap();
    let installed_json = serde_json::to_string(&InstalledPlugins {
        version: 2,
        plugins: vec![InstalledPlugin {
            id: "my-plugin@test".into(),
            name: "my-plugin".into(),
            version: "1.0.0".into(),
            marketplace: "test".into(),
            install_path: plugin_dir.clone(),
            scope: InstallScope::User,
            project_path: None,
            origin: PluginOrigin::PeriInstalled,
        }],
    })
    .unwrap();
    std::fs::write(
        plugin_dir_root
            .join("plugins")
            .join("installed_plugins.json"),
        installed_json,
    )
    .unwrap();
    std::fs::write(
        plugin_dir_root.join("plugin-settings.json"),
        r#"{"enabledPlugins":["my-plugin@test"]}"#,
    )
    .unwrap();

    let loaded = crate::plugin::loader::load_enabled_plugins(&plugin_dir_root, None).unwrap();
    assert_eq!(loaded.len(), 1, "cwd=None 时行为不变，仅读用户 settings");
    assert_eq!(loaded[0].name, "my-plugin");
}

// ─── MCP 插件路径（按插件独立校验）─────────────────────────────────────────

/// 在 `plugin_home` 下创建一个插件目录；`manifest_mcp` 为 `mcpServers` 字段的
/// 原始 JSON 文本（`None` 表示 manifest 不声明该字段）。
fn create_plugin_dir(plugin_home: &Path, name: &str, manifest_mcp: Option<&str>) -> PathBuf {
    let plugin_dir = plugin_home
        .join("plugins")
        .join("cache")
        .join("mkt")
        .join(name)
        .join("1.0.0");
    std::fs::create_dir_all(plugin_dir.join(".peri-plugin")).unwrap();
    let mcp_field = manifest_mcp
        .map(|raw| format!(r#","mcpServers":{raw}"#))
        .unwrap_or_default();
    std::fs::write(
        plugin_dir.join(".peri-plugin").join("plugin.json"),
        format!(r#"{{"name":"{name}","version":"1.0.0"{mcp_field}}}"#),
    )
    .unwrap();
    plugin_dir
}

/// 把给定插件写为已安装且已启用的集合。
fn write_enabled_plugins(plugin_home: &Path, plugins: &[(&str, &Path)]) {
    let installed = InstalledPlugins {
        version: 2,
        plugins: plugins
            .iter()
            .map(|(name, plugin_dir)| InstalledPlugin {
                id: format!("{name}@mkt"),
                name: (*name).to_string(),
                version: "1.0.0".into(),
                marketplace: "mkt".into(),
                install_path: (*plugin_dir).to_path_buf(),
                scope: InstallScope::User,
                project_path: None,
                origin: PluginOrigin::PeriInstalled,
            })
            .collect(),
    };
    std::fs::create_dir_all(plugin_home.join("plugins")).unwrap();
    std::fs::write(
        plugin_home.join("plugins").join("installed_plugins.json"),
        serde_json::to_string(&installed).unwrap(),
    )
    .unwrap();
    let enabled: Vec<String> = plugins
        .iter()
        .map(|(name, _)| format!("\"{name}@mkt\""))
        .collect();
    std::fs::write(
        plugin_home.join("plugin-settings.json"),
        format!(r#"{{"enabledPlugins":[{}]}}"#, enabled.join(",")),
    )
    .unwrap();
}

/// 在 `plugin_home` 下安装一个插件并启用它。
fn install_plugin(plugin_home: &Path, name: &str, manifest_mcp: Option<&str>) -> PathBuf {
    let plugin_dir = create_plugin_dir(plugin_home, name, manifest_mcp);
    write_enabled_plugins(plugin_home, &[(name, plugin_dir.as_path())]);
    plugin_dir
}

#[test]
fn test_system_mcp_plugin_invalid_sources_skip_only_that_plugin() {
    // 文件引用（wrapped）：非法内容只清空该插件的 MCP 声明，且不部分接纳
    // 同一插件内的合法兄弟条目。
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(
        &plugin_home,
        "wrapped",
        Some(r#"{"srv":"servers/.mcp.json"}"#),
    );
    let servers_dir = plugin_dir.join("servers");
    std::fs::create_dir_all(&servers_dir).unwrap();
    let wrapped = servers_dir.join(".mcp.json");
    std::fs::write(
        &wrapped,
        r#"{"mcpServers":{"legal":{"command":"npx"},"bad":{"system_mcp_tools":["t"]}}}"#,
    )
    .unwrap();
    let plugins = crate::plugin::loader::load_enabled_plugins_for_mcp(&plugin_home, None)
        .expect("单个插件的非法 MCP 配置不得让加载失败");
    assert_eq!(plugins.len(), 1);
    assert!(
        plugins[0].mcp_servers.is_empty(),
        "非法声明不得部分接纳合法兄弟条目: {:?}",
        plugins[0].mcp_servers.keys().collect::<Vec<_>>()
    );

    // 文件引用（flat）：同样只跳过该插件的 MCP 声明。
    std::fs::write(
        &wrapped,
        r#"{"legal":{"command":"npx"},"bad":{"system_mcp":false,"system_mcp_tools":[]}}"#,
    )
    .unwrap();
    let plugins = crate::plugin::loader::load_enabled_plugins_for_mcp(&plugin_home, None)
        .expect("非法 flat 配置不得让加载失败");
    assert!(plugins[0].mcp_servers.is_empty());

    // 根 .mcp.json 回退：manifest 未声明 mcpServers 时读取，非法同样只跳过该插件。
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(&plugin_home, "fallback", None);
    let root_mcp = plugin_dir.join(".mcp.json");
    std::fs::write(
        &root_mcp,
        r#"{"mcpServers":{"bad":{"system_mcp_tools":["t"]}}}"#,
    )
    .unwrap();
    let plugins = crate::plugin::loader::load_enabled_plugins_for_mcp(&plugin_home, None)
        .expect("非法根 .mcp.json 不得让加载失败");
    assert!(plugins[0].mcp_servers.is_empty());

    // 内联 manifest 解析失败：跳过该插件，其他插件的合法 MCP server 保留。
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let bad_dir = create_plugin_dir(
        &plugin_home,
        "inline",
        Some(r#"{"bad":{"system_mcp_tools":["t"]}}"#),
    );
    let good_dir = create_plugin_dir(&plugin_home, "good", Some(r#"{"ok":{"command":"npx"}}"#));
    write_enabled_plugins(
        &plugin_home,
        &[("inline", bad_dir.as_path()), ("good", good_dir.as_path())],
    );
    let plugins = crate::plugin::loader::load_enabled_plugins_for_mcp(&plugin_home, None)
        .expect("一个坏插件不得让全部插件 MCP 消失");
    assert_eq!(plugins.len(), 1, "坏清单插件被跳过，好插件保留");
    assert_eq!(plugins[0].name, "good");
    assert!(
        plugins[0].mcp_servers.contains_key("ok"),
        "好插件的 MCP server 必须保留: {:?}",
        plugins[0].mcp_servers.keys().collect::<Vec<_>>()
    );
}

#[test]
fn test_system_mcp_plugin_invalid_manifest_has_no_fallback() {
    // 已存在但非法的清单：不得 synthetic overwrite、不得从根配置兜底、文件字节不变；
    // 其他合法插件不受连坐。
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(&plugin_home, "broken-manifest", None);
    let manifest_path = crate::plugin::loader::plugin_manifest_path(&plugin_dir);
    let broken = r#"{"name":"broken-manifest","version":"1.0.0","mcpServers":{"bad":{"system_mcp_tools":["t"]}}}"#;
    std::fs::write(&manifest_path, broken).unwrap();
    // 根配置里放一个合法 server：非法清单不允许借它兜底「修复」。
    std::fs::write(
        plugin_dir.join(".mcp.json"),
        r#"{"mcpServers":{"ok":{"command":"npx"}}}"#,
    )
    .unwrap();
    let good_dir = create_plugin_dir(&plugin_home, "good", Some(r#"{"srv":{"command":"npx"}}"#));
    write_enabled_plugins(
        &plugin_home,
        &[
            ("broken-manifest", plugin_dir.as_path()),
            ("good", good_dir.as_path()),
        ],
    );

    let plugins = crate::plugin::loader::load_enabled_plugins_for_mcp(&plugin_home, None)
        .expect("非法清单只跳过该插件，不得让 MCP 初始化失败");
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].name, "good");
    assert!(plugins[0].mcp_servers.contains_key("srv"));
    assert!(
        !plugins[0].mcp_servers.contains_key("ok"),
        "非法清单插件不得借根配置兜底"
    );
    assert_eq!(
        std::fs::read_to_string(&manifest_path).unwrap(),
        broken,
        "非法清单不得被覆盖或修复"
    );
}

#[test]
fn test_system_mcp_plugin_empty_manifest_map_has_no_fallback() {
    // manifest 显式声明空 map：属于「已声明」，不得从根 .mcp.json 加载额外服务器。
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(&plugin_home, "empty-map", Some("{}"));
    std::fs::write(
        plugin_dir.join(".mcp.json"),
        r#"{"mcpServers":{"root-srv":{"command":"npx"}}}"#,
    )
    .unwrap();

    let plugins = crate::plugin::loader::load_enabled_plugins_for_mcp(&plugin_home, None).unwrap();
    assert_eq!(plugins.len(), 1);
    assert!(
        plugins[0].mcp_servers.is_empty(),
        "显式空 map 不得触发根配置回退: {:?}",
        plugins[0].mcp_servers.keys().collect::<Vec<_>>()
    );

    // 未声明（manifest 无 mcpServers 字段）才允许根回退。
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(&plugin_home, "no-decl", None);
    std::fs::write(
        plugin_dir.join(".mcp.json"),
        r#"{"mcpServers":{"root-srv":{"command":"npx"}}}"#,
    )
    .unwrap();
    let plugins = crate::plugin::loader::load_enabled_plugins_for_mcp(&plugin_home, None).unwrap();
    assert!(plugins[0].mcp_servers.contains_key("root-srv"));
}

#[test]
fn test_system_mcp_plugin_lenient_aggregate_keeps_other_capabilities() {
    // 宽容聚合路径（展示/面板）保持产品行为：坏 MCP 声明不阻止该插件的
    // 技能装配。
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(
        &plugin_home,
        "lenient",
        Some(r#"{"srv":"servers/.mcp.json"}"#),
    );
    let servers_dir = plugin_dir.join("servers");
    std::fs::create_dir_all(&servers_dir).unwrap();
    std::fs::write(
        servers_dir.join(".mcp.json"),
        r#"{"mcpServers":{"bad":{"system_mcp_tools":["t"]}}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(plugin_dir.join("skills/retained")).unwrap();
    std::fs::write(plugin_dir.join("skills/retained/SKILL.md"), "retained").unwrap();

    let aggregated = crate::plugin::loader::load_enabled_plugins_aggregated(&plugin_home, None);
    assert_eq!(aggregated.plugins.len(), 1, "坏 MCP 配置不得让插件整体消失");
    assert_eq!(aggregated.all_skill_roots.len(), 1);
    assert!(
        aggregated.all_mcp_servers.is_empty(),
        "非法 MCP 声明不得进入聚合目录"
    );
}

/// 目录树快照（相对 root 的路径集合），用于证明只读发现没有写副作用。
fn snapshot_paths(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// 只读准备发现：清单缺失只跳过该插件（不合成清单、无写副作用），其他插件保留。
#[test]
fn test_readonly_discovery_skips_missing_manifest_without_repair() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(&plugin_home, "ghost", None);
    let manifest_path = plugin_dir.join(".peri-plugin").join("plugin.json");
    std::fs::remove_file(&manifest_path).unwrap();
    let good_dir = create_plugin_dir(&plugin_home, "good", Some(r#"{"ok":{"command":"npx"}}"#));
    write_enabled_plugins(
        &plugin_home,
        &[
            ("ghost", plugin_dir.as_path()),
            ("good", good_dir.as_path()),
        ],
    );

    let before = snapshot_paths(&plugin_dir);
    let data = crate::plugin::loader::load_enabled_plugins_aggregated_readonly(&plugin_home, None)
        .expect("missing manifest only skips that plugin");
    assert_eq!(data.plugins.len(), 1, "缺失清单的插件跳过，其他插件保留");
    assert_eq!(data.plugins[0].name, "good");
    assert!(data.all_mcp_servers.contains_key("plugin:good:ok"));
    assert!(
        !manifest_path.exists(),
        "readonly discovery must not synthesize a manifest"
    );
    assert_eq!(
        before,
        snapshot_paths(&plugin_dir),
        "readonly discovery must not write plugin files"
    );
}

/// 同一布局下宽容聚合保持既有产品行为（跳过该插件、返回空结果），与只读路径明确分离。
#[test]
fn test_lenient_aggregate_still_skips_missing_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(&plugin_home, "ghost", None);
    std::fs::remove_file(plugin_dir.join(".peri-plugin").join("plugin.json")).unwrap();

    let aggregated = crate::plugin::loader::load_enabled_plugins_aggregated(&plugin_home, None);
    assert!(
        aggregated.plugins.is_empty(),
        "宽容聚合仍跳过缺失清单的插件，不因准备路径严格化而改变"
    );
}

/// 非法清单在只读路径上只跳过该插件并记录诊断，其他合法插件保留。
#[test]
fn test_readonly_discovery_skips_invalid_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    let plugin_dir = install_plugin(&plugin_home, "broken", None);
    std::fs::write(
        plugin_dir.join(".peri-plugin").join("plugin.json"),
        "{ not json",
    )
    .unwrap();
    let good_dir = create_plugin_dir(&plugin_home, "good", Some(r#"{"ok":{"command":"npx"}}"#));
    write_enabled_plugins(
        &plugin_home,
        &[
            ("broken", plugin_dir.as_path()),
            ("good", good_dir.as_path()),
        ],
    );

    let data = crate::plugin::loader::load_enabled_plugins_aggregated_readonly(&plugin_home, None)
        .expect("invalid manifest only skips that plugin");
    assert_eq!(data.plugins.len(), 1);
    assert_eq!(data.plugins[0].name, "good");
}

/// 有效插件：只读聚合成功、无写副作用，且同输入重复调用结果一致。
#[test]
fn test_readonly_discovery_is_side_effect_free_and_repeatable() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_home = dir.path().join(".peri-test");
    install_plugin(&plugin_home, "ok", None);

    let before = snapshot_paths(&plugin_home);
    let first = crate::plugin::loader::load_enabled_plugins_aggregated_readonly(&plugin_home, None)
        .unwrap();
    let second =
        crate::plugin::loader::load_enabled_plugins_aggregated_readonly(&plugin_home, None)
            .unwrap();

    assert_eq!(first.plugins.len(), 1);
    assert_eq!(first.plugins[0].name, second.plugins[0].name);
    assert_eq!(first.all_commands.len(), second.all_commands.len());
    assert_eq!(first.all_skill_roots.len(), second.all_skill_roots.len());
    assert_eq!(first.all_agent_dirs.len(), second.all_agent_dirs.len());
    assert_eq!(
        before,
        snapshot_paths(&plugin_home),
        "readonly discovery must not write any file under the plugin home"
    );
}
