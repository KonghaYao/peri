//! 全局/项目 `.mcp.json` 的服务器移除与 disabled 写回。

use std::path::Path;

use super::{atomic_write_json, config_exists, map_core_error, McpConfigError, McpConfigFile};

/// 从配置文件中删除指定的 MCP 服务器
/// 优先尝试项目级 .mcp.json，未找到则尝试全局 `.mcp.json`
pub fn remove_server_from_config(cwd: &Path, server_name: &str) -> Result<(), McpConfigError> {
    let global_path = peri_config::io::global_mcp_config_path();
    remove_server_from_config_with_paths(cwd, &global_path, server_name)
}

/// 内部实现：允许注入全局路径（便于测试）
///
/// 写入口语义：**修改前**校验全部相关 server map，**修改后**再次校验待写结果；
/// 任一步失败都不调用 `atomic_write_json`、不改动任何字节。删除非法条目也拒绝
/// ——非法配置需先由用户修复，删除不是修复通道。
pub(crate) fn remove_server_from_config_with_paths(
    cwd: &Path,
    global_path: &Path,
    server_name: &str,
) -> Result<(), McpConfigError> {
    // 1. 尝试项目级删除
    let project_path = cwd.join(".mcp.json");
    if config_exists(&project_path)? {
        let content =
            peri_config::io::read_text(&project_path).map_err(|e| McpConfigError::ReadError {
                path: project_path.display().to_string(),
                source: e,
            })?;

        let mut config: McpConfigFile =
            serde_json::from_str(&content).map_err(|e| McpConfigError::ParseError {
                path: project_path.display().to_string(),
                source: e,
            })?;

        if config.mcp_servers.contains_key(server_name) {
            config.mcp_servers.remove(server_name);
            super::validate_config(&config)?;
            let value = serde_json::to_value(&config).map_err(|e| McpConfigError::WriteError {
                path: project_path.display().to_string(),
                source: e.into(),
            })?;
            atomic_write_json(&project_path, &value)?;
            return Ok(());
        }
    }

    // 2. 尝试全局 `.mcp.json` 删除（只操作顶层 mcpServers）
    if config_exists(global_path)? {
        let content =
            peri_config::io::read_text(global_path).map_err(|e| McpConfigError::ReadError {
                path: global_path.display().to_string(),
                source: e,
            })?;

        let mut value: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| McpConfigError::ParseError {
                path: global_path.display().to_string(),
                source: e,
            })?;

        validate_value_servers(&value, global_path)?;
        let removed = value
            .get_mut("mcpServers")
            .and_then(|servers| servers.as_object_mut())
            .and_then(|servers| servers.remove(server_name))
            .is_some();

        if removed {
            validate_value_servers(&value, global_path)?;
            atomic_write_json(global_path, &value)?;
            return Ok(());
        }
    }

    // 未在任何配置中找到该 server，幂等返回
    Ok(())
}

/// 校验 `.mcp.json` Value 的 schema 与 server 组合约束。
fn validate_value_servers(value: &serde_json::Value, path: &Path) -> Result<(), McpConfigError> {
    let parsed =
        peri_config::mcp::parse_project(value).map_err(|error| map_core_error(error, path))?;
    peri_config::mcp::validate_config(&parsed).map_err(|error| map_core_error(error, path))
}

/// 在配置文件中设置指定 MCP 服务器的 disabled 状态
/// 优先尝试项目级 .mcp.json，未找到则尝试全局 `.mcp.json`
pub fn set_server_disabled(
    cwd: &Path,
    server_name: &str,
    disabled: bool,
) -> Result<(), McpConfigError> {
    let global_path = peri_config::io::global_mcp_config_path();
    set_server_disabled_with_paths(cwd, &global_path, server_name, disabled)
}

/// 写回前置校验（M7）：`disabled = true` 不得与既有 `system_mcp = true` 组合。
///
/// 写回路径不得成为绕过配置契约的通道，也不得静默去掉其中一个开关：直接以
/// typed 错误拒绝本次写入，既有文件保持原样（下一个会话仍能正常加载）。
fn ensure_disable_allowed(
    server_name: &str,
    entry: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), McpConfigError> {
    if entry.get("system_mcp").and_then(serde_json::Value::as_bool) == Some(true) {
        return Err(McpConfigError::InvalidServer {
            server_name: server_name.to_string(),
            source: peri_acp_types::plugin::McpServerConfigValidationError::DisabledWithSystemMcp,
        });
    }
    Ok(())
}

/// 内部实现：允许注入全局路径（便于测试）
pub(crate) fn set_server_disabled_with_paths(
    cwd: &Path,
    global_path: &Path,
    server_name: &str,
    disabled: bool,
) -> Result<(), McpConfigError> {
    // 1. 尝试项目级
    let project_path = cwd.join(".mcp.json");
    if config_exists(&project_path)? {
        let content =
            peri_config::io::read_text(&project_path).map_err(|e| McpConfigError::ReadError {
                path: project_path.display().to_string(),
                source: e,
            })?;

        let mut value: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| McpConfigError::ParseError {
                path: project_path.display().to_string(),
                source: e,
            })?;

        peri_config::mcp::parse_project(&value)
            .map_err(|error| map_core_error(error, &project_path))?;

        if let Some(server_obj) = value
            .get_mut("mcpServers")
            .and_then(|s| s.get_mut(server_name))
            .and_then(|s| s.as_object_mut())
        {
            if disabled {
                ensure_disable_allowed(server_name, server_obj)?;
                server_obj.insert("disabled".to_string(), serde_json::Value::Bool(true));
            } else {
                server_obj.remove("disabled");
            }
            peri_config::mcp::parse_project(&value)
                .map_err(|error| map_core_error(error, &project_path))?;
            atomic_write_json(&project_path, &value)?;
            return Ok(());
        }
    }

    // 2. 尝试全局 `.mcp.json`（只操作顶层 mcpServers）
    if config_exists(global_path)? {
        let content =
            peri_config::io::read_text(global_path).map_err(|e| McpConfigError::ReadError {
                path: global_path.display().to_string(),
                source: e,
            })?;

        let mut value: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| McpConfigError::ParseError {
                path: global_path.display().to_string(),
                source: e,
            })?;

        validate_value_servers(&value, global_path)?;

        let mut updated = false;
        if let Some(server_obj) = value
            .get_mut("mcpServers")
            .and_then(|s| s.get_mut(server_name))
            .and_then(|s| s.as_object_mut())
        {
            if disabled {
                ensure_disable_allowed(server_name, server_obj)?;
                server_obj.insert("disabled".to_string(), serde_json::Value::Bool(true));
            } else {
                server_obj.remove("disabled");
            }
            updated = true;
        }

        if updated {
            validate_value_servers(&value, global_path)?;
            atomic_write_json(global_path, &value)?;
        }
        return Ok(());
    }

    Ok(())
}
