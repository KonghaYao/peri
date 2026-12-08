use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

use super::install;
use super::InstallerError;
use super::PluginUpdateInfo;
use crate::plugin::config;
use crate::plugin::types::InstalledPlugins;

pub async fn uninstall_plugin(
    plugin_id: &str,
    scope: crate::plugin::types::InstallScope,
    claude_dir: &Path,
    project_dir: Option<&Path>,
) -> Result<(), InstallerError> {
    super::enabled_plugins_settings_path(scope, claude_dir, project_dir)?;
    let project_dir = if scope == crate::plugin::types::InstallScope::User {
        None
    } else {
        project_dir
    };
    let plugins_path = claude_dir.join("plugins").join("installed_plugins.json");
    let _lock = install::lock_installations(claude_dir).await?;
    let mut installed = config::load_installed_plugins(Some(&plugins_path))?;

    let entry = super::installation_for_mutation(&installed, plugin_id, scope, project_dir)?;

    let install_path = entry.install_path.clone();
    let scope = entry.scope;
    let is_external = entry.origin.is_external();

    let is_last_scope = !installed.plugins.iter().any(|p| {
        p.id == plugin_id
            && (p.scope != scope
                || (p.scope == scope
                    && !super::match_project_path((p.project_path).as_deref(), project_dir)))
    });

    installed.plugins.retain(|p| {
        !(p.id == plugin_id
            && p.scope == scope
            && super::match_project_path((p.project_path).as_deref(), project_dir))
    });
    config::save_installed_plugins(&installed, Some(&plugins_path))?;

    super::remove_from_enabled_plugins(plugin_id, &scope, claude_dir, project_dir)?;

    if is_last_scope {
        // 仅 Peri 安装的插件才执行文件清理；外部插件跳过
        if !is_external {
            let sanitized_id = super::sanitize_plugin_id(plugin_id);
            let data_dir = claude_dir.join("plugins").join("data").join(&sanitized_id);
            if data_dir.exists() {
                tokio::fs::remove_dir_all(&data_dir).await.ok();
            }

            if scope == crate::plugin::types::InstallScope::User {
                remove_plugin_options(plugin_id, claude_dir)?;
            }
        }
    }

    if !is_external
        && !installed
            .plugins
            .iter()
            .any(|p| p.install_path == install_path)
    {
        if let Err(error) = mark_orphaned(&install_path) {
            tracing::warn!(path = %install_path.display(), %error, "plugin cache could not be marked for cleanup");
        }
    }
    Ok(())
}

/// 标记插件版本为孤儿（延迟删除）
pub(super) fn mark_orphaned(install_path: &Path) -> Result<(), InstallerError> {
    if install_path.try_exists()? {
        std::fs::write(
            install_path.join(".orphaned_at"),
            peri_time::now_utc_rfc3339(),
        )?;
    }
    Ok(())
}

/// 从 settings.json 删除插件配置选项
fn remove_plugin_options(plugin_id: &str, claude_dir: &Path) -> Result<(), InstallerError> {
    let settings_path = claude_dir.join("settings.json");
    if !settings_path.exists() {
        return Ok(());
    }

    let content = std::fs::read_to_string(&settings_path)?;
    let mut value: serde_json::Value =
        serde_json::from_str(&content).unwrap_or(serde_json::Value::Object(serde_json::Map::new()));

    if let Some(obj) = value.as_object_mut() {
        if let Some(configs) = obj.get_mut("pluginConfigs").and_then(|v| v.as_object_mut()) {
            configs.remove(plugin_id);
        }

        super::atomic_write_settings(&settings_path, &value)?;
    }

    Ok(())
}

pub async fn check_updates(
    installed: &InstalledPlugins,
    marketplace_cache_dir: &Path,
    claude_dir: &Path,
) -> Vec<PluginUpdateInfo> {
    let registry = claude_dir.join("plugins/known_marketplaces.json");
    let mut manifest_cache: HashMap<String, crate::plugin::types::MarketplaceManifest> =
        HashMap::new();
    let mut result = Vec::new();

    for plugin in &installed.plugins {
        let (name, marketplace) = plugin.id.split_once('@').unwrap_or((&plugin.id, ""));

        if !manifest_cache.contains_key(marketplace) {
            if let Ok((manifest, _)) = super::installer::manifest_from_registry(
                marketplace,
                marketplace_cache_dir,
                &registry,
            ) {
                manifest_cache.insert(marketplace.to_string(), manifest);
            } else {
                continue;
            }
        }

        let manifest = &manifest_cache[marketplace];
        if let Some(latest) = manifest.plugins.iter().find(|p| p.name == name) {
            // 未声明版本的条目无法与已安装时间戳比较，不报告更新。
            let Some(latest_version) = install::declared_version(latest) else {
                continue;
            };

            if latest_version != plugin.version {
                result.push(PluginUpdateInfo {
                    plugin_id: plugin.id.clone(),
                    current_version: plugin.version.clone(),
                    latest_version,
                });
            }
        }
    }

    result
}

/// 清理孤儿插件版本（超过 7 天未使用）
pub async fn cleanup_orphaned_plugins(claude_dir: &Path) -> Result<usize, InstallerError> {
    const CLEANUP_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000; // 7 天

    let cache_dir = claude_dir.join("plugins").join("cache");
    if !cache_dir.exists() {
        return Ok(0);
    }

    let installed = config::load_installed_plugins(Some(
        &claude_dir.join("plugins").join("installed_plugins.json"),
    ))?;
    let installed_paths: std::collections::HashSet<PathBuf> = installed
        .plugins
        .iter()
        .map(|p| p.install_path.clone())
        .collect();

    let now = chrono::DateTime::<chrono::Utc>::from(peri_time::now_wall()).timestamp_millis();
    let mut deleted_count = 0;

    let mut entries = tokio::fs::read_dir(&cache_dir)
        .await
        .map_err(|e| InstallerError::SettingsError(format!("读取 cache 目录失败: {e}")))?;

    let mut tasks = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| InstallerError::SettingsError(format!("读取目录条目失败: {e}")))?
    {
        if !entry.file_type().await?.is_dir() {
            continue;
        }

        let marketplace_path = entry.path();
        let installed_paths_clone = installed_paths.clone();

        let task = tokio::task::spawn_blocking(move || {
            let mut count = 0;

            // 作用域包（`@scope/name`）比普通 marketplace 多一层目录。
            let mut markets = vec![marketplace_path.clone()];
            if marketplace_path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('@'))
            {
                markets = std::fs::read_dir(&marketplace_path)
                    .map(|entries| {
                        entries
                            .flatten()
                            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                            .map(|entry| entry.path())
                            .collect()
                    })
                    .unwrap_or_default();
            }

            for market_path in markets {
                if let Ok(plugin_entries) = std::fs::read_dir(&market_path) {
                    for plugin_entry in plugin_entries.flatten() {
                        if !plugin_entry.file_type()?.is_dir() {
                            continue;
                        }

                        let plugin_path = plugin_entry.path();

                        if let Ok(version_entries) = std::fs::read_dir(&plugin_path) {
                            for version_entry in version_entries.flatten() {
                                if !version_entry.file_type()?.is_dir() {
                                    continue;
                                }

                                let version_path = version_entry.path();

                                if installed_paths_clone.contains(&version_path) {
                                    let _ = std::fs::remove_file(version_path.join(".orphaned_at"));
                                    continue;
                                }

                                let orphaned_file = version_path.join(".orphaned_at");
                                if let Ok(metadata) = std::fs::metadata(&orphaned_file) {
                                    if let Ok(modified) = metadata.modified() {
                                        let age_ms = now
                                            - modified
                                                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                                                .unwrap_or_default()
                                                .as_millis()
                                                as i64;

                                        if age_ms > CLEANUP_AGE_MS
                                            && std::fs::remove_dir_all(&version_path).is_ok()
                                        {
                                            count += 1;
                                        }
                                    }
                                }
                            }

                            if plugin_path.read_dir()?.count() == 0 {
                                let _ = std::fs::remove_dir(&plugin_path);
                            }
                        }
                    }

                    if market_path.read_dir()?.count() == 0 {
                        let _ = std::fs::remove_dir(&market_path);
                    }
                }
            }
            if marketplace_path
                .read_dir()
                .is_ok_and(|mut dir| dir.next().is_none())
            {
                let _ = std::fs::remove_dir(&marketplace_path);
            }

            Ok::<usize, InstallerError>(count)
        });

        tasks.push(task);
    }

    for task in tasks {
        if let Ok(Ok(count)) = task.await {
            deleted_count += count;
        }
    }

    Ok(deleted_count)
}
