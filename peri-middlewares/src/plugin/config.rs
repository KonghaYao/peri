use std::path::{Path, PathBuf};

use crate::skills::{SkillRoot, SkillSource};
use tracing::debug;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::plugin::types::{
    DeclaredMarketplace, InstalledPlugins, KnownMarketplace, PluginManifest,
};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ClaudeSettings {
    #[serde(default, deserialize_with = "deserialize_enabled_plugins")]
    #[serde(rename = "enabledPlugins")]
    pub enabled_plugins: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_known_marketplaces")]
    #[serde(rename = "extraKnownMarketplaces")]
    pub extra_known_marketplaces: Vec<DeclaredMarketplace>,
}

/// 兼容 Claude Code 两种 enabledPlugins 格式：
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

/// 兼容 Claude Code 两种 extraKnownMarketplaces 格式：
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
/// **用户级主目录的唯一权威**：`~/.claude` 下的 settings / skills / hooks /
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

/// 返回 `~/.claude/` 根目录，不存在时返回 fallback（当前目录）。
///
/// 主目录解析见 [`user_home`]。
#[must_use]
pub fn claude_home() -> PathBuf {
    user_home().join(".claude")
}

/// 返回 `~/.claude/plugins/` 目录
#[must_use]
pub fn plugins_dir() -> PathBuf {
    claude_home().join("plugins")
}

/// 返回 `~/.claude/plugins/known_marketplaces.json` 路径
#[must_use]
pub fn known_marketplaces_path() -> PathBuf {
    plugins_dir().join("known_marketplaces.json")
}

/// 返回 `~/.claude/plugins/installed_plugins.json` 路径
#[must_use]
pub fn installed_plugins_path() -> PathBuf {
    plugins_dir().join("installed_plugins.json")
}

/// 返回 `~/.claude/plugins/marketplaces/` 缓存目录
#[must_use]
pub fn marketplaces_cache_dir() -> PathBuf {
    plugins_dir().join("marketplaces")
}

/// 返回 `~/.claude/plugins/cache/` 插件版本缓存目录
#[must_use]
pub fn plugin_cache_dir() -> PathBuf {
    plugins_dir().join("cache")
}

/// 返回 `~/.claude/settings.json` 路径
#[must_use]
pub fn claude_settings_path() -> PathBuf {
    claude_home().join("settings.json")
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
pub(super) fn installation_lock_file(claude_dir: &Path) -> std::io::Result<std::fs::File> {
    let dir = claude_dir.join("plugins");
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
    load_installed_plugins_inner(override_path, false)
}

fn load_installed_plugins_inner(
    override_path: Option<&Path>,
    migration_locked: bool,
) -> Result<InstalledPlugins, PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(installed_plugins_path);

    // 如果文件不存在，返回默认值并尝试迁移
    let mut result = if !path.exists() {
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

    // 迁移：从 settings.json 的 enabledPlugins 回填未记录的插件
    // （用于兼容 Claude Code CLI 安装的插件）。
    // 注意：仅在非测试环境（override_path 为 None）时执行迁移，避免测试读取用户真实配置。
    if override_path.is_none() {
        // settings.json 在 claude_home 目录，不是 plugins 目录
        let settings_path = claude_home().join("settings.json");
        if settings_path.exists() {
            if let Ok(settings_content) = std::fs::read_to_string(&settings_path) {
                if let Ok(settings_value) =
                    serde_json::from_str::<serde_json::Value>(&settings_content)
                {
                    if let Some(enabled) = settings_value.get("enabledPlugins") {
                        let enabled_ids: Vec<String> = match enabled {
                            serde_json::Value::Array(arr) => arr
                                .iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect(),
                            serde_json::Value::Object(obj) => obj
                                .iter()
                                .filter(|(_, v)| v.as_bool().unwrap_or(false))
                                .map(|(k, _)| k.clone())
                                .collect(),
                            _ => Vec::new(),
                        };

                        // 收集已记录的插件 ID
                        let recorded_ids: std::collections::HashSet<&str> =
                            result.plugins.iter().map(|p| p.id.as_str()).collect();

                        // 只回填已启用但未记录的插件
                        let missing_ids: Vec<&String> = enabled_ids
                            .iter()
                            .filter(|id| !recorded_ids.contains(id.as_str()))
                            .collect();

                        if !missing_ids.is_empty() {
                            if !migration_locked {
                                // Listing must not block an async runtime while an install
                                // holds the registry. Retry migration on the next read.
                                let lock =
                                    installation_lock_file(&claude_home()).and_then(|file| {
                                        file.try_lock()?;
                                        Ok(file)
                                    });
                                match lock {
                                    Ok(_guard) => return load_installed_plugins_inner(None, true),
                                    Err(error) => {
                                        tracing::debug!(%error, "插件登记回填延后");
                                        return Ok(result);
                                    }
                                }
                            }
                            // 创建回填条目（从缓存目录查找实际安装路径）
                            use crate::plugin::types::{
                                InstallScope, InstalledPlugin, PluginOrigin,
                            };
                            let plugins_cache = plugin_cache_dir();
                            let mut migrated_plugins = Vec::new();

                            for plugin_id in &missing_ids {
                                if let Some((name, marketplace)) = plugin_id.split_once('@') {
                                    // 扫描插件缓存目录，找到实际的插件路径
                                    let plugin_base = plugins_cache.join(marketplace).join(name);

                                    // 尝试找到第一个有效的插件目录
                                    let mut found_version = None;
                                    let mut found_install_path = None;

                                    if let Ok(entries) = std::fs::read_dir(&plugin_base) {
                                        for entry in entries.flatten() {
                                            if let Ok(ft) = entry.file_type() {
                                                if ft.is_dir() {
                                                    let version_dir = entry.path();
                                                    let plugin_json = version_dir
                                                        .join(".claude-plugin")
                                                        .join("plugin.json");

                                                    // 检查 plugin.json 是否存在
                                                    if plugin_json.exists() {
                                                        if let Ok(content) =
                                                            std::fs::read_to_string(&plugin_json)
                                                        {
                                                            if let Ok(json) = serde_json::from_str::<
                                                                serde_json::Value,
                                                            >(
                                                                &content
                                                            ) {
                                                                if json
                                                                    .get("name")
                                                                    .and_then(|v| v.as_str())
                                                                    == Some(name)
                                                                {
                                                                    let version = json
                                                                        .get("version")
                                                                        .and_then(|v| v.as_str())
                                                                        .unwrap_or("unknown")
                                                                        .to_string();
                                                                    found_version =
                                                                        Some(version.clone());
                                                                    found_install_path =
                                                                        Some(version_dir);
                                                                    break;
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if let (Some(version), Some(install_path)) =
                                        (found_version, found_install_path)
                                    {
                                        migrated_plugins.push(InstalledPlugin {
                                            id: (*plugin_id).clone(),
                                            name: name.to_string(),
                                            version,
                                            marketplace: marketplace.to_string(),
                                            install_path,
                                            scope: InstallScope::User,
                                            project_path: None,
                                            origin: PluginOrigin::ClaudeCodeInstalled,
                                        });
                                    }
                                }
                            }

                            if !migrated_plugins.is_empty() {
                                // 只有落盘成功的回填才能进入返回值：否则面板（默认读取）
                                // 会报告“已登记”，而会话（显式路径读取）看不到；不并入
                                // 即保持两者一致，且下次读取会重新尝试回填。
                                let recorded_len = result.plugins.len();
                                result.plugins.extend(migrated_plugins);
                                if let Err(error) = save_installed_plugins(&result, Some(&path)) {
                                    result.plugins.truncate(recorded_len);
                                    tracing::warn!(
                                        path = %path.display(),
                                        error = %error,
                                        "插件兼容回填保存失败，跳过本次未持久化的回填"
                                    );
                                }
                                return Ok(result);
                            }
                        }
                    }
                }
            }
        }
    }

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

    // 兼容 Claude Code CLI 的对象格式：{"marketplace-name": {...}}
    // 以及内部数组格式：[{...}]
    let value = serde_json::from_str::<serde_json::Value>(&content).map_err(|e| {
        PluginConfigError::ParseError {
            path: path.display().to_string(),
            source: e,
        }
    })?;

    match value {
        serde_json::Value::Array(arr) => serde_json::from_value(serde_json::Value::Array(arr))
            .map_err(|e| PluginConfigError::ParseError {
                path: path.display().to_string(),
                source: e,
            }),
        serde_json::Value::Object(obj) => {
            // Claude Code CLI 格式：对象键为 marketplace 名称
            let mut result = Vec::new();
            for (_name, entry) in obj {
                if let Ok(mkt) = serde_json::from_value::<KnownMarketplace>(entry) {
                    result.push(mkt);
                }
            }
            Ok(result)
        }
        _ => Ok(Vec::new()),
    }
}

pub fn save_known_marketplaces(
    marketplaces: &[KnownMarketplace],
    override_path: Option<&Path>,
) -> Result<(), PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(known_marketplaces_path);

    // 保存为 Claude Code CLI 对象格式：{"marketplace-name": {...}}
    use crate::plugin::MarketplaceManager;
    let mut obj = serde_json::Map::new();
    for mkt in marketplaces {
        let name = MarketplaceManager::extract_name(&mkt.source);

        // 手动构建 JSON 对象，移除 null 值
        let mut entry = serde_json::Map::new();

        // source
        if let Ok(source_val) = serde_json::to_value(&mkt.source) {
            entry.insert("source".into(), source_val);
        }

        // installLocation (required)
        entry.insert(
            "installLocation".into(),
            serde_json::Value::String(mkt.install_location.clone()),
        );

        // lastUpdated (required)
        entry.insert(
            "lastUpdated".into(),
            serde_json::Value::String(mkt.last_updated.clone()),
        );

        // autoUpdate (optional, 仅当为 true 时写入)
        if mkt.auto_update {
            entry.insert("autoUpdate".into(), serde_json::Value::Bool(true));
        }

        obj.insert(name, serde_json::Value::Object(entry));
    }

    atomic_write_json(&path, &serde_json::Value::Object(obj))
}

/// 仅更新 `~/.claude/settings.json` 中的 `enabledPlugins` 字段，保留文件中其他字段不变。
pub fn save_claude_settings_enabled_plugins(
    plugin_states: &[(String, bool)],
    override_path: Option<&Path>,
) -> Result<(), PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(claude_settings_path);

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

    // 更新 enabledPlugins 字段（Claude Code 要求对象格式: {"plugin-id": true/false, ...}）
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

pub fn load_claude_settings(
    override_path: Option<&Path>,
) -> Result<ClaudeSettings, PluginConfigError> {
    let path = override_path
        .map(|p| p.to_path_buf())
        .unwrap_or_else(claude_settings_path);
    if !path.exists() {
        return Ok(ClaudeSettings::default());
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
    let manifest_path = plugin_dir.join(".claude-plugin").join("plugin.json");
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
    // name 和 version 允许为空——Claude Code 的某些插件清单不包含这些字段，
    // 调用方应使用 installed_plugins.json 中的 name/version 作为 fallback。
    Ok(manifest)
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;

/// Extract skill roots from plugin manifest.
///
/// Manifest `skills` entries are treated as paths relative to the plugin root
/// (matching Claude Code convention: `skills: ["./skills/"]` or `skills: ["skills/tdd"]`).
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
/// when no agents are declared — matching Claude Code's behavior where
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
