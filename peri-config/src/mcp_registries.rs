//! `config.mcpRegistries`：Market 目录来源设置（别名 → URL / disabled）。
//!
//! 未配置时提供内置 `official`；显示默认值不改写用户文件。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// 内置官方 Registry 别名。
pub const OFFICIAL_MCP_REGISTRY_ALIAS: &str = "official";

/// 内置官方 Registry 基址（不含 `/v0.1`）。
pub const OFFICIAL_MCP_REGISTRY_URL: &str = "https://registry.modelcontextprotocol.io";

fn is_false(value: &bool) -> bool {
    !*value
}

/// 单个 Registry 来源条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpRegistrySourceConfig {
    pub url: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
}

impl McpRegistrySourceConfig {
    #[must_use]
    pub fn official() -> Self {
        Self {
            url: OFFICIAL_MCP_REGISTRY_URL.to_owned(),
            disabled: false,
        }
    }
}

/// 内置默认来源表（仅内存投影；不得仅因缺省而写回磁盘）。
#[must_use]
pub fn default_mcp_registries() -> BTreeMap<String, McpRegistrySourceConfig> {
    BTreeMap::from([(
        OFFICIAL_MCP_REGISTRY_ALIAS.to_owned(),
        McpRegistrySourceConfig::official(),
    )])
}

/// 有效来源：配置为空时注入内置 `official`；非空则原样使用（含显式禁用）。
#[must_use]
pub fn effective_mcp_registries(
    configured: &BTreeMap<String, McpRegistrySourceConfig>,
) -> BTreeMap<String, McpRegistrySourceConfig> {
    if configured.is_empty() {
        default_mcp_registries()
    } else {
        configured.clone()
    }
}

/// 是否为内置官方别名（移除时改持久禁用，避免下次启动恢复）。
#[must_use]
pub fn is_builtin_registry_alias(alias: &str) -> bool {
    alias == OFFICIAL_MCP_REGISTRY_ALIAS
}

#[cfg(test)]
#[path = "mcp_registries_test.rs"]
mod tests;
