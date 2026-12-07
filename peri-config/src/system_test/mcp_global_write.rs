use peri_acp_types::plugin::{McpRegistryInstallRef, McpRegistryProvenance};

use crate::mcp_global_write::{
    GlobalMcpServerChange, GlobalMcpServersPresence, McpRegistrySourceChange,
};
use crate::mcp_registries::{
    McpRegistrySourceConfig, OFFICIAL_MCP_REGISTRY_ALIAS, OFFICIAL_MCP_REGISTRY_URL,
    PERI_MARKET_REGISTRY_ALIAS, PERI_MARKET_REGISTRY_URL,
};

fn registry_install_server() -> McpServerConfig {
    McpServerConfig {
        command: Some("npx".into()),
        args: Some(vec!["-y".into(), "@example/search-mcp@4.7.2".into()]),
        env: Some([("SEARCH_TOKEN".into(), "${SEARCH_TOKEN}".into())].into()),
        url: None,
        headers: None,
        oauth: None,
        disabled: None,
        dynamic: false,
        subscriptions: None,
        events: None,
        defer_loading: None,
        system_mcp: None,
        system_mcp_tools: None,
        system_mcp_timeout: None,
        source: None,
        workspace_path: None,
        allowed_tools: None,
        x_registry: Some(McpRegistryProvenance {
            registry: "https://registry.example.org".into(),
            name: "org.example/search".into(),
            version: "2.1.0".into(),
            install: McpRegistryInstallRef::Npm {
                registry_base_url: "https://npm.example.org/".into(),
                identifier: "@example/search-mcp".into(),
                version: "4.7.2".into(),
            },
            inputs: vec![],
        }),
    }
}

#[test]
fn global_mcp_empty_install_preview_and_apply() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let (source, system) = make_system(&scope, make_inputs(None, None, None));
    let current = system.resolve(scope.clone()).unwrap();
    let change = GlobalMcpServerChange::Install {
        name: "search".into(),
        config: registry_install_server(),
    };
    let preview = system
        .preview_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    assert_eq!(preview.presence_before, GlobalMcpServersPresence::Absent);
    assert_eq!(source.io_counts().1, 0);

    let next = system
        .apply_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    let writes = source.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, scope.global_settings);
    let document: Value = serde_json::from_str(&writes[0].2).unwrap();
    assert_eq!(
        document["config"]["mcpServers"]["search"]["x-registry"]["version"],
        "2.1.0"
    );
    assert_eq!(
        next.mcp().mcp_servers["search"]
            .x_registry
            .as_ref()
            .unwrap()
            .name,
        "org.example/search"
    );
}

#[test]
fn global_mcp_top_level_migrate_on_first_market_write() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global = r#"{"mcpServers":{"legacy":{"command":"uvx"}},"extension":true}"#;
    let (source, system) = make_system(&scope, make_inputs(Some(global), None, None));
    let current = system.resolve(scope.clone()).unwrap();
    assert!(current.mcp().mcp_servers.contains_key("legacy"));

    let mut server = make_default_mcp_server();
    server.command = Some("npx".into());
    let install = GlobalMcpServerChange::Install {
        name: "market".into(),
        config: server,
    };
    let preview = system
        .preview_global_mcp_server(&scope, current.revision(), &install)
        .unwrap();
    assert!(preview.migrates_top_level_to_nested);

    system
        .apply_global_mcp_server(&scope, current.revision(), &install)
        .unwrap();
    let document: Value = serde_json::from_str(&source.writes().pop().unwrap().2).unwrap();
    assert!(document.get("mcpServers").is_none());
    assert_eq!(document["config"]["mcpServers"]["legacy"]["command"], "uvx");
    assert_eq!(document["config"]["mcpServers"]["market"]["command"], "npx");
    assert_eq!(document["extension"], true);
}

#[test]
fn global_mcp_dual_maps_keep_shadowed_top_level() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global = json!({
        "mcpServers": {"shadowed": {"command": "top"}},
        "config": {"mcpServers": {"nested": {"command": "nested-bin"}}}
    });
    let (source, system) = make_system(&scope, make_inputs(Some(&global.to_string()), None, None));
    let current = system.resolve(scope.clone()).unwrap();
    let change = GlobalMcpServerChange::Uninstall {
        name: "nested".into(),
    };
    system
        .apply_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    let document: Value = serde_json::from_str(&source.writes().pop().unwrap().2).unwrap();
    assert_eq!(document["mcpServers"]["shadowed"]["command"], "top");
    assert_eq!(document["config"]["mcpServers"], json!({}));
}

#[test]
fn global_mcp_corrupt_document_cannot_resolve_or_write() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global = r#"{"config":{"mcpServers":"broken"}}"#;
    let (source, system) = make_system(&scope, make_inputs(Some(global), None, None));
    assert!(system.resolve(scope.clone()).is_err());
    assert_eq!(source.io_counts().1, 0);

    let dual_corrupt = json!({
        "mcpServers": {"bad": {"system_mcp_tools": []}},
        "config": {"mcpServers": {"good": {"command": "ok"}}, "active_alias": "opus"}
    });
    let (source, system) =
        make_system(&scope, make_inputs(Some(&dual_corrupt.to_string()), None, None));
    assert!(system.resolve(scope.clone()).is_err());
    assert_eq!(source.io_counts().1, 0);
}

#[test]
fn global_mcp_conflict_when_revision_stale() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let (source, system) = make_system(&scope, make_inputs(None, None, None));
    let current = system.resolve(scope.clone()).unwrap();
    let mut settings = current.settings().clone();
    settings.config.language = Some("en".into());
    system.update(&scope, current.revision(), &settings).unwrap();

    let change = GlobalMcpServerChange::Install {
        name: "search".into(),
        config: make_default_mcp_server(),
    };
    assert!(matches!(
        system.preview_global_mcp_server(&scope, current.revision(), &change),
        Err(ConfigurationError::Conflict)
    ));
    assert!(matches!(
        system.apply_global_mcp_server(&scope, current.revision(), &change),
        Err(ConfigurationError::Conflict)
    ));
    // 第一次 settings update 写了一次；冲突路径不得再写 MCP。
    assert_eq!(source.writes().len(), 1);
}

#[test]
fn global_mcp_conflict_when_write_if_unchanged_rejects() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let (source, system) = make_system(&scope, make_inputs(None, None, None));
    let current = system.resolve(scope.clone()).unwrap();
    source.reject_next_write();
    let mut server = make_default_mcp_server();
    server.command = Some("echo".into());
    let change = GlobalMcpServerChange::Install {
        name: "search".into(),
        config: server,
    };
    assert!(matches!(
        system.apply_global_mcp_server(&scope, current.revision(), &change),
        Err(ConfigurationError::Conflict)
    ));
    assert!(Arc::ptr_eq(&current, &system.current(&scope).unwrap()));
}

#[test]
fn settings_update_preserves_x_registry_and_mcp_registries() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global = json!({
        "config": {
            "active_alias": "sonnet",
            "mcpServers": {
                "search": {
                    "command": "npx",
                    "args": ["-y", "@example/search-mcp@4.7.2"],
                    "env": {"SEARCH_TOKEN": "${SEARCH_TOKEN}"},
                    "x-registry": {
                        "registry": "https://registry.example.org",
                        "name": "org.example/search",
                        "version": "2.1.0",
                        "install": {
                            "type": "npm",
                            "registryBaseUrl": "https://npm.example.org/",
                            "identifier": "@example/search-mcp",
                            "version": "4.7.2"
                        }
                    }
                }
            },
            "mcpRegistries": {
                "official": {
                    "url": OFFICIAL_MCP_REGISTRY_URL,
                    "disabled": true
                },
                "team": {
                    "url": "https://registry.example.org/catalog"
                }
            }
        },
        "extension": {"keep": true}
    });
    let (source, system) = make_system(&scope, make_inputs(Some(&global.to_string()), None, None));
    let current = system.resolve(scope.clone()).unwrap();
    let mut updated = current.settings().clone();
    updated.config.active_alias = "haiku".into();
    // 请求里故意塞入不同 MCP / registries，普通保存不得采纳。
    updated.config.mcp_registries.clear();
    updated.config.extra.insert(
        "mcpServers".into(),
        json!({"imported": {"command": "nope"}}),
    );

    let next = system.update(&scope, current.revision(), &updated).unwrap();
    let document: Value = serde_json::from_str(&source.writes().pop().unwrap().2).unwrap();
    assert_eq!(document["config"]["active_alias"], "haiku");
    assert_eq!(
        document["config"]["mcpServers"]["search"]["x-registry"]["version"],
        "2.1.0"
    );
    assert!(document["config"]["mcpServers"].get("imported").is_none());
    assert_eq!(
        document["config"]["mcpRegistries"]["official"]["disabled"],
        true
    );
    assert_eq!(
        document["config"]["mcpRegistries"]["team"]["url"],
        "https://registry.example.org/catalog"
    );
    assert_eq!(document["extension"]["keep"], true);
    assert_eq!(
        next.mcp().mcp_servers["search"]
            .x_registry
            .as_ref()
            .unwrap()
            .version,
        "2.1.0"
    );
    assert!(next.settings().config.mcp_registries["official"].disabled);
}

#[test]
fn mcp_registries_enable_disable_remove_via_system() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let (source, system) = make_system(&scope, make_inputs(None, None, None));
    let current = system.resolve(scope.clone()).unwrap();
    assert_eq!(
        current.mcp_registries()[PERI_MARKET_REGISTRY_ALIAS].url,
        PERI_MARKET_REGISTRY_URL
    );
    assert!(current.settings().config.mcp_registries.is_empty());

    let disabled = system
        .apply_mcp_registries(
            &scope,
            current.revision(),
            &McpRegistrySourceChange::Disable {
                alias: PERI_MARKET_REGISTRY_ALIAS.into(),
            },
        )
        .unwrap();
    assert!(disabled.settings().config.mcp_registries[PERI_MARKET_REGISTRY_ALIAS].disabled);

    let with_team = system
        .apply_mcp_registries(
            &scope,
            disabled.revision(),
            &McpRegistrySourceChange::Upsert {
                alias: "team".into(),
                entry: McpRegistrySourceConfig {
                    url: "https://registry.example.org/catalog".into(),
                    disabled: false,
                },
            },
        )
        .unwrap();
    let removed_team = system
        .apply_mcp_registries(
            &scope,
            with_team.revision(),
            &McpRegistrySourceChange::Remove {
                alias: "team".into(),
            },
        )
        .unwrap();
    assert!(!removed_team
        .settings()
        .config
        .mcp_registries
        .contains_key("team"));

    let removed_official = system
        .apply_mcp_registries(
            &scope,
            removed_team.revision(),
            &McpRegistrySourceChange::Remove {
                alias: OFFICIAL_MCP_REGISTRY_ALIAS.into(),
            },
        )
        .unwrap();
    assert!(
        removed_official.settings().config.mcp_registries[OFFICIAL_MCP_REGISTRY_ALIAS].disabled
    );
    assert_eq!(
        removed_official.settings().config.mcp_registries[OFFICIAL_MCP_REGISTRY_ALIAS].url,
        OFFICIAL_MCP_REGISTRY_URL
    );

    let document: Value = serde_json::from_str(&source.writes().last().unwrap().2).unwrap();
    assert!(document["config"]["mcpRegistries"].get("team").is_none());
    assert_eq!(
        document["config"]["mcpRegistries"][OFFICIAL_MCP_REGISTRY_ALIAS]["disabled"],
        true
    );
    // 移除 peri-market 前它已持久禁用；再次 resolve 不会复活默认源。
    let resolved = system.resolve(scope.clone()).unwrap();
    assert!(resolved.mcp_registries()[PERI_MARKET_REGISTRY_ALIAS].disabled);
}

#[test]
fn unset_mcp_registries_does_not_materialize_on_settings_save() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global = r#"{"config":{"active_alias":"sonnet"}}"#;
    let (source, system) = make_system(&scope, make_inputs(Some(global), None, None));
    let current = system.resolve(scope.clone()).unwrap();
    assert!(current.settings().config.mcp_registries.is_empty());
    assert!(!current.mcp_registries().is_empty());

    let mut updated = current.settings().clone();
    updated.config.language = Some("zh".into());
    system.update(&scope, current.revision(), &updated).unwrap();
    let document: Value = serde_json::from_str(&source.writes().pop().unwrap().2).unwrap();
    assert!(
        document["config"].get("mcpRegistries").is_none(),
        "缺省内置源不得仅因设置保存而物化"
    );
}
