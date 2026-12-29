//! 全局 `.mcp.json` 单项 MCP / `settings.json` `mcpRegistries` 写入事务。
//!
//! MCP 只改 `.mcp.json` 顶层 `mcpServers`，保留其它顶层键与条目扩展字段。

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
            source_identity: SourceIdentity::GlobalMcpFile,
            domain: "mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid MCP server name '{name}' (use ASCII alphanumeric, _ or -)"),
            )),
        });
    }
    if is_reserved_server_name_ignore_ascii_case(name) {
        return Err(ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalMcpFile,
            domain: "mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("MCP server name '{name}' is reserved"),
            )),
        });
    }
    Ok(())
}

/// 对全局 `.mcp.json` `mcpServers.<name>` 的单项变更。
#[derive(Debug, Clone)]
pub enum GlobalMcpServerChange {
    /// 新装：名称不得已存在 `mcpServers`。
    Install {
        name: String,
        config: McpServerConfig,
    },
    /// 更新：名称必须已存在于 `mcpServers`。
    Update {
        name: String,
        config: McpServerConfig,
    },
    /// 卸载：仅移除指定名称；清空时保留空对象。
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

/// 预览结果：只包含目标名称与应用后的全局文档，不写盘。
#[derive(Debug, Clone)]
pub struct GlobalMcpServerPreview {
    pub name: String,
    /// 应用后的全局 `.mcp.json` 文档（pretty JSON），供调用方展示差异。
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

fn ensure_writable_server(config: &McpServerConfig) -> Result<(), ConfigurationError> {
    match &config.source {
        None | Some(ConfigSource::Global(_)) => Ok(()),
        Some(_) => Err(ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalMcpFile,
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

/// 全局 MCP 写事务的 `.mcp.json` 顶层 `mcpServers` 对象。
fn ensure_servers_object(
    document: &mut Value,
) -> Result<&mut Map<String, Value>, ConfigurationError> {
    let root = document
        .as_object_mut()
        .ok_or_else(|| ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalMcpFile,
            domain: "mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "MCP config root must be a JSON object",
            )),
        })?;
    if !root.contains_key("mcpServers") {
        root.insert("mcpServers".into(), json!({}));
    }
    root.get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| ConfigurationError::InvalidInput {
            source_identity: SourceIdentity::GlobalMcpFile,
            domain: "mcpServers",
            cause: Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "mcpServers must be a JSON object",
            )),
        })
}

fn parse_mcp_document(document: &Value) -> Result<mcp::McpConfigFile, ConfigurationError> {
    mcp::parse_project(document).map_err(|cause| ConfigurationError::InvalidInput {
        source_identity: SourceIdentity::GlobalMcpFile,
        domain: "mcpServers",
        cause: Box::new(cause),
    })
}

/// 在 `.mcp.json` 原始 JSON 树上应用单项服务器变更；只改顶层 `mcpServers`。
pub fn apply_server_change(
    document: &mut Value,
    change: &GlobalMcpServerChange,
) -> Result<GlobalMcpServerPreview, ConfigurationError> {
    // 名称闸门先于任何树改写，避免拒绝时留下空 `mcpServers`。
    match change {
        GlobalMcpServerChange::Install { name, .. }
        | GlobalMcpServerChange::Update { name, .. } => {
            validate_global_mcp_instance_name(name)?;
        }
        GlobalMcpServerChange::Uninstall { .. } => {}
    }

    let parsed = parse_mcp_document(document)?;
    let mut names: Vec<_> = parsed.mcp_servers.keys().cloned().collect();
    names.sort();
    match change {
        GlobalMcpServerChange::Install { name, config } => {
            if names.iter().any(|existing| existing == name) {
                return Err(ConfigurationError::InvalidInput {
                    source_identity: SourceIdentity::GlobalMcpFile,
                    domain: "mcpServers",
                    cause: Box::new(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        format!("MCP server '{name}' already exists"),
                    )),
                });
            }
            let encoded = encode_server(config)?;
            ensure_servers_object(document)?.insert(name.clone(), encoded);
        }
        GlobalMcpServerChange::Update { name, config } => {
            if !names.iter().any(|existing| existing == name) {
                return Err(ConfigurationError::InvalidInput {
                    source_identity: SourceIdentity::GlobalMcpFile,
                    domain: "mcpServers",
                    cause: Box::new(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("MCP server '{name}' not found"),
                    )),
                });
            }
            let encoded = encode_server(config)?;
            ensure_servers_object(document)?.insert(name.clone(), encoded);
        }
        GlobalMcpServerChange::Uninstall { name } => {
            if !names.iter().any(|existing| existing == name) {
                return Err(ConfigurationError::InvalidInput {
                    source_identity: SourceIdentity::GlobalMcpFile,
                    domain: "mcpServers",
                    cause: Box::new(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!("MCP server '{name}' not found"),
                    )),
                });
            }
            // 最后一个实例移除后保留空对象，保持 `.mcp.json` 结构稳定。
            ensure_servers_object(document)?.remove(name);
        }
    }

    // 写回前整图校验。
    parse_mcp_document(document)?;

    Ok(GlobalMcpServerPreview {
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
