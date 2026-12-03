use std::path::Path;

use serde_json::{json, Value};

use super::*;
use crate::errors::ErrorCode;

fn valid_settings() -> Value {
    // 用平台临时目录构造规范绝对路径，Unix 与 Windows 都能通过形状校验。
    let base = std::env::temp_dir();
    json!({
        "sandboxesRoot": base.join("sandboxes").to_string_lossy(),
        "periPath": base.join("peri").to_string_lossy(),
        "periSha256": "a".repeat(64),
        "defaultProfile": "workspace-default",
        "unitPrefix": "peri-sbx-",
        "profiles": {
            "workspace-default": {
                "allowedDomains": ["github.com", "api.github.com"],
                "runtimeReadPaths": [base.join("usr").to_string_lossy(), base.join("bin").to_string_lossy()],
                "memoryMax": "4G",
                "tasksMax": 512,
                "cpuQuota": "200%",
                "vaultCredentialHosts": ["api.example.com"]
            }
        },
        "startupTimeoutMs": 45000
    })
}

fn absolute(path: &str) -> String {
    std::env::temp_dir()
        .join(path)
        .to_string_lossy()
        .into_owned()
}

fn shell_error(value: Value) -> SwarmError {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    std::fs::write(&path, value.to_string()).unwrap();
    load(&path, true).unwrap_err()
}

#[test]
fn parses_the_legacy_schema() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    std::fs::write(&path, valid_settings().to_string()).unwrap();
    let report = load(&path, true).unwrap();
    assert_eq!(report.source, SettingsSource::File);
    let settings = report.settings.unwrap();
    assert_eq!(
        settings.sandboxes_root,
        std::env::temp_dir().join("sandboxes")
    );
    assert_eq!(
        settings.default_profile.as_deref(),
        Some("workspace-default")
    );
    assert_eq!(settings.unit_prefix.as_deref(), Some("peri-sbx-"));
    assert_eq!(settings.startup_timeout_ms, Some(45000));
    let profile = settings.profiles.get("workspace-default").unwrap();
    assert_eq!(
        profile.allowed_domains,
        vec!["github.com", "api.github.com"]
    );
    assert_eq!(profile.tasks_max, 512);
    assert_eq!(profile.vault_credential_hosts, vec!["api.example.com"]);
}

#[test]
fn default_path_missing_is_absent_but_explicit_path_is_an_error() {
    let directory = tempfile::tempdir().unwrap();
    let absent = directory.path().join("settings.json");
    let report = load(&absent, false).unwrap();
    assert_eq!(report.source, SettingsSource::Absent);
    assert!(report.settings.is_none());
    let error = load(&absent, true).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidOptions);
    assert!(error.message().contains("not found"));
}

#[test]
fn invalid_json_and_schema_are_reported() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    std::fs::write(&path, "not json").unwrap();
    let error = load(&path, true).unwrap_err();
    assert!(error.message().contains("Cannot parse sandbox settings"));

    let error = shell_error(json!({"sandboxesRoot": "/srv/sandboxes"}));
    assert!(error.message().contains("Invalid sandbox settings"));
}

#[test]
fn unknown_key_is_rejected() {
    let mut value = valid_settings();
    value["unexpected"] = json!(true);
    let error = shell_error(value);
    assert!(error.message().contains("unexpected"));
}

#[test]
fn native_settings_do_not_require_an_external_peri() {
    let mut value = valid_settings();
    for field in ["periPath", "periSha256"] {
        value.as_object_mut().unwrap().remove(field);
    }
    assert_eq!(
        parse_settings(&value).unwrap(),
        parse_settings(&valid_settings()).unwrap()
    );
}

#[test]
fn settings_validate_path_and_hash_shapes() {
    let mut relative = valid_settings();
    relative["periPath"] = json!("bin/peri");
    assert!(shell_error(relative).message().contains("periPath"));

    let mut relative_root = valid_settings();
    relative_root["sandboxesRoot"] = json!("sandboxes");
    assert!(shell_error(relative_root)
        .message()
        .contains("sandboxesRoot"));

    let mut uppercase_hash = valid_settings();
    uppercase_hash["periSha256"] = json!("A".repeat(64));
    assert!(shell_error(uppercase_hash).message().contains("periSha256"));

    let mut bad_prefix = valid_settings();
    bad_prefix["unitPrefix"] = json!("Peri-");
    assert!(shell_error(bad_prefix).message().contains("unitPrefix"));
}

#[test]
fn profiles_are_required_and_referenced() {
    let mut empty = valid_settings();
    empty["profiles"] = json!({});
    assert!(shell_error(empty)
        .message()
        .contains("at least one profile"));

    let mut unknown_default = valid_settings();
    unknown_default["defaultProfile"] = json!("missing");
    assert!(shell_error(unknown_default)
        .message()
        .contains("unknown defaultProfile"));

    let mut bad_memory = valid_settings();
    bad_memory["profiles"]["workspace-default"]["memoryMax"] = json!("0G");
    assert!(shell_error(bad_memory).message().contains("memoryMax"));

    let mut bad_quota = valid_settings();
    bad_quota["profiles"]["workspace-default"]["cpuQuota"] = json!("150");
    assert!(shell_error(bad_quota).message().contains("cpuQuota"));

    let mut wildcard = valid_settings();
    wildcard["profiles"]["workspace-default"]["allowedDomains"] = json!(["*.github.com:443"]);
    assert!(shell_error(wildcard).message().contains("allowedDomains"));

    let mut relative_read = valid_settings();
    relative_read["profiles"]["workspace-default"]["runtimeReadPaths"] = json!(["usr"]);
    assert!(shell_error(relative_read)
        .message()
        .contains("runtimeReadPaths"));
}

#[test]
fn credential_hosts_are_exact_and_unique() {
    let mut duplicate = valid_settings();
    duplicate["profiles"]["workspace-default"]["vaultCredentialHosts"] =
        json!(["api.example.com", "API.example.com"]);
    assert!(shell_error(duplicate).message().contains("duplicate"));

    let mut with_port = valid_settings();
    with_port["profiles"]["workspace-default"]["vaultCredentialHosts"] =
        json!(["api.example.com:443"]);
    assert!(shell_error(with_port).message().contains("exact host"));

    let mut ipv4 = valid_settings();
    ipv4["profiles"]["workspace-default"]["vaultCredentialHosts"] = json!(["10.1.2.3"]);
    assert!(load_ok(&ipv4));
}

fn load_ok(value: &Value) -> bool {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    std::fs::write(&path, value.to_string()).unwrap();
    load(&path, true).is_ok()
}

#[test]
fn settings_path_resolution() {
    let home = Path::new("/home/tester");
    assert_eq!(
        resolve_settings_path(None, Some(home)).unwrap(),
        home.join(".peri-sandbox/settings.json")
    );
    assert_eq!(
        resolve_settings_path(Some(""), Some(home)).unwrap(),
        home.join(".peri-sandbox/settings.json")
    );
    let explicit = absolute("peri/settings.json");
    assert_eq!(
        resolve_settings_path(Some(&explicit), None).unwrap(),
        PathBuf::from(&explicit)
    );
    let relative = resolve_settings_path(Some("config/settings.json"), Some(home)).unwrap();
    assert!(relative.is_absolute());
    assert!(relative.ends_with("config/settings.json"));
    assert!(resolve_settings_path(None, None).is_err());
}
