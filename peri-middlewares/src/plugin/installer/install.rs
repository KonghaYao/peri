use std::fs;
use std::path::{Path, PathBuf};

use super::InstallerError;
use crate::plugin::config;
use crate::plugin::types::InstallScope;
use crate::plugin::types::PluginOrigin;
use crate::plugin::types::{InstalledPlugin, InstalledPlugins, MarketplacePlugin};

/// 外部字符串只能作为缓存目录中的单个正常分量，拒绝 `.`、`..`、分隔符与绝对路径。
fn validate_cache_path_segment(field: &str, value: &str) -> Result<(), InstallerError> {
    let mut components = Path::new(value).components();
    let single_normal = matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(component)), None) if component == std::ffi::OsStr::new(value)
    );
    if !single_normal {
        return Err(InstallerError::SettingsError(format!(
            "插件{field}不能作为缓存目录名: {value:?}"
        )));
    }
    Ok(())
}

/// marketplace 条目声明的版本：sha 前 7 位优先，其次非空 version。
pub(super) fn declared_version(
    marketplace_plugin: &crate::plugin::types::MarketplacePlugin,
) -> Option<String> {
    match source_sha(marketplace_plugin) {
        Some(sha) => Some(sha.chars().take(7).collect()),
        None if !marketplace_plugin.version.is_empty() => Some(marketplace_plugin.version.clone()),
        None => None,
    }
}

fn source_sha(plugin: &MarketplacePlugin) -> Option<&str> {
    plugin.source["sha"].as_str().or(plugin.sha.as_deref())
}

/// 解析可直接用作缓存目录名的有效版本。
///
/// 仅缺失/空 version 回退到安装时刻时间戳；其他非法值仍由分量校验拒绝。
fn resolve_cache_version(
    marketplace_plugin: &crate::plugin::types::MarketplacePlugin,
) -> Result<String, InstallerError> {
    let version = declared_version(marketplace_plugin).unwrap_or_else(|| {
        chrono::DateTime::<chrono::Utc>::from(peri_time::now_wall())
            .format("%Y%m%d%H%M%S")
            .to_string()
    });
    validate_cache_path_segment("版本", &version)?;
    Ok(version)
}

/// 删除或写入前确认目标严格位于缓存根内。
///
/// 分量校验已挡住词法穿越；这里再挡住「缓存内某一层被替换为指向根外的符号链接」。
fn ensure_within_cache_root(cache_root: &Path, target: &Path) -> Result<(), InstallerError> {
    let mut probe = target;
    while !probe.exists() {
        probe = probe.parent().ok_or_else(|| {
            InstallerError::SettingsError(format!(
                "插件缓存目标缺少可校验的父目录: {}",
                target.display()
            ))
        })?;
    }
    let canonical_probe = probe.canonicalize()?;
    if !canonical_probe.starts_with(cache_root)
        || (probe == target && canonical_probe == cache_root)
    {
        return Err(InstallerError::SettingsError(format!(
            "插件缓存目标越出缓存根: {}",
            target.display()
        )));
    }
    Ok(())
}

fn validate_marketplace(marketplace: &str) -> Result<(), InstallerError> {
    if let Some((scope, package)) = marketplace.split_once('/') {
        if let Some(scope) = scope.strip_prefix('@') {
            validate_cache_path_segment("marketplace", scope)?;
            return validate_cache_path_segment("marketplace", package);
        }
    }
    validate_cache_path_segment("marketplace", marketplace)
}

/// 安装与发现必须使用同一个 key：清单的展示名最终落回注册表里的 source 名称。
///
/// 未注册的旧缓存目录没有可解析的注册项，保留调用方传入的名称。
fn canonical_marketplace_name(
    name: &str,
    marketplace_cache_dir: &Path,
    claude_dir: &Path,
) -> Result<String, InstallerError> {
    let registry = claude_dir.join("plugins/known_marketplaces.json");
    let known = config::load_known_marketplaces(Some(&registry))?;
    let index = crate::plugin::marketplace::registered_index(name, &known, marketplace_cache_dir)
        .map_err(|error| InstallerError::SettingsError(error.to_string()))?;
    Ok(index.map_or_else(
        || name.to_owned(),
        |index| crate::plugin::marketplace::MarketplaceManager::extract_name(&known[index].source),
    ))
}

/// 清单展示名可用作旧记录的别名，前提是它没有指向另一个已注册的 marketplace。
fn alias_marketplace_name(
    manifest_name: &str,
    canonical: &str,
    marketplace_cache_dir: &Path,
    claude_dir: &Path,
) -> Option<String> {
    if manifest_name == canonical {
        return None;
    }
    let registry = claude_dir.join("plugins/known_marketplaces.json");
    let known = config::load_known_marketplaces(Some(&registry)).ok()?;
    let index =
        crate::plugin::marketplace::registered_index(manifest_name, &known, marketplace_cache_dir)
            .ok()?;
    let same_registration = index.is_none_or(|index| {
        crate::plugin::marketplace::MarketplaceManager::extract_name(&known[index].source)
            == canonical
    });
    same_registration.then(|| manifest_name.to_owned())
}

pub(super) async fn lock_installations(claude_dir: &Path) -> Result<fs::File, InstallerError> {
    let claude_dir = claude_dir.to_owned();
    tokio::task::spawn_blocking(move || {
        let lock = config::installation_lock_file(&claude_dir)?;
        lock.lock()?;
        Ok(lock)
    })
    .await
    .map_err(|e| InstallerError::SettingsError(format!("spawn_blocking 失败: {e}")))?
}

async fn checkout_url(plugin: &MarketplacePlugin) -> Result<tempfile::TempDir, InstallerError> {
    let source = &plugin.source;
    if source["source"] != "url" {
        return Err(InstallerError::SettingsError(
            "不支持的 source 对象格式".into(),
        ));
    }
    let url = source["url"]
        .as_str()
        .ok_or_else(|| InstallerError::SettingsError("URL 源缺少 url 字段".into()))?;
    // `fetch` 在临时 checkout 内运行；本地相对源必须先按调用目录解析，否则会指向临时目录。
    let resolved_url;
    let url = if Path::new(url).is_absolute() || url.contains("://") || url.contains(':') {
        url
    } else {
        resolved_url = std::path::absolute(url)?;
        resolved_url
            .to_str()
            .ok_or_else(|| InstallerError::SettingsError("本地 Git 源路径不是合法 UTF-8".into()))?
    };
    let revision = source_sha(plugin)
        .or(source["ref"].as_str())
        .unwrap_or("HEAD");

    // The checkout belongs to one install. A failed fetch cannot become another
    // marketplace's cache hit or an apparently successful retry.
    let dir = tempfile::tempdir()?;
    for args in [
        &["init", "--quiet"][..],
        &["fetch", "--depth", "1", "--", url, revision],
        &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
    ] {
        let mut command = tokio::process::Command::new("git");
        command.current_dir(dir.path()).args(args);
        let output = peri_time::timeout(
            std::time::Duration::from_secs(60),
            peri_process::run_output(command),
        )
        .await
        .map_err(|_| InstallerError::SettingsError(format!("git {} 超时", args[0])))??;
        if !output.status.success() {
            return Err(InstallerError::SettingsError(format!(
                "git {} 失败 ({}): {}",
                args[0],
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )));
        }
    }
    Ok(dir)
}

pub async fn install_plugin(
    name: &str,
    marketplace: &str,
    scope: InstallScope,
    marketplace_cache_dir: &Path,
    claude_dir: &Path,
    project_dir: Option<&Path>,
) -> Result<InstalledPlugin, InstallerError> {
    install_version(
        name,
        marketplace,
        scope,
        marketplace_cache_dir,
        claude_dir,
        project_dir,
        false,
    )
    .await
}

pub async fn update_plugin(
    plugin_id: &str,
    scope: InstallScope,
    marketplace_cache_dir: &Path,
    claude_dir: &Path,
    project_dir: Option<&Path>,
) -> Result<InstalledPlugin, InstallerError> {
    let (name, marketplace) = plugin_id.split_once('@').unwrap_or((plugin_id, ""));
    install_version(
        name,
        marketplace,
        scope,
        marketplace_cache_dir,
        claude_dir,
        project_dir,
        true,
    )
    .await
}

async fn install_version(
    name: &str,
    marketplace: &str,
    scope: InstallScope,
    marketplace_cache_dir: &Path,
    claude_dir: &Path,
    project_dir: Option<&Path>,
    updating: bool,
) -> Result<InstalledPlugin, InstallerError> {
    super::enabled_plugins_settings_path(scope, claude_dir, project_dir)?;
    validate_cache_path_segment("名称", name)?;
    validate_marketplace(marketplace)?;
    // 展示名（清单 name）与注册键可能不同；持久化统一用注册键，避免出现两条同源记录。
    let typed_marketplace = marketplace;
    let canonical_marketplace =
        canonical_marketplace_name(typed_marketplace, marketplace_cache_dir, claude_dir)?;
    validate_marketplace(&canonical_marketplace)?;
    let marketplace = canonical_marketplace.as_str();
    let project_dir = if scope == InstallScope::User {
        None
    } else {
        project_dir
    };
    let plugin_id = format!("{name}@{marketplace}");
    let plugins_path = claude_dir.join("plugins/installed_plugins.json");
    let (manifest, market_root) =
        super::get_marketplace_manifest(marketplace, marketplace_cache_dir, claude_dir)?;
    // 旧版本按清单展示名写入过记录；仅当该别名不指向另一个注册项时才参与替换。
    let alias_id = alias_marketplace_name(
        &manifest.name,
        marketplace,
        marketplace_cache_dir,
        claude_dir,
    )
    .map(|alias| format!("{name}@{alias}"));
    let selected = |records: &InstalledPlugins| {
        let record = match super::installation_for_mutation(records, &plugin_id, scope, project_dir)
        {
            Err(InstallerError::PluginNotFound { .. }) => match alias_id.as_deref() {
                Some(alias) => super::installation_for_mutation(records, alias, scope, project_dir),
                None => Err(InstallerError::PluginNotFound {
                    name: name.to_owned(),
                    marketplace: marketplace.to_owned(),
                }),
            },
            record => record,
        };
        match record {
            Ok(record) => Ok(Some(record.clone())),
            Err(InstallerError::PluginNotFound { .. }) if !updating => Ok(None),
            Err(error) => Err(error),
        }
    };
    let starting = selected(&config::load_installed_plugins(Some(&plugins_path))?)?;
    let plugin = manifest
        .plugins
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| InstallerError::PluginNotFound {
            name: name.into(),
            marketplace: marketplace.into(),
        })?;
    let version = resolve_cache_version(&plugin)?;
    if updating
        && declared_version(&plugin).is_some()
        && starting
            .as_ref()
            .is_some_and(|record| record.version == version)
    {
        // Updating a fixed version is also safe offline. Recheck under the lock
        // before reporting the installation that is still active.
        let _lock = lock_installations(claude_dir).await?;
        let current = config::load_installed_plugins(Some(&plugins_path))?;
        let current = selected(&current)?
            .ok_or_else(|| InstallerError::SettingsError("安装记录已变更，请重试".into()))?;
        if current.version == version {
            return Ok(current.clone());
        }
        return Err(InstallerError::SettingsError(
            "安装记录已变更，请重试".into(),
        ));
    }
    let checkout = if plugin.source.is_object() {
        Some(checkout_url(&plugin).await?)
    } else {
        None
    };
    let source_dir = if let Some(checkout) = &checkout {
        checkout.path().to_owned()
    } else {
        let raw = plugin.source.as_str().unwrap_or(".");
        let normalized: PathBuf = Path::new(raw)
            .components()
            .filter(|c| matches!(c, std::path::Component::Normal(_)))
            .collect();
        market_root
            .ok_or_else(|| {
                InstallerError::SettingsError("远程 JSON 市场的插件需要独立 URL 源".into())
            })?
            .join(normalized)
    };
    // URL fetches run outside the registry lock. Re-read all scopes and check
    // that the selected installation has not been replaced or uninstalled.
    let lock = lock_installations(claude_dir).await?;
    let mut installed = config::load_installed_plugins(Some(&plugins_path))?;
    let previous = selected(&installed)?;
    if starting.as_ref().map(|p| (&p.install_path, &p.version))
        != previous.as_ref().map(|p| (&p.install_path, &p.version))
    {
        return Err(InstallerError::SettingsError(
            "安装记录已变更，请重试".into(),
        ));
    }
    let claude_dir = claude_dir.to_owned();
    let project_dir = project_dir.map(Path::to_path_buf);
    let mut record = InstalledPlugin {
        id: plugin_id.clone(),
        name: name.into(),
        marketplace: marketplace.into(),
        install_path: claude_dir
            .join("plugins/cache")
            .join(marketplace)
            .join(name)
            .join(&version),
        version,
        scope,
        project_path: project_dir
            .as_deref()
            .and_then(Path::to_str)
            .map(str::to_owned),
        origin: PluginOrigin::PeriInstalled,
    };

    tokio::task::spawn_blocking(move || {
        let (_lock, _checkout) = (lock, checkout);
        let cache_root = claude_dir.join("plugins/cache");
        fs::create_dir_all(&cache_root)?;
        let cache_root = cache_root.canonicalize()?;
        ensure_within_cache_root(&cache_root, &record.install_path)?;
        let parent = record.install_path.parent().expect("version has a parent");
        fs::create_dir_all(parent)?;
        let staging = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(parent)?;
        if !source_dir.is_dir() {
            return Err(InstallerError::PluginNotFound {
                name: record.name,
                marketplace: record.marketplace,
            });
        }
        if staging.path().canonicalize()?.starts_with(source_dir.canonicalize()?) {
            return Err(InstallerError::SettingsError("插件源目录包含安装缓存".into()));
        }
        super::copy_dir_recursive(&source_dir, staging.path()).map_err(|source| {
            InstallerError::CopyFailed {
                src: source_dir,
                dst: staging.path().to_owned(),
                source,
            }
        })?;
        if staging.path().join(".claude-plugin/plugin.json").try_exists()? {
            config::load_plugin_manifest(staging.path())?;
        } else {
            super::generate_synthetic_manifest(staging.path(), &plugin)?;
        }
        if let Some(old) = &previous {
            if !old.origin.is_external() {
                ensure_within_cache_root(&cache_root, &old.install_path)?;
                let data = old.install_path.join(".claude-plugin/data");
                match data.symlink_metadata() {
                    Ok(_) => copy_data(&data, &staging.path().join(".claude-plugin/data"))?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }

        // Other scopes or a previous attempt may own this version directory.
        // Leave published trees untouched until and after the registry switches.
        if record.install_path.try_exists()? {
            record.install_path = parent.join(format!("{}-{}", record.version, uuid::Uuid::new_v4()));
        }
        fs::rename(staging.path(), &record.install_path)?;
        // 启用状态按插件 ID 精确匹配；ID 变更时先迁移，失败则不发布本次安装。
        let renamed = previous
            .as_ref()
            .filter(|old| old.id != plugin_id)
            .map(|old| {
                super::rename_enabled_plugin(
                    &old.id,
                    &record.id,
                    scope,
                    &claude_dir,
                    project_dir.as_deref(),
                )
            })
            .transpose()?;
        // 启用失败要回到"替换前"的登记，因此快照必须早于 retain。
        let registry_before = installed.clone();
        let replaced_id = plugin_id.clone();
        let alias_id = alias_id.clone();
        installed.plugins.retain(|p| {
            !((p.id == replaced_id || alias_id.as_deref() == Some(p.id.as_str()))
                && p.scope == scope
                && super::match_project_path(p.project_path.as_deref(), project_dir.as_deref()))
        });
        installed.plugins.push(record.clone());
        if let Err(error) = config::save_installed_plugins(&installed, Some(&plugins_path)) {
            if renamed == Some(true) {
                if let Some(old) = previous.as_ref() {
                    let _ = super::rename_enabled_plugin(
                        &record.id,
                        &old.id,
                        scope,
                        &claude_dir,
                        project_dir.as_deref(),
                    );
                }
            }
            if let Err(cleanup) = fs::remove_dir_all(&record.install_path) {
                tracing::warn!(path = %record.install_path.display(), %cleanup, "unpublished plugin cleanup failed");
            }
            return Err(error.into());
        }
        if !updating {
            if let Err(error) =
                super::update_enabled_plugins(&plugin_id, scope, &claude_dir, project_dir.as_deref())
            {
                // 启用失败会把安装留在"已登记但未启用"的半状态，且该版本树无法被回收。
                // 先恢复替换前的登记，再删除刚发布的树。
                if let Err(cleanup) =
                    config::save_installed_plugins(&registry_before, Some(&plugins_path))
                {
                    tracing::warn!(%cleanup, "plugin registry rollback failed after enable error");
                } else if let Err(cleanup) = fs::remove_dir_all(&record.install_path) {
                    tracing::warn!(path = %record.install_path.display(), %cleanup, "plugin tree cleanup failed after enable error");
                }
                return Err(error.into());
            }
        }
        if let Some(old) = previous {
            if !old.origin.is_external() && !installed.plugins.iter().any(|p| p.install_path == old.install_path) {
                if let Err(error) = super::uninstall::mark_orphaned(&old.install_path) {
                    tracing::warn!(path = %old.install_path.display(), %error, "previous plugin cache could not be marked for cleanup");
                }
            }
        }
        Ok(record)
    })
    .await.map_err(|e| InstallerError::SettingsError(format!("spawn_blocking 失败: {e}")))?
}

// Runtime hooks write into .claude-plugin/data inside the installed version.
// Preserve user files (including dotfiles) over packaged defaults during a switch.
fn copy_data(source: &Path, destination: &Path) -> std::io::Result<()> {
    let kind = fs::symlink_metadata(source)?.file_type();
    // Destination is private staging. Keep matching directories for new defaults,
    // but let existing user data replace a conflicting packaged type.
    match fs::symlink_metadata(destination) {
        Ok(dst) if kind.is_dir() && dst.is_dir() || kind.is_file() && dst.is_file() => {}
        Ok(dst) if dst.is_dir() => fs::remove_dir_all(destination)?,
        Ok(_) => fs::remove_file(destination)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if kind.is_dir() {
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_data(&entry.path(), &destination.join(entry.file_name()))?;
        }
    } else if kind.is_file() {
        fs::copy(source, destination)?;
    } else if kind.is_symlink() {
        let target = fs::read_link(source)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, destination)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::{symlink_dir, symlink_file, FileTypeExt};
            if kind.is_symlink_dir() {
                symlink_dir(target, destination)?;
            } else {
                symlink_file(target, destination)?;
            }
        }
    } else {
        return Err(std::io::Error::other(format!(
            "无法复制插件数据项 {}",
            source.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "upgrade_test.rs"]
mod upgrade_tests;
