//! Only Peri-native declarations can contribute plugin routes. Retired hook
//! metadata must have no effect on loading, even if its contents are invalid.
use peri_middlewares::plugin::{loader::load_plugins, InstalledPlugins};
use serde_json::json;
use std::fs;

#[test]
fn legacy_only_manifests_are_not_loaded_and_hook_data_cannot_add_a_command() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let native = root.join(".peri-plugin");
    let legacy = root.join(".claude-plugin");
    fs::create_dir(&legacy).unwrap();
    fs::write(root.join("retired.md"), "Legacy route").unwrap();
    fs::write(
        legacy.join("plugin.json"),
        json!({
            "name": "legacy", "version":"1", "commands":["retired.md"]
        })
        .to_string(),
    )
    .unwrap();
    let installed: InstalledPlugins = serde_json::from_value(json!({
        "version": 2,
        "plugins": [{"id":"example", "name":"example", "version":"1", "marketplace":"", "install_path":root}]
    })).unwrap();
    assert!(load_plugins(&installed).unwrap().is_empty());

    fs::create_dir(&native).unwrap();
    fs::write(
        root.join("allowed.md"),
        "---\ndescription: Native command\n---\nThe active route",
    )
    .unwrap();
    let manifest = json!({
        "name":"example", "version":"1", "commands":["allowed.md"],
        "hooks":{"PreToolUse":[{"commands":["retired.md"]}]}
    });
    fs::write(native.join("plugin.json"), manifest.to_string()).unwrap();
    fs::create_dir(root.join("hooks")).unwrap();
    fs::write(root.join("hooks/hooks.json"), "invalid hook payload").unwrap();
    let loaded = load_plugins(&installed).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].commands.len(), 1);
    assert_eq!(loaded[0].commands[0].name, "plugin:example:allowed");
    assert!(loaded[0].mcp_servers.is_empty());
}
