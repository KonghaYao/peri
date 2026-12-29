//! `.mcp.json` 目标 server 的磁盘解析与校验。
//!
//! 读取工作区与全局两份 `.mcp.json`（缺文件视为空），按现有 loader 语义
//! 校验并展开 `${VAR}`，目标优先取工作区、其次全局；错误只带路径/server 名
//! 与固定规则文本，不拼接原始配置值。

use std::path::Path;

use thiserror::Error;

use peri_acp_types::plugin::{ConfigSource, McpServerConfig};

use super::{expand_server_config, McpConfigFile};

const MAX_SERVER_NAME_BYTES: usize = 256;

/// 磁盘解析后的单个 server 配置及其权威来源。
#[derive(Debug)]
pub struct ResolvedDiskServer {
    pub config: McpServerConfig,
    pub source: ConfigSource,
    pub source_label: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DiskConfigError {
    #[error("invalid MCP server name: {0}")]
    InvalidName(String),
    #[error("invalid MCP configuration file {path}: {reason}")]
    InvalidFile { path: String, reason: String },
    #[error("invalid MCP server {server} in {path}: {reason}")]
    InvalidServer {
        path: String,
        server: String,
        reason: String,
    },
    #[error("MCP server not found in .mcp.json: {server}")]
    NotFound { server: String },
}

/// 目标实例名校验：空名/控制字符/超长/builtin 保留名均在读盘前拒绝。
pub(crate) fn validate_server_name(name: &str) -> Result<(), DiskConfigError> {
    if name.is_empty()
        || name.len() > MAX_SERVER_NAME_BYTES
        || name.chars().any(char::is_control)
        || peri_acp_types::builtin_mcp::v5::is_reserved_server_name_ignore_ascii_case(name)
    {
        return Err(DiskConfigError::InvalidName(name.to_owned()));
    }
    Ok(())
}

/// 解析指定 server 的最新磁盘配置：工作区 `.mcp.json` 覆盖全局 `.mcp.json`。
///
/// 两份文件都会先按 `.mcp.json` schema 校验：任一份损坏都返回带路径的错误，
/// 不静默退回另一层。目标配置随后按现有 loader 展开 `${VAR}` 并再次校验。
pub(crate) fn resolve_server_from_disk(
    cwd: &Path,
    global_mcp_path: &Path,
    name: &str,
) -> Result<ResolvedDiskServer, DiskConfigError> {
    validate_server_name(name)?;
    let project_path = cwd.join(".mcp.json");
    let project = load_disk_config(&project_path)?;
    let global = load_disk_config(global_mcp_path)?;
    let (config, source, source_label, selected_path) =
        if let Some(config) = project.mcp_servers.get(name) {
            (
                config.clone(),
                ConfigSource::Project(project_path.clone()),
                "project",
                project_path.as_path(),
            )
        } else if let Some(config) = global.mcp_servers.get(name) {
            (
                config.clone(),
                ConfigSource::Global(global_mcp_path.to_path_buf()),
                "global",
                global_mcp_path,
            )
        } else {
            return Err(DiskConfigError::NotFound {
                server: name.to_owned(),
            });
        };

    let mut config = expand_server_config(&config);
    config.source = Some(source.clone());
    let mut selected = McpConfigFile::default();
    selected.mcp_servers.insert(name.to_owned(), config.clone());
    validate_file_config(&selected, selected_path)?;
    Ok(ResolvedDiskServer {
        config,
        source,
        source_label,
    })
}

fn load_disk_config(path: &Path) -> Result<McpConfigFile, DiskConfigError> {
    let path_label = path.display().to_string();
    let exists = peri_config::io::exists(path).map_err(|error| DiskConfigError::InvalidFile {
        path: path_label.clone(),
        reason: format!("read failed: {}", sanitize_reason(&error.to_string())),
    })?;
    if !exists {
        return Ok(McpConfigFile::default());
    }
    let content =
        peri_config::io::read_text(path).map_err(|error| DiskConfigError::InvalidFile {
            path: path_label.clone(),
            reason: format!("read failed: {}", sanitize_reason(&error.to_string())),
        })?;
    let value: serde_json::Value =
        serde_json::from_str(&content).map_err(|error| DiskConfigError::InvalidFile {
            path: path_label.clone(),
            reason: sanitize_reason(&error.to_string()),
        })?;
    let config =
        peri_config::mcp::parse_project(&value).map_err(|error| DiskConfigError::InvalidFile {
            path: path_label.clone(),
            reason: core_error_reason(error),
        })?;
    validate_file_config(&config, path)?;
    Ok(config)
}

fn validate_file_config(config: &McpConfigFile, path: &Path) -> Result<(), DiskConfigError> {
    match peri_config::mcp::validate_config(config) {
        Ok(()) => Ok(()),
        Err(peri_config::mcp::McpConfigError::InvalidServer {
            server_name,
            source,
        }) => Err(DiskConfigError::InvalidServer {
            path: path.display().to_string(),
            server: server_name,
            reason: sanitize_reason(&source.to_string()),
        }),
        Err(other) => Err(DiskConfigError::InvalidFile {
            path: path.display().to_string(),
            reason: core_error_reason(other),
        }),
    }
}

fn core_error_reason(error: peri_config::mcp::McpConfigError) -> String {
    match error {
        peri_config::mcp::McpConfigError::InvalidConfig(source) => {
            sanitize_reason(&source.to_string())
        }
        peri_config::mcp::McpConfigError::InvalidServer {
            server_name,
            source,
        } => format!(
            "server {server_name}: {}",
            sanitize_reason(&source.to_string())
        ),
        peri_config::mcp::McpConfigError::InvalidCacheEnvironment => {
            "PERI_MCP_CACHE is invalid".into()
        }
    }
}

/// 动态原因走共享脱敏；schema 错误里 serde 可能引用原始字面量，先擦除引号内容。
fn sanitize_reason(reason: &str) -> String {
    peri_config::mcp_redact::redact_text(&scrub_quoted_literals(reason))
}

fn scrub_quoted_literals(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut quote = None;
    let mut escaped = false;
    for ch in message.chars() {
        if let Some(delimiter) = quote {
            if delimiter == '"' && escaped {
                escaped = false;
            } else if delimiter == '"' && ch == '\\' {
                escaped = true;
            } else if ch == delimiter {
                out.push(delimiter);
                out.push_str("<redacted>");
                out.push(delimiter);
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '`' {
            quote = Some(ch);
        } else {
            out.push(ch);
        }
    }
    if let Some(delimiter) = quote {
        out.push(delimiter);
        out.push_str("<redacted>");
        out.push(delimiter);
    }
    out
}
