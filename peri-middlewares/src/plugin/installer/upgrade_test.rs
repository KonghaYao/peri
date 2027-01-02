use super::*;
use serde_json::json;
use std::process::Command;

fn seed_market(cache: &Path, market: &str, version: &str, source: serde_json::Value) {
    let root = cache.join(market);
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("marketplace.json"),
        json!({"name": market, "plugins": [{
            "name": "sample", "source": source, "version": version
        }]})
        .to_string(),
    )
    .unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn commit_payload(dir: &Path, value: &str) {
    fs::write(dir.join("payload"), value).unwrap();
    git(dir, &["add", "payload"]);
    git(dir, &["commit", "-qm", value]);
}

#[tokio::test]
async fn url_content_is_selected_by_market_and_refetched_on_upgrade() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    for (market, source) in [("first", first.path()), ("other", other.path())] {
        git(source, &["init", "-q"]);
        commit_payload(source, market);
        seed_market(
            cache.path(),
            market,
            "1",
            json!({"source":"url", "url":source}),
        );
        let result = install_plugin(
            "sample",
            market,
            InstallScope::User,
            cache.path(),
            home.path(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            fs::read_to_string(result.install_path.join("payload")).unwrap(),
            market
        );
    }
    // An explicit fixed version that is already installed is refreshable offline.
    let git_dir = first.path().join(".git");
    let hidden_git = first.path().join(".offline");
    fs::rename(&git_dir, &hidden_git).unwrap();
    let unchanged = update_plugin(
        "sample@first",
        InstallScope::User,
        cache.path(),
        home.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(unchanged.version, "1");
    assert_eq!(
        fs::read_to_string(unchanged.install_path.join("payload")).unwrap(),
        "first"
    );
    fs::rename(&hidden_git, &git_dir).unwrap();

    commit_payload(first.path(), "new content");
    seed_market(
        cache.path(),
        "first",
        "2",
        json!({"source":"url", "url":first.path()}),
    );
    let updated = update_plugin(
        "sample@first",
        InstallScope::User,
        cache.path(),
        home.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(updated.version, "2");
    assert_eq!(
        fs::read_to_string(updated.install_path.join("payload")).unwrap(),
        "new content"
    );
}

#[tokio::test]
async fn upgrade_keeps_old_install_on_failure_and_preserves_user_data_on_retry() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let source = cache.path().join("m/local");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("payload"), "old").unwrap();
    seed_market(cache.path(), "m", "1", json!("local"));
    let old = install_plugin(
        "sample",
        "m",
        InstallScope::User,
        cache.path(),
        home.path(),
        None,
    )
    .await
    .unwrap();
    let data = old.install_path.join(".peri-plugin/data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("state"), "runtime").unwrap();
    let compatibility = home.path().join("plugins/data/sample-m");
    fs::create_dir_all(&compatibility).unwrap();
    fs::write(compatibility.join("state"), "legacy").unwrap();
    let settings = home.path().join("plugin-settings.json");
    let original_settings =
        r#"{"enabledPlugins":{"sample@m":false},"pluginConfigs":{"sample@m":{"option":42}}}"#;
    fs::write(&settings, original_settings).unwrap();
    let registry = home.path().join("plugins/installed_plugins.json");
    let original_registry = fs::read(&registry).unwrap();

    seed_market(cache.path(), "m", "2", json!("missing"));
    let error = update_plugin(
        "sample@m",
        InstallScope::User,
        cache.path(),
        home.path(),
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, InstallerError::PluginNotFound { .. }));
    assert_eq!(fs::read(&registry).unwrap(), original_registry);
    assert_eq!(
        fs::read_to_string(old.install_path.join("payload")).unwrap(),
        "old"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), original_settings);

    seed_market(cache.path(), "m", "2", json!("local"));
    fs::write(source.join("payload"), "new").unwrap();
    // Fail the registry rename/write after the new package has been published.
    let blocked_write = registry.with_extension("tmp");
    fs::create_dir(&blocked_write).unwrap();
    assert!(update_plugin(
        "sample@m",
        InstallScope::User,
        cache.path(),
        home.path(),
        None,
    )
    .await
    .is_err());
    assert_eq!(fs::read(&registry).unwrap(), original_registry);
    assert!(!home.path().join("plugins/cache/m/sample/2").exists());
    assert_eq!(fs::read_to_string(data.join("state")).unwrap(), "runtime");
    fs::remove_dir(blocked_write).unwrap();
    let new = update_plugin(
        "sample@m",
        InstallScope::User,
        cache.path(),
        home.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read_to_string(new.install_path.join("payload")).unwrap(),
        "new"
    );
    assert_eq!(
        fs::read_to_string(new.install_path.join(".peri-plugin/data/state")).unwrap(),
        "runtime"
    );
    assert_eq!(
        fs::read_to_string(compatibility.join("state")).unwrap(),
        "legacy"
    );
    assert_eq!(fs::read_to_string(&settings).unwrap(), original_settings);
    let installed = config::load_installed_plugins(Some(&registry)).unwrap();
    assert_eq!(installed.plugins.len(), 1);
    assert_eq!(installed.plugins[0].install_path, new.install_path);
}

#[tokio::test]
async fn upgrading_shared_legacy_version_keeps_other_scope_installed() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let source = cache.path().join("m/local");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("payload"), "old").unwrap();
    seed_market(cache.path(), "m", "1", json!("local"));
    let first = install_plugin(
        "sample",
        "m",
        InstallScope::User,
        cache.path(),
        home.path(),
        None,
    )
    .await
    .unwrap();
    let registry = home.path().join("plugins/installed_plugins.json");
    let mut rows = config::load_installed_plugins(Some(&registry)).unwrap();
    let mut shared = first.clone();
    shared.scope = InstallScope::Project;
    shared.project_path = Some(project.path().display().to_string());
    rows.plugins.push(shared);
    config::save_installed_plugins(&rows, Some(&registry)).unwrap();
    seed_market(cache.path(), "m", "2", json!("local"));
    fs::write(source.join("payload"), "new").unwrap();
    let updated = update_plugin(
        "sample@m",
        InstallScope::User,
        cache.path(),
        home.path(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read_to_string(updated.install_path.join("payload")).unwrap(),
        "new"
    );
    assert_eq!(
        fs::read_to_string(first.install_path.join("payload")).unwrap(),
        "old"
    );
    assert!(!first.install_path.join(".orphaned_at").exists());
    let rows = config::load_installed_plugins(Some(&registry)).unwrap();
    assert_eq!(
        rows.plugins
            .iter()
            .find(|p| p.scope == InstallScope::Project)
            .unwrap()
            .install_path,
        first.install_path
    );
}
