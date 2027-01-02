use std::path::{Path, PathBuf};

use crate::skills::{SkillRoot, SkillSource};
use tracing::debug;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::plugin::types::{
    DeclaredMarketplace, InstalledPlugins, KnownMarketplace, PluginManifest,
};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PluginSettings {
    #[serde(default, deserialize_with = "deserialize_enabled_plugins")]
    #[serde(rename = "enabledPlugins")]
    pub enabled_plugins: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_known_marketplaces")]
    #[serde(rename = "extraKnownMarketplaces")]
    pub extra_known_marketplaces: Vec<DeclaredMarketplace>,
}

/// 支持两种 enabledPlugins 格式：
/// - 数组: `["plugin-a", "plugin-b"]`
/// - 对象: `{"plugin-a": true, "plugin-b": true}`
fn deserialize_enabled_plugins<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Array(arr) => {
            let ids: Vec<String> = arr
                .into_iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            Ok(ids)
        }
        serde_json::Value::Object(map) => {
            let ids: Vec<String> = map
                .into_iter()
                .filter_map(|(k, v)| {
                    if matches!(v, serde_json::Value::Bool(true)) {
                        Some(k)
                    } else {
                        None
                    }
                })
                .collect();
            Ok(ids)
        }
        _ => Ok(Vec::new()),
    }
}

/// 支持两种 extraKnownMarketplaces 格式：
/// - 数组: `[{source, installLocation, ...}]`
/// - 对象: `{"marketplace-name": {source, installLocation, ...}}`
fn deserialize_known_marketplaces<'de, D>(
    deserializer: D,
) -> Result<Vec<DeclaredMarketplace>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Array(arr) => {
            serde_json::from_value(serde_json::Value::Array(arr)).map_err(serde::de::Error::custom)
        }
        serde_json::Value::Object(map) => {
            let mut result = Vec::new();
            for (_name, entry) in map {
                match serde_json::from_value::<DeclaredMarketplace>(entry) {
                    Ok(mkt) => result.push(mkt),
                    Err(e) => {
                        tracing::warn!(error = %e, "extraKnownMarketplaces 条目解析失败，跳过");
                    }
                }
            }
            Ok(result)
        }
        _ => Ok(Vec::new()),
    }
}

#[derive(Debug, Error)]
pub enum PluginConfigError {
    #[error("插件配置文件解析失败: {path}: {source}")]
    ParseError {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("插件配置文件读取失败: {path}: {source}")]
    ReadError {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("插件配置文件写入失败: {path}: {source}")]
    WriteError {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// 返回用户主目录：`$HOME` 优先（且要求绝对路径），否则 `dirs::home_dir()`，
/// 都不可得时用当前目录。
///
/// **用户级主目录的唯一权威**：`~/.peri` 下的 settings / skills / hooks /
/// AGENTS.md 与插件目录全部由本函数派生，各入口不得再拼一份——Windows 的
/// `dirs::home_dir()` 在 7.0.0 读 Profile known-folder
/// （SHGetKnownFolderPath），完全忽略 HOME/USERPROFILE 环境变量，而跨平台工具
/// 惯例、git-bash 与 CI/测试注入都依赖 HOME 生效；各拼一份会在 Windows 上取到
/// 不同目录（插件入口按 HOME、其余入口按 profile）。
#[must_use]
pub fn user_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 返回 `~/.peri/` 根目录，不存在时返回 fallback（当前目录）。
///
/// 主目录解析见 [`user_home`]。
#[must_use]
pub fn plugin_home() -> PathBuf {
    user_home().join(".peri")
}

/// 返回 `~/.peri/plugins/` 目录
#[must_use]
pub fn plugins_dir() -> PathBuf {
    plugin_home().join("plugins")
}

/// 返回 `~/.peri/plugins/known_marketplaces.json` 路径
#[must_use]
pub fn known_marketplaces_path() -> PathBuf {
    plugins_dir().join("known_marketplaces.json")
}

/// 返回 `~/.peri/plugins/installed_plugins.json` 路径
#[must_use]
pub fn installed_plugins_path() -> PathBuf {
    plugins_dir().join("installed_plugins.json")
}

/// 返回 `~/.peri/plugins/marketplaces/` 缓存目录
#[must_use]
pub fn marketplaces_cache_dir() -> PathBuf {
    plugins_dir().join("marketplaces")
}

/// 返回 `~/.peri/plugins/cache/` 插件版本缓存目录
#[must_use]
pub fn plugin_cache_dir() -> PathBuf {
    plugins_dir().join("cache")
}

/// 返回 `~/.peri/plugin-settings.json` 路径
#[must_use]
pub fn plugin_settings_path() -> PathBuf {
    plugin_home().join("plugin-settings.json")
}

/// 确保插件系统所需的所有子目录存在（无 CC 环境下的首次启动保障）
pub fn ensure_plugin_dirs() {
    let dirs = [plugins_dir(), marketplaces_cache_dir(), plugin_cache_dir()];
    for dir in dirs {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), error = %e, "创建插件目录失败");
        }
    }
}

fn atomic_write_json(path: &Path, data: &serde_json::Value) -> Result<(), PluginConfigError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| PluginConfigError::WriteError {
            path: path.display().to_string(),
            source: e,
        })?;
    }
    let tmp_path = path.with_extension("tmp");
    let json = serde_json::to_string_pretty(data).map_err(|e| PluginConfigError::ParseError {
        path: path.display().to_string(),
        source: e,
    })?;
    std::fs::write(&tmp_path, &json).map_err(|e| PluginConfigError::WriteError {
        path: tmp_path.display().to_string(),
        source: e,
    })?;
    std::fs::rename(&tmp_path, path).map_err(|e| PluginConfigError::WriteError {
        path: path.display().to_string(),
        source: e,
    })?;
    Ok(())
}

/// The registry itself is atomically replaced, so lock a stable sibling file.
pub(super) fn installation_lock_file(plugin_dir_root: &Path) -> std::io::Result<std::fs::File> {
    let dir = plugin_dir_root.join("plugins");
    std::fs::create_dir_all(&dir)?;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("installed_plugins.lock"))
}

pub fn load_installed_plugins(
    override_path: Option<&Path>,
) -> Result<InstalledPlugins, PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(installed_plugins_path);

    let result = if !path.exists() {
        InstalledPlugins::default()
    } else {
        let content = std::fs::read_to_string(&path).map_err(|e| PluginConfigError::ReadError {
            path: path.display().to_string(),
            source: e,
        })?;
        serde_json::from_str(&content).map_err(|e| PluginConfigError::ParseError {
            path: path.display().to_string(),
            source: e,
        })?
    };

    Ok(result)
}

pub fn save_installed_plugins(
    plugins: &InstalledPlugins,
    override_path: Option<&Path>,
) -> Result<(), PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(installed_plugins_path);
    let value = serde_json::to_value(plugins).map_err(|e| PluginConfigError::ParseError {
        path: path.display().to_string(),
        source: e,
    })?;
    atomic_write_json(&path, &value)
}

pub fn load_known_marketplaces(
    override_path: Option<&Path>,
) -> Result<Vec<KnownMarketplace>, PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(known_marketplaces_path);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(&path).map_err(|e| PluginConfigError::ReadError {
        path: path.display().to_string(),
        source: e,
    })?;

    serde_json::from_str(&content).map_err(|source| PluginConfigError::ParseError {
        path: path.display().to_string(),
        source,
    })
}

pub fn save_known_marketplaces(
    marketplaces: &[KnownMarketplace],
    override_path: Option<&Path>,
) -> Result<(), PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(known_marketplaces_path);

    let value =
        serde_json::to_value(marketplaces).map_err(|source| PluginConfigError::ParseError {
            path: path.display().to_string(),
            source,
        })?;
    atomic_write_json(&path, &value)
}

/// 仅更新 `~/.peri/plugin-settings.json` 中的 `enabledPlugins` 字段，保留文件中其他字段不变。
pub fn save_plugin_settings_enabled_plugins(
    plugin_states: &[(String, bool)],
    override_path: Option<&Path>,
) -> Result<(), PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(plugin_settings_path);

    // 读取现有文件内容以保留 unknown fields
    let mut value: serde_json::Value = if path.exists() {
        let content = std::fs::read_to_string(&path).map_err(|e| PluginConfigError::ReadError {
            path: path.display().to_string(),
            source: e,
        })?;
        serde_json::from_str(&content).map_err(|e| PluginConfigError::ParseError {
            path: path.display().to_string(),
            source: e,
        })?
    } else {
        serde_json::Value::Object(serde_json::Map::new())
    };

    // 更新 enabledPlugins 字段（对象格式: {"plugin-id": true/false, ...}）
    let mut enabled_obj = serde_json::Map::new();
    for (id, enabled) in plugin_states {
        enabled_obj.insert(id.clone(), serde_json::Value::Bool(*enabled));
    }
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "enabledPlugins".to_string(),
            serde_json::Value::Object(enabled_obj),
        );
    }

    atomic_write_json(&path, &value)
}

pub fn load_plugin_settings(
    override_path: Option<&Path>,
) -> Result<PluginSettings, PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(plugin_settings_path);
    if !path.exists() {
        return Ok(PluginSettings::default());
    }
    let content = std::fs::read_to_string(&path).map_err(|e| PluginConfigError::ReadError {
        path: path.display().to_string(),
        source: e,
    })?;
    serde_json::from_str(&content).map_err(|e| PluginConfigError::ParseError {
        path: path.display().to_string(),
        source: e,
    })
}

pub fn load_plugin_manifest(plugin_dir: &Path) -> Result<PluginManifest, PluginConfigError> {
    let manifest_path = plugin_dir.join(".peri-plugin").join("plugin.json");
    let content =
        std::fs::read_to_string(&manifest_path).map_err(|e| PluginConfigError::ReadError {
            path: manifest_path.display().to_string(),
            source: e,
        })?;
    let manifest: PluginManifest =
        serde_json::from_str(&content).map_err(|e| PluginConfigError::ParseError {
            path: manifest_path.display().to_string(),
            source: e,
        })?;
    // name 和 version 允许为空，
    // 调用方应使用 installed_plugins.json 中的 name/version 作为 fallback。
    Ok(manifest)
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;

/// Extract skill roots from plugin manifest.
///
/// Manifest `skills` entries are treated as paths relative to the plugin root
/// (e.g. `skills: ["./skills/"]` or `skills: ["skills/tdd"]`).
/// Each entry becomes a `SkillRoot` (`source=Plugin`, `plugin_name=plugin_name`),
/// regardless of whether it directly contains `SKILL.md` or is a container——
/// 两条形态都交给 provider 的扫描语义处理（W4b：宿主侧扫描已删除，
/// 目录叶子语义见 `mcp-packages/workspace/src/resources/skills.rs`）。
///
/// Falls back to `base_dir/skills/` as a single root when no manifest skills are declared.
pub(crate) fn extract_skills_paths(
    manifest: &PluginManifest,
    base_dir: &Path,
    plugin_name: &str,
) -> Vec<SkillRoot> {
    let mut result = Vec::new();

    // 1. manifest 显式声明（每条 entry 是相对于插件根目录的路径）
    if let Some(skills) = &manifest.skills {
        if !skills.is_empty() {
            for entry in skills {
                let skill_path = base_dir.join(entry);
                if !skill_path.is_dir() {
                    debug!(path = %skill_path.display(), "插件 skill 路径不存在，跳过");
                    continue;
                }
                result.push(SkillRoot {
                    path: skill_path,
                    source: SkillSource::Plugin,
                    plugin_name: Some(plugin_name.to_string()),
                });
            }
            return result;
        }
    }

    // 2. fallback：base_dir/skills/ 作为一个 root（由 provider 递归扫描）
    let skills_dir = base_dir.join("skills");
    if skills_dir.is_dir() {
        result.push(SkillRoot {
            path: skills_dir,
            source: SkillSource::Plugin,
            plugin_name: Some(plugin_name.to_string()),
        });
    }

    result
}

/// Extract agent directories from plugin manifest.
///
/// When the manifest declares `agents`, uses those paths directly.
/// Falls back to scanning default directories (`agents/` and `.agents/`)
/// when no agents are declared —
/// agents placed in these directories are auto-discovered.
pub(crate) fn extract_agents_paths(manifest: &PluginManifest, base_dir: &Path) -> Vec<PathBuf> {
    let mut result = Vec::new();

    // 1. manifest 显式声明
    if let Some(agents) = &manifest.agents {
        if !agents.is_empty() {
            for agent in agents {
                let agent_path = base_dir.join(&agent.path);
                if agent_path.exists() {
                    result.push(agent_path);
                } else {
                    debug!(path = %agent_path.display(), "插件 agent 路径不存在，跳过");
                }
            }
            return result;
        }
    }

    // 2. fallback：扫描默认 agent 目录（agents/ 和 .agents/）
    for dir_name in &["agents", ".agents"] {
        let agents_dir = base_dir.join(dir_name);
        if agents_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&agents_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_dir() {
                        result.push(p);
                    }
                }
            }
        }
    }

    result
}
