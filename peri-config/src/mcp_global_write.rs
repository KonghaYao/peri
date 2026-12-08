//! 全局 `settings.json` 单项 MCP / mcpRegistries 写入事务（设计 §6）。
//!
//! 只改目标全局条目与必要兼容结构；嵌套映射优先；顶层-only 在同事务整图迁移。

use std::collections::BTreeMap;

use peri_acp_types::builtin_mcp::v5::is_reserved_server_name_ignore_ascii_case;
use peri_acp_types::plugin::{ConfigSource, McpServerConfig};
use serde_json::{json, Map, Value};

use crate::mcp;
use crate::mcp_registries::{
    default_mcp_registries, is_builtin_registry_alias, McpRegistrySourceConfig,
    OFFICIAL_MCP_REGISTRY_URL,
};
use crate::system::{ConfigurationError, SourceIdentity};

/// 全局 MCP 实例名：ASCII 字母数字 / `_` / `-`，且不得占用 builtin 保留名。
///
/// Market / CLI / `apply_global_mcp_server` 共用；目录派生名在落盘前必须过这一关。
pub fn validate_global_mcp_instance_name(name: &str) -> Result<(), ConfigurationError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return Err(ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "config.mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid MCP server name '{name}' (use ASCII alphanumeric, _ or -)"),
            )),
        });
    }
    if is_reserved_server_name_ignore_ascii_case(name) {
        return Err(ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "config.mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("MCP server name '{name}' is reserved"),
            )),
        });
    }
    Ok(())
}

/// 全局 `mcpServers` 落盘布局（解析前两处候选均须合法）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalMcpServersPresence {
    /// 两处均无。
    Absent,
    /// 仅 `config.mcpServers`。
    NestedOnly,
    /// 仅顶层 `mcpServers`。
    TopLevelOnly,
    /// 两处均有；生效的是嵌套整图，顶层被遮蔽。
    Dual,
}

/// 对全局 `config.mcpServers.<name>` 的单项变更。
#[derive(Debug, Clone)]
pub enum GlobalMcpServerChange {
    /// 新装：名称不得已存在于生效映射。
    Install {
        name: String,
        config: McpServerConfig,
    },
    /// 更新：名称必须已存在于生效映射。
    Update {
        name: String,
        config: McpServerConfig,
    },
    /// 卸载：仅移除指定名称；嵌套被清空时保留空对象。
    Uninstall { name: String },
}

impl GlobalMcpServerChange {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Install { name, .. } | Self::Update { name, .. } | Self::Uninstall { name } => {
                name
            }
        }
    }
}

/// 预览结果：展示路径迁移与遮蔽，不写盘。
#[derive(Debug, Clone)]
pub struct GlobalMcpServerPreview {
    pub presence_before: GlobalMcpServersPresence,
    pub migrates_top_level_to_nested: bool,
    pub top_level_shadowed: bool,
    pub name: String,
    /// 应用后的全局文档（pretty JSON），供调用方展示差异。
    pub document: Value,
}

/// `config.mcpRegistries` 单项变更。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpRegistrySourceChange {
    /// 添加或覆盖别名。
    Upsert {
        alias: String,
        entry: McpRegistrySourceConfig,
    },
    /// 启用（`disabled = false`）；缺省内置表时物化默认来源（`peri-market`）。
    Enable { alias: String },
    /// 禁用（`disabled = true`）。
    Disable { alias: String },
    /// 移除：内置别名改为持久禁用；自定义别名删除键。
    Remove { alias: String },
}

/// 检查两处候选并返回布局；任一非法则停止。
pub fn inspect_servers_presence(
    document: &Value,
) -> Result<GlobalMcpServersPresence, ConfigurationError> {
    let nested = document
        .get("config")
        .and_then(|config| config.get("mcpServers"));
    let top_level = document.get("mcpServers");
    if let Some(value) = nested {
        parse_servers_at(value, "config.mcpServers")?;
    }
    if let Some(value) = top_level {
        parse_servers_at(value, "mcpServers")?;
    }
    Ok(match (nested.is_some(), top_level.is_some()) {
        (false, false) => GlobalMcpServersPresence::Absent,
        (true, false) => GlobalMcpServersPresence::NestedOnly,
        (false, true) => GlobalMcpServersPresence::TopLevelOnly,
        (true, true) => GlobalMcpServersPresence::Dual,
    })
}

fn parse_servers_at(value: &Value, path: &'static str) -> Result<(), ConfigurationError> {
    mcp::parse_servers(value)
        .map(|_| ())
        .map_err(|cause| ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: path,
            cause: Box::new(cause),
        })
}

fn ensure_writable_server(config: &McpServerConfig) -> Result<(), ConfigurationError> {
    match &config.source {
        None | Some(ConfigSource::Global(_)) => Ok(()),
        Some(_) => Err(ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "global MCP update cannot import non-global servers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "server source is not global",
            )),
        }),
    }
}

fn encode_server(config: &McpServerConfig) -> Result<Value, ConfigurationError> {
    ensure_writable_server(config)?;
    // `source` / `workspace_path` 为 serde(skip)，不会落盘。
    serde_json::to_value(config).map_err(ConfigurationError::Serialization)
}

fn ensure_config_object(
    document: &mut Value,
) -> Result<&mut Map<String, Value>, ConfigurationError> {
    if document.get("config").is_none() {
        document
            .as_object_mut()
            .ok_or_else(|| ConfigurationError::InvalidInput {
                source_identity: SourceIdentity::GlobalFile,
                domain: "settings root",
                cause: Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "settings root must be a JSON object",
                )),
            })?
            .insert("config".into(), json!({}));
    }
    document
        .get_mut("config")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "config",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "config must be a JSON object",
            )),
        })
}

fn ensure_nested_servers_object(
    document: &mut Value,
) -> Result<&mut Map<String, Value>, ConfigurationError> {
    let config = ensure_config_object(document)?;
    if !config.contains_key("mcpServers") {
        config.insert("mcpServers".into(), json!({}));
    }
    config
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "config.mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "config.mcpServers must be a JSON object",
            )),
        })
}

fn migrate_top_level_to_nested(document: &mut Value) -> Result<(), ConfigurationError> {
    let top = document
        .as_object_mut()
        .ok_or_else(|| ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "settings root",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "settings root must be a JSON object",
            )),
        })?
        .remove("mcpServers")
        .ok_or_else(|| ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "top-level mcpServers missing during migration",
            )),
        })?;
    parse_servers_at(&top, "mcpServers")?;
    let config = ensure_config_object(document)?;
    if config.contains_key("mcpServers") {
        return Err(ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalFile,
            domain: "config.mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "nested mcpServers appeared during top-level migration",
            )),
        });
    }
    config.insert("mcpServers".into(), top);
    Ok(())
}

fn effective_server_names(document: &Value) -> Result<Vec<String>, ConfigurationError> {
    let parsed = mcp::parse_global(document).map_err(|cause| ConfigurationError::InvalidInput {
        source_identity: SourceIdentity::GlobalFile,
        domain: "mcpServers",
        cause: Box::new(cause),
    })?;
    let mut names: Vec<_> = parsed.mcp_servers.keys().cloned().collect();
    names.sort();
    Ok(names)
}

/// 在原始 JSON 树上应用单项服务器变更；成功后文档可通过 `parse_global`。
pub fn apply_server_change(
    document: &mut Value,
    change: &GlobalMcpServerChange,
) -> Result<GlobalMcpServerPreview, ConfigurationError> {
    // 名称闸门先于任何树改写，避免拒绝时留下空 `config.mcpServers`。
    match change {
        GlobalMcpServerChange::Install { name, .. }
        | GlobalMcpServerChange::Update { name, .. } => {
            validate_global_mcp_instance_name(name)?;
        }
        GlobalMcpServerChange::Uninstall { .. } => {}
    }

    let presence_before = inspect_servers_presence(document)?;
    let migrates_top_level_to_nested = presence_before == GlobalMcpServersPresence::TopLevelOnly;
    let top_level_shadowed = presence_before == GlobalMcpServersPresence::Dual;

    if migrates_top_level_to_nested {
        migrate_top_level_to_nested(document)?;
    } else if presence_before == GlobalMcpServersPresence::Absent {
        ensure_nested_servers_object(document)?;
    } else if top_level_shadowed {
        tracing::warn!(
            target: "peri_config::mcp_global_write",
            "top-level mcpServers is shadowed by config.mcpServers; Market write keeps the top-level map"
        );
    }

    let names = effective_server_names(document)?;
    match change {
        GlobalMcpServerChange::Install { name, config } => {
            if names.iter().any(|existing| existing == name) {
                return Err(ConfigurationError::InvalidInput {
                    source_identity: SourceIdentity::GlobalFile,
                    domain: "config.mcpServers",
                    cause: Box::new(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        format!("MCP server '{name}' already exists"),
                    )),
                });
            }
            let encoded = encode_server(config)?;
            ensure_nested_servers_object(document)?.insert(name.clone(), encoded);
        }
        GlobalMcpServerChange::Update { name, config } => {
            if !names.iter().any(|existing| existing == name) {
                return Err(ConfigurationError::InvalidInput {
                    source_identity: SourceIdentity::GlobalFile,
                    domain: "config.mcpServers",
                    cause: Box::new(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("MCP server '{name}' not found"),
                    )),
                });
            }
            let encoded = encode_server(config)?;
            ensure_nested_servers_object(document)?.insert(name.clone(), encoded);
        }
        GlobalMcpServerChange::Uninstall { name } => {
            if !names.iter().any(|existing| existing == name) {
                return Err(ConfigurationError::InvalidInput {
                    source_identity: SourceIdentity::GlobalFile,
                    domain: "config.mcpServers",
                    cause: Box::new(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("MCP server '{name}' not found"),
                    )),
                });
            }
            // 最后一个嵌套实例移除后保留空对象，防止被遮蔽的顶层意外恢复。
            ensure_nested_servers_object(document)?.remove(name);
        }
    }

    // 写回前整图校验（双映射均存在时两者都查）。
    mcp::parse_global(document).map_err(|cause| ConfigurationError::InvalidInput {
        source_identity: SourceIdentity::GlobalFile,
        domain: "mcpServers",
        cause: Box::new(cause),
    })?;

    Ok(GlobalMcpServerPreview {
        presence_before,
        migrates_top_level_to_nested,
        top_level_shadowed,
        name: change.name().to_owned(),
        document: document.clone(),
    })
}

fn read_registries_map(
    document: &Value,
) -> Result<BTreeMap<String, McpRegistrySourceConfig>, ConfigurationError> {
    let Some(value) = document
        .get("config")
        .and_then(|config| config.get("mcpRegistries"))
    else {
        return Ok(BTreeMap::new());
    };
    serde_json::from_value(value.clone()).map_err(|cause| ConfigurationError::InvalidInput {
        source_identity: SourceIdentity::GlobalFile,
        domain: "config.mcpRegistries",
        cause: Box::new(cause),
    })
}

fn write_registries_map(
    document: &mut Value,
    registries: &BTreeMap<String, McpRegistrySourceConfig>,
) -> Result<(), ConfigurationError> {
    let config = ensure_config_object(document)?;
    if registries.is_empty() {
        config.remove("mcpRegistries");
        return Ok(());
    }
    let encoded = serde_json::to_value(registries).map_err(ConfigurationError::Serialization)?;
    config.insert("mcpRegistries".into(), encoded);
    Ok(())
}

fn materialize_registries_for_edit(
    configured: &BTreeMap<String, McpRegistrySourceConfig>,
) -> BTreeMap<String, McpRegistrySourceConfig> {
    if configured.is_empty() {
        default_mcp_registries()
    } else {
        configured.clone()
    }
}

/// 在原始 JSON 树上应用 mcpRegistries 变更。
pub fn apply_registry_change(
    document: &mut Value,
    change: &McpRegistrySourceChange,
) -> Result<BTreeMap<String, McpRegistrySourceConfig>, ConfigurationError> {
    let configured = read_registries_map(document)?;
    let mut registries = materialize_registries_for_edit(&configured);

    match change {
        McpRegistrySourceChange::Upsert { alias, entry } => {
            registries.insert(alias.clone(), entry.clone());
        }
        McpRegistrySourceChange::Enable { alias } => {
            let entry =
                registries
                    .get_mut(alias)
                    .ok_or_else(|| ConfigurationError::InvalidInput {
                        source_identity: SourceIdentity::GlobalFile,
                        domain: "config.mcpRegistries",
                        cause: Box::new(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("registry alias '{alias}' not found"),
                        )),
                    })?;
            entry.disabled = false;
        }
        McpRegistrySourceChange::Disable { alias } => {
            let entry =
                registries
                    .get_mut(alias)
                    .ok_or_else(|| ConfigurationError::InvalidInput {
                        source_identity: SourceIdentity::GlobalFile,
                        domain: "config.mcpRegistries",
                        cause: Box::new(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("registry alias '{alias}' not found"),
                        )),
                    })?;
            entry.disabled = true;
        }
        McpRegistrySourceChange::Remove { alias } => {
            if is_builtin_registry_alias(alias) {
                let entry = registries.entry(alias.clone()).or_insert_with(|| {
                    // 内置别名不在默认表中时（official）回退到官方基址。
                    let url = default_mcp_registries()
                        .get(alias)
                        .map(|default| default.url.clone())
                        .unwrap_or_else(|| OFFICIAL_MCP_REGISTRY_URL.to_owned());
                    McpRegistrySourceConfig {
                        url,
                        disabled: false,
                    }
                });
                entry.disabled = true;
            } else if registries.remove(alias).is_none() {
                return Err(ConfigurationError::InvalidInput {
                    source_identity: SourceIdentity::GlobalFile,
                    domain: "config.mcpRegistries",
                    cause: Box::new(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("registry alias '{alias}' not found"),
                    )),
                });
            }
        }
    }

    write_registries_map(document, &registries)?;
    Ok(registries)
}

#[cfg(test)]
#[path = "mcp_global_write_test.rs"]
mod tests;
