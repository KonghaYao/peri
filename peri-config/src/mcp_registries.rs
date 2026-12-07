//! `config.mcpRegistries`：Market 目录来源设置（别名 → URL / disabled）。
//!
//! 未配置时提供内置 `peri-market`（Peri 市场）；官方 Registry 保留为已知内置别名，
//! 可手动添加，但不再默认注入。显示默认值不改写用户文件。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// 内置 Peri 市场别名。
pub const PERI_MARKET_REGISTRY_ALIAS: &str = "peri-market";

/// 内置 Peri 市场基址（不含 `/v0.1`）。
pub const PERI_MARKET_REGISTRY_URL: &str = "https://mcp-market.netlify.app";

/// 内置官方 Registry 别名（非默认；供手动添加与旧配置识别）。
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
    /// 官方 Registry 条目：不再是默认源，保留给手动添加与旧配置迁移。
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
        PERI_MARKET_REGISTRY_ALIAS.to_owned(),
        McpRegistrySourceConfig {
            url: PERI_MARKET_REGISTRY_URL.to_owned(),
            disabled: false,
        },
    )])
}

/// 有效来源：配置为空时注入内置 `peri-market`；非空则原样使用（含显式禁用）。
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

/// 是否为内置别名（移除时改持久禁用，避免下次启动恢复）。
#[must_use]
pub fn is_builtin_registry_alias(alias: &str) -> bool {
    alias == PERI_MARKET_REGISTRY_ALIAS || alias == OFFICIAL_MCP_REGISTRY_ALIAS
}

#[cfg(test)]
#[path = "mcp_registries_test.rs"]
mod tests;
