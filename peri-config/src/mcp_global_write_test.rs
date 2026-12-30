use peri_acp_types::plugin::{McpRegistryInstallRef, McpRegistryProvenance, McpServerConfig};
use serde_json::{json, Value};

use super::{
    apply_registry_change, apply_server_change, GlobalMcpServerChange, McpRegistrySourceChange,
};
use crate::mcp;
use crate::mcp_registries::{
    McpRegistrySourceConfig, OFFICIAL_MCP_REGISTRY_ALIAS, OFFICIAL_MCP_REGISTRY_URL,
    PERI_MARKET_REGISTRY_ALIAS, PERI_MARKET_REGISTRY_URL,
};
use crate::system::ConfigurationError;

fn stdio_server(command: &str) -> McpServerConfig {
    McpServerConfig {
        command: Some(command.into()),
        args: None,
        env: None,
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
        x_registry: None,
    }
}

fn registry_server() -> McpServerConfig {
    let mut server = stdio_server("npx");
    server.args = Some(vec!["-y".into(), "@example/search-mcp@4.7.2".into()]);
    server.env = Some([("SEARCH_TOKEN".into(), "${SEARCH_TOKEN}".into())].into());
    server.x_registry = Some(McpRegistryProvenance {
        registry: "https://registry.example.org".into(),
        name: "org.example/search".into(),
        version: "2.1.0".into(),
        install: McpRegistryInstallRef::Npm {
            registry_base_url: "https://npm.example.org/".into(),
            identifier: "@example/search-mcp".into(),
            version: "4.7.2".into(),
        },
        inputs: vec![],
    });
    server
}

#[test]
fn empty_document_creates_top_level_map_on_install() {
    let mut document = json!({"$schema": "mcp-schema", "langfuse": {"trace_sampling": 0.2}});
    let preview = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "search".into(),
            config: stdio_server("echo"),
        },
    )
    .unwrap();
    assert_eq!(preview.name, "search");
    assert_eq!(preview.document["mcpServers"]["search"]["command"], "echo");
    assert_eq!(document["mcpServers"]["search"]["command"], "echo");
    assert!(document.get("config").is_none());
    assert_eq!(document["$schema"], "mcp-schema");
    assert_eq!(document["langfuse"]["trace_sampling"], 0.2);
    let parsed = mcp::parse_project(&document).unwrap();
    mcp::validate_config(&parsed).unwrap();
    assert_eq!(
        parsed.mcp_servers["search"].command.as_deref(),
        Some("echo")
    );
}

#[test]
fn existing_top_level_map_install_preserves_siblings() {
    let mut document = json!({
        "$schema": "mcp-schema",
        "extension": {"keep": true},
        "mcpServers": {
            "legacy": {"command": "uvx"},
            "shared": {"command": "shared-bin"}
        }
    });
    let preview = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "market".into(),
            config: stdio_server("npx"),
        },
    )
    .unwrap();
    assert_eq!(preview.name, "market");
    assert_eq!(document["mcpServers"]["legacy"]["command"], "uvx");
    assert_eq!(document["mcpServers"]["shared"]["command"], "shared-bin");
    assert_eq!(document["mcpServers"]["market"]["command"], "npx");
    assert_eq!(document["extension"]["keep"], true);
    assert_eq!(document["$schema"], "mcp-schema");
    let parsed = mcp::parse_project(&document).unwrap();
    assert_eq!(parsed.mcp_servers.len(), 3);
}

#[test]
fn update_replaces_single_item_and_preserves_other_keys() {
    let mut document = json!({
        "$schema": "mcp-schema",
        "owner": "team",
        "mcpServers": {
            "keep": {"command": "keep-bin"},
            "target": {"command": "old"}
        }
    });
    let preview = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Update {
            name: "target".into(),
            config: stdio_server("new"),
        },
    )
    .unwrap();
    assert_eq!(preview.name, "target");
    assert_eq!(document["mcpServers"]["keep"]["command"], "keep-bin");
    assert_eq!(document["mcpServers"]["target"]["command"], "new");
    assert_eq!(document["$schema"], "mcp-schema");
    assert_eq!(document["owner"], "team");
}

#[test]
fn uninstall_removes_target_and_keeps_empty_map_on_last_remove() {
    let mut document = json!({
        "extension": true,
        "mcpServers": {
            "active": {"command": "nested"},
            "other": {"command": "other-bin"}
        }
    });
    let preview = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Uninstall {
            name: "active".into(),
        },
    )
    .unwrap();
    assert_eq!(preview.name, "active");
    assert!(document["mcpServers"].get("active").is_none());
    assert_eq!(document["mcpServers"]["other"]["command"], "other-bin");
    assert_eq!(document["extension"], true);

    apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Uninstall {
            name: "other".into(),
        },
    )
    .unwrap();
    assert_eq!(document["mcpServers"], json!({}));
    assert_eq!(document["extension"], true);
}

#[test]
fn corrupt_mapping_stops_without_mutation() {
    let original = json!({
        "mcpServers": "not-an-object"
    });
    let mut document = original.clone();
    let error = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "x".into(),
            config: stdio_server("echo"),
        },
    )
    .unwrap_err();
    assert!(matches!(
        error,
        ConfigurationError::InvalidInput {
            domain: "mcpServers",
            ..
        }
    ));
    assert_eq!(document, original);
}

#[test]
fn corrupt_server_entry_stops_without_mutation() {
    let original = json!({
        "mcpServers": {
            "bad": {"system_mcp_tools": []},
            "good": {"command": "ok"}
        }
    });
    let mut document = original.clone();
    let error = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "extra".into(),
            config: stdio_server("echo"),
        },
    )
    .unwrap_err();
    assert!(matches!(error, ConfigurationError::InvalidInput { .. }));
    assert_eq!(document, original);
}

#[test]
fn x_registry_survives_install_encode() {
    let mut document = json!({});
    apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "search".into(),
            config: registry_server(),
        },
    )
    .unwrap();
    let entry = &document["mcpServers"]["search"];
    assert_eq!(entry["x-registry"]["name"], "org.example/search");
    assert_eq!(entry["x-registry"]["install"]["type"], "npm");
    assert_eq!(entry["env"]["SEARCH_TOKEN"], "${SEARCH_TOKEN}");
    let parsed = mcp::parse_project(&document).unwrap();
    assert_eq!(
        parsed.mcp_servers["search"]
            .x_registry
            .as_ref()
            .unwrap()
            .version,
        "2.1.0"
    );
}

#[test]
fn install_rejects_duplicate_name() {
    let mut document = json!({
        "mcpServers": {"search": {"command": "old"}}
    });
    let error = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "search".into(),
            config: stdio_server("new"),
        },
    )
    .unwrap_err();
    assert!(matches!(error, ConfigurationError::InvalidInput { .. }));
    assert_eq!(document["mcpServers"]["search"]["command"], "old");
}

#[test]
fn update_and_uninstall_reject_missing_target() {
    for change in [
        GlobalMcpServerChange::Update {
            name: "missing".into(),
            config: stdio_server("new"),
        },
        GlobalMcpServerChange::Uninstall {
            name: "missing".into(),
        },
    ] {
        let original = json!({"mcpServers": {"other": {"command": "echo"}}});
        let mut document = original.clone();
        let error = apply_server_change(&mut document, &change).unwrap_err();
        assert!(matches!(error, ConfigurationError::InvalidInput { .. }));
        assert_eq!(document, original);
    }
}

#[test]
fn install_rejects_reserved_builtin_name() {
    let original = json!({});
    let mut document = original.clone();
    let error = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "peri".into(),
            config: stdio_server("npx"),
        },
    )
    .unwrap_err();
    assert!(matches!(error, ConfigurationError::InvalidInput { .. }));
    assert_eq!(document, original);
    // ASCII 大小写折叠：目录末段 `Peri` 也不能写入。
    let mut document = original.clone();
    let error = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "Peri".into(),
            config: stdio_server("npx"),
        },
    )
    .unwrap_err();
    assert!(matches!(error, ConfigurationError::InvalidInput { .. }));
    assert_eq!(document, original);
}

#[test]
fn install_rejects_shell_unsafe_instance_name() {
    let original = json!({});
    let mut document = original.clone();
    let error = apply_server_change(
        &mut document,
        &GlobalMcpServerChange::Install {
            name: "search;id".into(),
            config: stdio_server("npx"),
        },
    )
    .unwrap_err();
    assert!(matches!(error, ConfigurationError::InvalidInput { .. }));
    assert_eq!(document, original);
}

#[test]
fn registries_enable_disable_remove() {
    let mut document = Value::Object(Default::default());

    let after_disable = apply_registry_change(
        &mut document,
        &McpRegistrySourceChange::Disable {
            alias: PERI_MARKET_REGISTRY_ALIAS.into(),
        },
    )
    .unwrap();
    assert!(after_disable[PERI_MARKET_REGISTRY_ALIAS].disabled);
    assert_eq!(
        document["config"]["mcpRegistries"][PERI_MARKET_REGISTRY_ALIAS]["url"],
        PERI_MARKET_REGISTRY_URL
    );
    assert_eq!(
        document["config"]["mcpRegistries"][PERI_MARKET_REGISTRY_ALIAS]["disabled"],
        true
    );

    apply_registry_change(
        &mut document,
        &McpRegistrySourceChange::Enable {
            alias: PERI_MARKET_REGISTRY_ALIAS.into(),
        },
    )
    .unwrap();
    assert_ne!(
        document["config"]["mcpRegistries"][PERI_MARKET_REGISTRY_ALIAS].get("disabled"),
        Some(&json!(true))
    );

    apply_registry_change(
        &mut document,
        &McpRegistrySourceChange::Upsert {
            alias: "team".into(),
            entry: McpRegistrySourceConfig {
                url: "https://registry.example.org/catalog".into(),
                disabled: false,
            },
        },
    )
    .unwrap();
    apply_registry_change(
        &mut document,
        &McpRegistrySourceChange::Remove {
            alias: "team".into(),
        },
    )
    .unwrap();
    assert!(document["config"]["mcpRegistries"].get("team").is_none());

    apply_registry_change(
        &mut document,
        &McpRegistrySourceChange::Remove {
            alias: PERI_MARKET_REGISTRY_ALIAS.into(),
        },
    )
    .unwrap();
    assert_eq!(
        document["config"]["mcpRegistries"][PERI_MARKET_REGISTRY_ALIAS]["disabled"], true,
        "移除内置源须持久禁用，不得删除键"
    );

    // 官方别名非默认源：移除时按内置默认表补回 official URL 并持久禁用。
    apply_registry_change(
        &mut document,
        &McpRegistrySourceChange::Remove {
            alias: OFFICIAL_MCP_REGISTRY_ALIAS.into(),
        },
    )
    .unwrap();
    assert_eq!(
        document["config"]["mcpRegistries"][OFFICIAL_MCP_REGISTRY_ALIAS]["url"],
        OFFICIAL_MCP_REGISTRY_URL
    );
    assert_eq!(
        document["config"]["mcpRegistries"][OFFICIAL_MCP_REGISTRY_ALIAS]["disabled"],
        true
    );
}
