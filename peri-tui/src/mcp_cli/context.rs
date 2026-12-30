//! 配置权威打开与测试隔离。
//!
//! 全局 settings 路径优先 `--config-file` / `set_global_config_path`；
//! 其次 `PERI_HOME/settings.json`（测试隔离，禁止写开发者 ~/.peri）。
//! 全局 MCP 配置固定为全局 settings 同目录的 `.mcp.json`。

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use peri_config::source::McpConfigurationSource;
use peri_config::{
    ConfigurationScope, ConfigurationSnapshot, ConfigurationSystem, GlobalMcpServerChange,
    GlobalMcpServerPreview, McpRegistrySourceChange,
};

/// 解析本次 MCP CLI 使用的全局 settings 路径。
///
/// 优先级：`set_global_config_path` / `--config-file` 非默认路径 >
/// `PERI_HOME/settings.json` > 默认 `~/.peri/settings.json`。
pub fn resolve_global_settings_path() -> PathBuf {
    let configured = crate::config::config_path();
    let default = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".peri")
        .join("settings.json");
    if configured != default {
        return configured;
    }
    if let Ok(home) = std::env::var("PERI_HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("settings.json");
        }
    }
    configured
}

/// 打开可写配置权威（绝对 cwd + 全局 settings）。
pub fn open_authority() -> Result<McpCliContext> {
    let cwd = std::env::current_dir()
        .context("resolve cwd")?
        .canonicalize()
        .context("canonicalize cwd")?;
    let mut global = resolve_global_settings_path();
    if !global.is_absolute() {
        global = cwd.join(global);
    }
    // 确保父目录存在，便于空环境首次写入。
    if let Some(parent) = global.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let scope = ConfigurationScope::try_new(cwd, global)
        .map_err(|e| anyhow!("invalid configuration scope: {e:?}"))?;
    let system = ConfigurationSystem::new(Arc::new(McpConfigurationSource));
    let snapshot = system
        .resolve(scope.clone())
        .map_err(|e| anyhow!("resolve configuration: {e}"))?;
    Ok(McpCliContext {
        system,
        scope,
        snapshot,
    })
}

pub struct McpCliContext {
    pub system: ConfigurationSystem,
    pub scope: ConfigurationScope,
    pub snapshot: Arc<ConfigurationSnapshot>,
}

impl McpCliContext {
    pub fn preview_server(&self, change: &GlobalMcpServerChange) -> Result<GlobalMcpServerPreview> {
        self.system
            .preview_global_mcp_server(&self.scope, self.snapshot.revision(), change)
            .map_err(|e| anyhow!("preview MCP change: {e}"))
    }

    pub fn apply_server(&mut self, change: &GlobalMcpServerChange) -> Result<()> {
        self.snapshot = self
            .system
            .apply_global_mcp_server(&self.scope, self.snapshot.revision(), change)
            .map_err(|e| anyhow!("apply MCP change: {e}"))?;
        Ok(())
    }

    pub fn preview_registries(
        &self,
        change: &McpRegistrySourceChange,
    ) -> Result<std::collections::BTreeMap<String, peri_config::McpRegistrySourceConfig>> {
        self.system
            .preview_mcp_registries(&self.scope, self.snapshot.revision(), change)
            .map_err(|e| anyhow!("preview registries: {e}"))
    }

    pub fn apply_registries(&mut self, change: &McpRegistrySourceChange) -> Result<()> {
        self.snapshot = self
            .system
            .apply_mcp_registries(&self.scope, self.snapshot.revision(), change)
            .map_err(|e| anyhow!("apply registries: {e}"))?;
        Ok(())
    }

    pub fn global_mcp_path(&self) -> PathBuf {
        peri_config::mcp::global_mcp_path(&self.scope.global_settings)
    }
}

/// 测试辅助：将全局 settings 重定向到 tempfile，并同步 PERI_HOME。
#[cfg(test)]
pub struct IsolatedConfigHome {
    pub temp: tempfile::TempDir,
    previous_path: PathBuf,
    previous_peri_home: Option<std::ffi::OsString>,
}

#[cfg(test)]
impl IsolatedConfigHome {
    pub fn enter() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let settings = temp.path().join("settings.json");
        let previous_path = crate::config::config_path();
        let previous_peri_home = std::env::var_os("PERI_HOME");
        // SAFETY: tests that use this guard are #[serial] or exclusive.
        unsafe {
            std::env::set_var("PERI_HOME", temp.path());
        }
        crate::config::set_global_config_path(Some(settings));
        Self {
            temp,
            previous_path,
            previous_peri_home,
        }
    }

    pub fn settings_path(&self) -> PathBuf {
        self.temp.path().join("settings.json")
    }

    pub fn write_settings(&self, json: &str) {
        std::fs::write(self.settings_path(), json).expect("write isolated settings");
    }
}

#[cfg(test)]
impl Drop for IsolatedConfigHome {
    fn drop(&mut self) {
        crate::config::set_global_config_path(Some(self.previous_path.clone()));
        // SAFETY: paired with enter().
        unsafe {
            match &self.previous_peri_home {
                Some(v) => std::env::set_var("PERI_HOME", v),
                None => std::env::remove_var("PERI_HOME"),
            }
        }
    }
}
