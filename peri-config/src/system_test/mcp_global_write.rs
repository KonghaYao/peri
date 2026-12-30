use peri_acp_types::plugin::{McpRegistryInstallRef, McpRegistryProvenance};

use crate::mcp_global_write::{GlobalMcpServerChange, McpRegistrySourceChange};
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
    let legacy = r#"{"config":{"mcpCache":false,"mcpServers":{"legacy":{"command":"legacy-bin"}}}}"#;
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(Some(legacy), None, None, None),
    );
    let current = system.resolve(scope.clone()).unwrap();
    assert!(current.mcp().mcp_servers.is_empty());
    assert_eq!(current.mcp().mcp_cache, None);
    let change = GlobalMcpServerChange::Install {
        name: "search".into(),
        config: registry_install_server(),
    };
    let preview = system
        .preview_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    assert_eq!(preview.name, "search");
    assert_eq!(
        preview.document["mcpServers"]["search"]["x-registry"]["version"],
        "2.1.0"
    );
    assert_eq!(source.io_counts().1, 0);

    let next = system
        .apply_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    let writes = source.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, scope_global_mcp_path(&scope));
    assert_ne!(writes[0].0, scope.global_settings);
    let document: Value = serde_json::from_str(&writes[0].2).unwrap();
    assert_eq!(
        document["mcpServers"]["search"]["x-registry"]["version"],
        "2.1.0"
    );
    assert!(document["mcpServers"].get("legacy").is_none());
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
fn global_mcp_write_preserves_unknown_fields() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global_mcp = json!({
        "$schema": "https://example.test/mcp-schema",
        "extension": {"keep": true},
        "owner": "team",
        "mcpCache": true,
        "mcpServers": {
            "existing": {
                "command": "existing-bin",
                "x-registry": {
                    "registry": "https://registry.example.org",
                    "name": "org.example/existing",
                    "version": "1.0.0",
                    "install": {
                        "type": "npm",
                        "registryBaseUrl": "https://npm.example.org/",
                        "identifier": "@example/existing",
                        "version": "1.0.0"
                    }
                }
            }
        }
    });
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(None, Some(&global_mcp.to_string()), None, None),
    );
    let current = system.resolve(scope.clone()).unwrap();
    let change = GlobalMcpServerChange::Install {
        name: "search".into(),
        config: registry_install_server(),
    };
    let preview = system
        .preview_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    assert_eq!(preview.name, "search");
    assert!(preview.document["mcpServers"].get("search").is_some());
    assert_eq!(source.io_counts().1, 0);

    let next = system
        .apply_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    let writes = source.writes();
    assert_eq!(writes.len(), 1);
    let document: Value = serde_json::from_str(&writes[0].2).unwrap();
    assert_eq!(document["$schema"], "https://example.test/mcp-schema");
    assert_eq!(document["extension"]["keep"], true);
    assert_eq!(document["owner"], "team");
    assert_eq!(document["mcpCache"], true);
    assert_eq!(
        document["mcpServers"]["existing"]["x-registry"]["version"],
        "1.0.0"
    );
    assert_eq!(document["mcpServers"]["existing"]["command"], "existing-bin");
    assert_eq!(
        document["mcpServers"]["search"]["x-registry"]["version"],
        "2.1.0"
    );
    assert_eq!(
        next.mcp().mcp_servers["search"]
            .x_registry
            .as_ref()
            .unwrap()
            .version,
        "2.1.0"
    );
}

#[test]
fn global_mcp_update_replaces_target_and_preserves_siblings() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global_mcp = r#"{"mcpServers":{"keep":{"command":"keep-bin"},"target":{"command":"old"}}}"#;
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(None, Some(global_mcp), None, None),
    );
    let current = system.resolve(scope.clone()).unwrap();
    let mut replacement = make_default_mcp_server();
    replacement.command = Some("new".into());
    let change = GlobalMcpServerChange::Update {
        name: "target".into(),
        config: replacement,
    };
    let preview = system
        .preview_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    assert_eq!(preview.name, "target");
    system
        .apply_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    let document: Value = serde_json::from_str(&source.writes().pop().unwrap().2).unwrap();
    assert_eq!(document["mcpServers"]["keep"]["command"], "keep-bin");
    assert_eq!(document["mcpServers"]["target"]["command"], "new");
}

#[test]
fn global_mcp_uninstall_keeps_empty_map_and_other_keys() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global_mcp = json!({
        "$schema": "mcp-schema",
        "extension": {"keep": true},
        "mcpServers": {"only": {"command": "echo"}}
    });
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(None, Some(&global_mcp.to_string()), None, None),
    );
    let current = system.resolve(scope.clone()).unwrap();
    let change = GlobalMcpServerChange::Uninstall {
        name: "only".into(),
    };
    system
        .apply_global_mcp_server(&scope, current.revision(), &change)
        .unwrap();
    let document: Value = serde_json::from_str(&source.writes().pop().unwrap().2).unwrap();
    assert_eq!(document["mcpServers"], json!({}));
    assert_eq!(document["$schema"], "mcp-schema");
    assert_eq!(document["extension"]["keep"], true);
}

#[test]
fn global_mcp_corrupt_document_cannot_resolve_or_write() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let broken = r#"{"mcpServers":"broken"}"#;
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(None, Some(broken), None, None),
    );
    assert!(system.resolve(scope.clone()).is_err());
    assert_eq!(source.io_counts().1, 0);

    let invalid_server = json!({
        "mcpServers": {"bad": {"system_mcp_tools": []}}
    });
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(None, Some(&invalid_server.to_string()), None, None),
    );
    assert!(system.resolve(scope.clone()).is_err());
    assert_eq!(source.io_counts().1, 0);
}

#[test]
fn global_mcp_conflict_when_revision_stale() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(None, None, None, None),
    );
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
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(None, None, None, None),
    );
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
fn settings_update_keeps_registries_and_global_mcp_transaction_separate() {
    let temp = tempfile::tempdir().unwrap();
    let scope = make_scope(temp.path(), "project");
    let global_settings = json!({
        "config": {
            "active_alias": "sonnet",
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
    let global_mcp = json!({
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
        }
    });
    let (source, system) = make_system(
        &scope,
        make_inputs_with_global_mcp(
            Some(&global_settings.to_string()),
            Some(&global_mcp.to_string()),
            None,
            None,
        ),
    );
    let current = system.resolve(scope.clone()).unwrap();
    let mut updated = current.settings().clone();
    updated.config.active_alias = "haiku".into();
    // 请求里故意塞入不同 MCP / registries，普通保存不得采纳。
    updated.config.mcp_registries.clear();
    updated.config.extra.insert(
        "mcpServers".into(),
        json!({"imported": {"command": "nope"}}),
    );
    updated.config.extra.insert("mcpCache".into(), json!(false));

    let next = system.update(&scope, current.revision(), &updated).unwrap();
    let writes = source.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, scope.global_settings);
    let document: Value = serde_json::from_str(&writes[0].2).unwrap();
    assert_eq!(document["config"]["active_alias"], "haiku");
    assert!(document.get("mcpServers").is_none());
    assert!(document.get("mcpCache").is_none());
    assert!(document["config"].get("mcpServers").is_none());
    assert!(document["config"].get("mcpCache").is_none());
    assert!(document["config"]["mcpServers"].is_null());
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
