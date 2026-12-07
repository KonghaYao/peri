use super::{
    default_mcp_registries, effective_mcp_registries, is_builtin_registry_alias,
    McpRegistrySourceConfig, OFFICIAL_MCP_REGISTRY_ALIAS, OFFICIAL_MCP_REGISTRY_URL,
};
use std::collections::BTreeMap;

#[test]
fn effective_injects_official_only_when_unset() {
    let empty = BTreeMap::new();
    let effective = effective_mcp_registries(&empty);
    assert_eq!(effective, default_mcp_registries());
    assert_eq!(
        effective[OFFICIAL_MCP_REGISTRY_ALIAS].url,
        OFFICIAL_MCP_REGISTRY_URL
    );
    assert!(!effective[OFFICIAL_MCP_REGISTRY_ALIAS].disabled);
}

#[test]
fn effective_keeps_explicit_map_without_injecting_official() {
    let mut configured = BTreeMap::new();
    configured.insert(
        "team".into(),
        McpRegistrySourceConfig {
            url: "https://registry.example.org/catalog".into(),
            disabled: true,
        },
    );
    let effective = effective_mcp_registries(&configured);
    assert_eq!(effective, configured);
    assert!(!effective.contains_key(OFFICIAL_MCP_REGISTRY_ALIAS));
}

#[test]
fn official_alias_is_builtin() {
    assert!(is_builtin_registry_alias(OFFICIAL_MCP_REGISTRY_ALIAS));
    assert!(!is_builtin_registry_alias("team"));
}

#[test]
fn source_config_omits_disabled_false_on_wire() {
    let entry = McpRegistrySourceConfig::official();
    let value = serde_json::to_value(&entry).unwrap();
    assert_eq!(value["url"], OFFICIAL_MCP_REGISTRY_URL);
    assert!(value.get("disabled").is_none());
}
