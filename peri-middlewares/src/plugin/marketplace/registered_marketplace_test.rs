use std::fs;
use std::path::Path;

use crate::plugin::{self, InstallScope, KnownMarketplace, MarketplaceManager, MarketplaceSource};

fn register(home: &Path, source: MarketplaceSource, location: &Path) -> String {
    let name = MarketplaceManager::extract_name(&source);
    let entry = KnownMarketplace {
        source,
        install_location: location.to_string_lossy().into_owned(),
        auto_update: false,
        last_updated: String::new(),
    };
    let dir = home.join("plugins");
    fs::create_dir_all(&dir).unwrap();
    plugin::save_known_marketplaces(&[entry], Some(&dir.join("known_marketplaces.json"))).unwrap();
    name
}

fn local_catalog(root: &Path) -> std::path::PathBuf {
    let catalog = root.join(".claude-plugin/marketplace.json");
    fs::create_dir_all(catalog.parent().unwrap()).unwrap();
    fs::write(&catalog, r#"{"name":"catalog","plugins":[{"name":"sample","version":"2","source":"./entries/sample"}]}"#).unwrap();
    fs::create_dir_all(root.join("entries/sample")).unwrap();
    fs::write(root.join("entries/sample/component"), b"expected").unwrap();
    catalog
}

#[tokio::test]
async fn registered_local_catalog_installs_relative_sources_for_file_and_directory() {
    for use_dir in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let root = external.path().join("catalog-source");
        let manifest = local_catalog(&root);
        let (source, location) = if use_dir {
            (
                MarketplaceSource::Directory {
                    path: root.display().to_string(),
                },
                root,
            )
        } else {
            (
                MarketplaceSource::File {
                    path: manifest.display().to_string(),
                },
                manifest,
            )
        };
        let key = register(home.path(), source, &location);
        let cache = home.path().join("plugins/marketplaces");
        let stale = cache.join("catalog");
        fs::create_dir_all(&stale).unwrap();
        fs::write(
            stale.join("marketplace.json"),
            r#"{"name":"catalog","plugins":[]}"#,
        )
        .unwrap();
        assert_eq!(
            plugin::find_plugin_in_marketplaces("sample", &cache).unwrap(),
            key
        );
        // Use the name displayed after add, even if the source basename differs.
        let installed = plugin::install_plugin(
            "sample",
            "catalog",
            InstallScope::User,
            &home.path().join("plugins/marketplaces"),
            home.path(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read(installed.install_path.join("component")).unwrap(),
            b"expected"
        );
        // 展示名只用于定位注册项；持久化与发现共用注册键，避免同一插件出现两条记录。
        assert_eq!(installed.id, format!("sample@{key}"));
        let records = plugin::load_installed_plugins(Some(
            &home.path().join("plugins/installed_plugins.json"),
        ))
        .unwrap();
        assert_eq!(records.plugins.len(), 1);
        assert_eq!(records.plugins[0].id, installed.id);
    }
}

#[test]
fn url_catalog_reads_its_registered_file_without_treating_cache_parent_as_source() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("plugins/marketplaces");
    fs::create_dir_all(&cache).unwrap();
    let path = cache.join("remote.json");
    fs::write(&path, r#"{"name":"remote","plugins":[]}"#).unwrap();
    register(
        home.path(),
        MarketplaceSource::Url {
            url: "https://example.test/remote.json".into(),
        },
        &path,
    );
    let (manifest, source_root) =
        plugin::installer::get_marketplace_manifest("remote", &cache, home.path()).unwrap();
    assert_eq!(manifest.name, "remote");
    assert_eq!(source_root, None);
}

#[test]
fn removing_local_marketplaces_preserves_source_even_beneath_managed_cache() {
    for use_dir in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let plugins = home.path().join("plugins");
        let local = plugins.join("marketplaces/user-owned");
        let manifest = local_catalog(&local);
        let (source, location) = if use_dir {
            (
                MarketplaceSource::Directory {
                    path: local.display().to_string(),
                },
                local.clone(),
            )
        } else {
            (
                MarketplaceSource::File {
                    path: manifest.display().to_string(),
                },
                manifest.clone(),
            )
        };
        register(home.path(), source, &location);
        assert_eq!(
            super::remove_marketplace("catalog", &plugins).unwrap(),
            None
        );
        assert!(
            plugin::load_known_marketplaces(Some(&plugins.join("known_marketplaces.json")))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fs::read(local.join("entries/sample/component")).unwrap(),
            b"expected"
        );
        assert!(manifest.is_file());
    }
}

#[test]
fn remove_cleans_registered_remote_cache_inside_cache_root() {
    let home = tempfile::tempdir().unwrap();
    let plugins = home.path().join("plugins");
    let target = plugins.join("marketplaces/custom-name");
    fs::create_dir_all(&target).unwrap();
    let source = MarketplaceSource::GitHub {
        repo: "team/cached".into(),
    };
    let unrelated = plugins.join("other");
    fs::create_dir_all(&unrelated).unwrap();
    register(home.path(), source.clone(), &unrelated);
    assert_eq!(super::remove_marketplace("cached", &plugins).unwrap(), None);
    assert!(unrelated.is_dir());
    register(home.path(), source, &target);
    assert!(super::remove_marketplace("cached", &plugins)
        .unwrap()
        .is_some());
    assert!(!target.exists());
}

#[test]
fn remote_cache_removal_preserves_another_registered_local_source() {
    let home = tempfile::tempdir().unwrap();
    let plugins = home.path().join("plugins");
    let target = plugins.join("marketplaces/custom-slot");
    let local = target.join("local");
    local_catalog(&local);
    let remote = MarketplaceSource::GitHub {
        repo: "team/remote".into(),
    };
    register(home.path(), remote, &target);
    let registry = plugins.join("known_marketplaces.json");
    let mut known = plugin::load_known_marketplaces(Some(&registry)).unwrap();
    known.push(KnownMarketplace {
        source: MarketplaceSource::Directory {
            path: local.display().to_string(),
        },
        install_location: local.display().to_string(),
        last_updated: String::new(),
        auto_update: false,
    });
    plugin::save_known_marketplaces(&known, Some(&registry)).unwrap();
    assert_eq!(super::remove_marketplace("remote", &plugins).unwrap(), None);
    assert_eq!(
        fs::read(local.join("entries/sample/component")).unwrap(),
        b"expected"
    );
    assert_eq!(
        plugin::load_known_marketplaces(Some(&registry))
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn npm_package_catalog_installs_plugin_from_prefixed_tree() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("plugins/marketplaces");
    let name = "@acme/catalog";
    let entry = cache.join(name);
    let source = tempfile::tempdir().unwrap();
    let manifest = local_catalog(source.path());
    let tgz = home.path().join("packed.tgz");
    let writer =
        flate2::write::GzEncoder::new(fs::File::create(&tgz).unwrap(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(writer);
    tar.append_path_with_name(&manifest, "package/.claude-plugin/marketplace.json")
        .unwrap();
    tar.append_path_with_name(
        source.path().join("entries/sample/component"),
        "package/entries/sample/component",
    )
    .unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    let unpacked = super::fetch::unpack_npm_marketplace(&tgz, &entry).unwrap();
    assert_eq!(unpacked.name, "catalog");
    assert_eq!(
        super::fetch::fetch_npm(name, name, &cache)
            .await
            .unwrap()
            .name,
        "catalog"
    );
    register(
        home.path(),
        MarketplaceSource::Npm {
            package: name.into(),
        },
        &entry,
    );
    let installed = plugin::install_plugin(
        "sample",
        name,
        InstallScope::User,
        &cache,
        home.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read(installed.install_path.join("component")).unwrap(),
        b"expected"
    );
}

#[tokio::test]
async fn npm_marketplace_reopens_caches_with_package_prefix() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("plugins/marketplaces");
    let entry = cache.join("legacy");
    local_catalog(&entry.join("package"));
    assert_eq!(
        super::fetch::fetch_npm("legacy", "legacy", &cache)
            .await
            .unwrap()
            .name,
        "catalog"
    );
    register(
        home.path(),
        MarketplaceSource::Npm {
            package: "legacy".into(),
        },
        &entry,
    );
    let installed = plugin::install_plugin(
        "sample",
        "legacy",
        InstallScope::User,
        &cache,
        home.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read(installed.install_path.join("component")).unwrap(),
        b"expected"
    );
}
