use super::Error;
use super::InstallScope;
use super::Path;
use super::PathBuf;
use super::PluginConfigError;
use crate::plugin::marketplace::{
    directory_location, read_manifest_from_path, registered_index, registered_location,
};
use crate::plugin::types::MarketplaceManifest;

// ─── Plugin Discovery ──────────────────────────────────────────────────

/// 在所有已知 marketplace 中查找插件，返回找到的 marketplace 名称。
///
/// 当 `plugin install <name>` 未指定 @marketplace 时使用此函数进行自动发现。
pub fn find_plugin_in_marketplaces(
    plugin_name: &str,
    marketplace_cache_dir: &Path,
) -> Result<String, InstallerError> {
    let registry = marketplace_cache_dir.with_file_name("known_marketplaces.json");
    let known = crate::plugin::config::load_known_marketplaces(Some(&registry))?;

    for mkt in &known {
        let mkt_name = crate::plugin::marketplace::MarketplaceManager::extract_name(&mkt.source);
        let Some(location) = registered_location(mkt, marketplace_cache_dir) else {
            continue;
        };
        match read_manifest_from_path(&location.manifest) {
            Ok(manifest) => {
                if manifest.plugins.iter().any(|p| p.name == plugin_name) {
                    return Ok(mkt_name);
                }
            }
            Err(_) => continue, // 该 marketplace 不可用，跳过
        }
    }
    Err(InstallerError::PluginNotFound {
        name: plugin_name.into(),
        marketplace: "所有已配置的 marketplace".into(),
    })
}

// ─── Error & Types ────────────────────────────────────────────────────

#[derive(Debug, Error)]
pub enum InstallerError {
    #[error("插件未找到: {name} (marketplace: {marketplace})")]
    PluginNotFound { name: String, marketplace: String },
    #[error("复制失败: {src} -> {dst}")]
    CopyFailed {
        src: PathBuf,
        dst: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("配置错误: {0}")]
    ConfigError(#[from] PluginConfigError),
    #[error("Settings 错误: {0}")]
    SettingsError(String),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct PluginUpdateInfo {
    pub plugin_id: String,
    pub current_version: String,
    pub latest_version: String,
}

// ─── Utility Functions ────────────────────────────────────────────────

pub(crate) fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_name = entry.file_name();
        if file_name == ".git" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&file_name);
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// 从 marketplace 条目生成合成 plugin.json（用于无原生 manifest 的 MCP 插件）
pub(crate) fn generate_synthetic_manifest(
    target_dir: &Path,
    marketplace_plugin: &crate::plugin::types::MarketplacePlugin,
) -> Result<(), std::io::Error> {
    let mut manifest = serde_json::Map::new();
    manifest.insert("name".into(), serde_json::json!(marketplace_plugin.name));
    if !marketplace_plugin.version.is_empty() {
        manifest.insert(
            "version".into(),
            serde_json::json!(marketplace_plugin.version),
        );
    }
    if !marketplace_plugin.description.is_empty() {
        manifest.insert(
            "description".into(),
            serde_json::json!(marketplace_plugin.description),
        );
    }
    if let Some(ref author) = marketplace_plugin.author {
        if let Ok(val) = serde_json::to_value(author) {
            manifest.insert("author".into(), val);
        }
    }

    if let Some(mcp_servers) = marketplace_plugin.extra.get("mcpServers") {
        manifest.insert("mcpServers".into(), mcp_servers.clone());
    }

    let claude_plugin_dir = target_dir.join(".claude-plugin");
    std::fs::create_dir_all(&claude_plugin_dir)?;
    let manifest_path = claude_plugin_dir.join("plugin.json");
    let json = serde_json::to_string_pretty(&manifest)?;
    std::fs::write(&manifest_path, json)?;

    Ok(())
}

pub(crate) fn get_marketplace_manifest(
    marketplace: &str,
    marketplace_cache_dir: &Path,
    claude_dir: &Path,
) -> Result<(MarketplaceManifest, Option<PathBuf>), InstallerError> {
    manifest_from_registry(
        marketplace,
        marketplace_cache_dir,
        &claude_dir.join("plugins/known_marketplaces.json"),
    )
}

pub(super) fn manifest_from_registry(
    marketplace: &str,
    marketplace_cache_dir: &Path,
    registry: &Path,
) -> Result<(MarketplaceManifest, Option<PathBuf>), InstallerError> {
    let known = crate::plugin::config::load_known_marketplaces(Some(registry))?;
    let registration = registered_index(marketplace, &known, marketplace_cache_dir)
        .map_err(|e| InstallerError::SettingsError(e.to_string()))?;
    let location = match registration {
        Some(index) => registered_location(&known[index], marketplace_cache_dir),
        // Older installations can have a cached catalog without a registry entry.
        None => directory_location(marketplace_cache_dir.join(marketplace)),
    }
    .ok_or_else(|| InstallerError::PluginNotFound {
        name: String::new(),
        marketplace: marketplace.into(),
    })?;
    let manifest = read_manifest_from_path(&location.manifest)
        .map_err(|e| InstallerError::SettingsError(e.to_string()))?;
    Ok((manifest, location.source_root))
}

pub(crate) fn atomic_write_settings(
    path: &Path,
    value: &serde_json::Value,
) -> Result<(), InstallerError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| InstallerError::SettingsError(e.to_string()))?;
    let tmp_path = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp_path, &json)?;
    std::fs::rename(&tmp_path, path)
        .map_err(|e| InstallerError::SettingsError(format!("rename 失败: {e}")))?;
    Ok(())
}

pub fn update_enabled_plugins(
    plugin_id: &str,
    scope: InstallScope,
    claude_dir: &Path,
    project_dir: Option<&Path>,
) -> Result<(), InstallerError> {
    let settings_path = enabled_plugins_settings_path(scope, claude_dir, project_dir)?;

    let mut value = if settings_path.exists() {
        let content = std::fs::read_to_string(&settings_path)?;
        serde_json::from_str(&content)
            .map_err(|error| InstallerError::SettingsError(error.to_string()))?
    } else {
        serde_json::Value::Object(serde_json::Map::new())
    };

    let obj = value.as_object_mut().ok_or_else(|| {
        InstallerError::SettingsError("plugin settings must be a JSON object".into())
    })?;
    let enabled = obj
        .entry("enabledPlugins")
        .or_insert(serde_json::Value::Object(serde_json::Map::new()));

    if let Some(arr) = enabled.as_array() {
        let map: serde_json::Map<String, serde_json::Value> = arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(|s| (s.to_string(), serde_json::Value::Bool(true)))
            .collect();
        *enabled = serde_json::Value::Object(map);
    }

    let enabled = enabled.as_object_mut().ok_or_else(|| {
        InstallerError::SettingsError("enabledPlugins must be an object or array".into())
    })?;
    enabled.insert(plugin_id.to_string(), serde_json::Value::Bool(true));

    atomic_write_settings(&settings_path, &value)
}

/// 让启用状态跟随插件 ID 的重命名；不新增条目，也不改变已有的布尔值。
pub fn rename_enabled_plugin(
    old_id: &str,
    new_id: &str,
    scope: InstallScope,
    claude_dir: &Path,
    project_dir: Option<&Path>,
) -> Result<bool, InstallerError> {
    let settings_path = enabled_plugins_settings_path(scope, claude_dir, project_dir)?;
    if !settings_path.exists() {
        return Ok(false);
    }
    let content = std::fs::read_to_string(&settings_path)?;
    let mut value: serde_json::Value = serde_json::from_str(&content)
        .map_err(|error| InstallerError::SettingsError(error.to_string()))?;
    let Some(enabled) = value
        .as_object_mut()
        .and_then(|obj| obj.get_mut("enabledPlugins"))
        .and_then(|enabled| enabled.as_object_mut())
    else {
        return Ok(false);
    };
    let Some(state) = enabled.remove(old_id) else {
        return Ok(false);
    };
    enabled.entry(new_id.to_string()).or_insert(state);
    atomic_write_settings(&settings_path, &value)?;
    Ok(true)
}

pub fn remove_from_enabled_plugins(
    plugin_id: &str,
    scope: &InstallScope,
    claude_dir: &Path,
    project_dir: Option<&Path>,
) -> Result<(), InstallerError> {
    let settings_path = enabled_plugins_settings_path(*scope, claude_dir, project_dir)?;

    if !settings_path.exists() {
        return Ok(());
    }

    let content = std::fs::read_to_string(&settings_path)?;
    let mut value: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| InstallerError::SettingsError(e.to_string()))?;

    if let Some(obj) = value.as_object_mut() {
        if let Some(enabled) = obj.get_mut("enabledPlugins") {
            if let Some(arr) = enabled.as_array_mut() {
                arr.retain(|v| v.as_str() != Some(plugin_id));
            } else if let Some(map) = enabled.as_object_mut() {
                map.remove(plugin_id);
            }
        }
    }

    atomic_write_settings(&settings_path, &value)
}

pub(super) fn enabled_plugins_settings_path(
    scope: InstallScope,
    claude_dir: &Path,
    project_dir: Option<&Path>,
) -> Result<PathBuf, InstallerError> {
    match scope {
        InstallScope::User => Ok(claude_dir.join("settings.json")),
        InstallScope::Project | InstallScope::Local => {
            let project_dir = project_dir.ok_or_else(|| {
                InstallerError::SettingsError(
                    "project and local plugin scopes require a session directory".into(),
                )
            })?;
            if !project_dir.is_absolute() {
                return Err(InstallerError::SettingsError(
                    "plugin session directory must be absolute".into(),
                ));
            }
            if !project_dir.is_dir() {
                return Err(InstallerError::SettingsError(
                    "plugin session directory must exist".into(),
                ));
            }
            let filename = if scope == InstallScope::Local {
                "settings.local.json"
            } else {
                "settings.json"
            };
            Ok(project_dir.join(".claude").join(filename))
        }
    }
}

/// 匹配 project_path：两者都为 None，或者路径字符串匹配
pub(crate) fn match_project_path(stored: Option<&str>, given: Option<&Path>) -> bool {
    match (stored, given) {
        (None, None) => true,
        (None, Some(_)) => false,
        (Some(_), None) => false,
        (Some(stored), Some(given)) => Path::new(stored) == given,
    }
}

pub(super) fn installation_for_mutation<'record>(
    installed: &'record crate::plugin::types::InstalledPlugins,
    plugin_id: &str,
    scope: InstallScope,
    project_dir: Option<&Path>,
) -> Result<&'record crate::plugin::types::InstalledPlugin, InstallerError> {
    let project_dir = if scope == InstallScope::User {
        None
    } else {
        project_dir
    };
    let records = installed
        .plugins
        .iter()
        .filter(|record| {
            record.id == plugin_id
                && record.scope == scope
                && match_project_path((record.project_path).as_deref(), project_dir)
        })
        .collect::<Vec<_>>();
    match records.as_slice() {
        [record] => Ok(record),
        [] => {
            let (name, marketplace) = plugin_id.split_once('@').unwrap_or((plugin_id, ""));
            Err(InstallerError::PluginNotFound {
                name: name.into(),
                marketplace: marketplace.into(),
            })
        }
        _ => Err(InstallerError::SettingsError(
            "plugin installation scope is ambiguous".into(),
        )),
    }
}

/// 清理插件 ID 中的特殊字符，用于目录名
pub(crate) fn sanitize_plugin_id(plugin_id: &str) -> String {
    plugin_id
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}
