use std::path::{Path, PathBuf};

use super::{find_marketplace_json, read_manifest_from_path, MarketplaceError, MarketplaceManager};
use crate::plugin::config;
use crate::plugin::types::{KnownMarketplace, MarketplaceSource};

/// A remote JSON catalog can name standalone URL plugins, but has no local tree
/// against which to resolve relative plugin paths.
pub struct MarketplaceLocation {
    pub manifest: PathBuf,
    pub source_root: Option<PathBuf>,
}

fn registration_path(entry: &KnownMarketplace, cache: &Path) -> PathBuf {
    if !entry.install_location.is_empty() {
        return PathBuf::from(&entry.install_location);
    }
    let name = MarketplaceManager::extract_name(&entry.source);
    match &entry.source {
        MarketplaceSource::File { path } | MarketplaceSource::Directory { path } => path.into(),
        MarketplaceSource::Url { .. } => cache.join(format!("{name}.json")),
        _ => cache.join(name),
    }
}

fn file_source_root(manifest: &Path) -> Option<&Path> {
    let parent = manifest.parent()?;
    if parent.file_name().is_some_and(|n| n == ".claude-plugin") {
        parent.parent()
    } else {
        Some(parent)
    }
}

pub fn registered_location(entry: &KnownMarketplace, cache: &Path) -> Option<MarketplaceLocation> {
    let location = registration_path(entry, cache);
    match &entry.source {
        MarketplaceSource::File { .. } => Some(MarketplaceLocation {
            source_root: Some(file_source_root(&location)?.to_path_buf()),
            manifest: location,
        }),
        MarketplaceSource::Url { .. } => Some(MarketplaceLocation {
            manifest: location,
            source_root: None,
        }),
        MarketplaceSource::Npm { .. } => {
            let root = npm_marketplace_root(&location)?;
            directory_location(root)
        }
        _ => directory_location(location),
    }
}

pub(super) fn npm_marketplace_root(cache: &Path) -> Option<PathBuf> {
    [cache.to_path_buf(), cache.join("package")]
        .into_iter()
        .find(|dir| find_marketplace_json(dir).is_some())
}

pub(crate) fn directory_location(root: PathBuf) -> Option<MarketplaceLocation> {
    Some(MarketplaceLocation {
        manifest: find_marketplace_json(&root)?,
        source_root: Some(root),
    })
}

/// Resolve the source key used in the registry or the name printed by add.
pub(crate) fn registered_index(
    name: &str,
    known: &[KnownMarketplace],
    cache: &Path,
) -> Result<Option<usize>, MarketplaceError> {
    if let Some(index) = known
        .iter()
        .position(|m| MarketplaceManager::extract_name(&m.source) == name)
    {
        return Ok(Some(index));
    }
    let mut matches = known.iter().enumerate().filter_map(|(index, entry)| {
        let location = registered_location(entry, cache)?;
        let manifest = read_manifest_from_path(&location.manifest).ok()?;
        (manifest.name == name).then_some(index)
    });
    let first = matches.next();
    if matches.next().is_some() {
        return Err(MarketplaceError::AmbiguousName(name.to_owned()));
    }
    Ok(first)
}

/// Drop the registration and remove only its managed cache. Local catalogs
/// remain user-owned, including those stored inside the cache directory.
pub fn remove_marketplace(
    name: &str,
    plugins_dir: &Path,
) -> Result<Option<PathBuf>, super::MarketplaceError> {
    let config_path = plugins_dir.join("known_marketplaces.json");
    let mut known = config::load_known_marketplaces(Some(&config_path))?;
    let cache = plugins_dir.join("marketplaces");
    let index = registered_index(name, &known, &cache)?
        .ok_or_else(|| MarketplaceError::NotRegistered(name.to_owned()))?;
    let entry = known.remove(index);
    let removed = removable_cache(&entry, &cache, &known)?;
    config::save_known_marketplaces(&known, Some(&config_path))?;
    if let Some(path) = &removed {
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
    }
    Ok(removed)
}

fn removable_cache(
    entry: &KnownMarketplace,
    cache: &Path,
    remaining: &[KnownMarketplace],
) -> Result<Option<PathBuf>, MarketplaceError> {
    if matches!(
        entry.source,
        MarketplaceSource::Directory { .. } | MarketplaceSource::File { .. }
    ) || entry.install_location.is_empty()
    {
        return Ok(None);
    }
    let path = Path::new(&entry.install_location);
    if cache.is_symlink() || !cache.is_dir() || !path.exists() {
        return Ok(None);
    }
    let root = cache.canonicalize()?;
    let dest = path.canonicalize()?;
    // Older registrations may use custom cache names. Require a real cache
    // descendant and refuse a redirected path or an overlapping local source.
    let Ok(relative) = path.strip_prefix(cache) else {
        return Ok(None);
    };
    if dest != root.join(relative) || !dest.starts_with(&root) || dest == root {
        return Ok(None);
    }
    for other in remaining {
        let path = registration_path(other, cache);
        let local_tree = match other.source {
            MarketplaceSource::File { .. } => file_source_root(&path),
            _ => None,
        };
        for protected in std::iter::once(path.as_path()).chain(local_tree) {
            match protected.canonicalize() {
                Ok(other) if other.starts_with(&dest) || dest.starts_with(&other) => {
                    return Ok(None)
                }
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Ok(None),
                _ => {}
            }
        }
    }
    Ok(Some(dest))
}
