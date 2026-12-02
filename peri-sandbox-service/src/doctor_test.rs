use std::path::Path;

use super::*;
use crate::config::{BindAddress, BindPolicy, DEFAULT_IDLE_MS};
use crate::errors::ErrorCode;
use crate::settings::{SettingsReport, SettingsSource};

fn config(root: &Path) -> ServeConfig {
    ServeConfig {
        bind: BindAddress::parse("127.0.0.1:8081", BindPolicy::default()).unwrap(),
        token: None,
        sandboxes_root: root.to_path_buf(),
        idle_ms: DEFAULT_IDLE_MS,
    }
}

fn absent_settings(path: &Path) -> Result<SettingsReport, SwarmError> {
    Ok(SettingsReport {
        path: path.to_path_buf(),
        source: SettingsSource::Absent,
        settings: None,
    })
}

fn input(config: ServeConfig, platform: &str, selection: &str) -> DoctorInput {
    let settings_path = std::env::temp_dir().join("peri-sandbox-doctor-settings.json");
    DoctorInput {
        config,
        platform: platform.to_owned(),
        provider_selection: selection.to_owned(),
        settings: absent_settings(&settings_path),
        settings_path: Some(settings_path),
    }
}

#[test]
fn provider_mapping_matches_bun() {
    assert_eq!(
        select_provider("macos", "auto").unwrap(),
        ProviderKind::MacosProcessGroup
    );
    assert_eq!(
        select_provider("linux", "auto").unwrap(),
        ProviderKind::SystemdUserUnit
    );
    assert_eq!(
        select_provider("linux", "process-group").unwrap(),
        ProviderKind::LinuxProcessGroup
    );
    assert_eq!(
        select_provider("linux", "systemd").unwrap(),
        ProviderKind::SystemdUserUnit
    );
    assert_eq!(
        select_provider("macos", "process-group")
            .unwrap_err()
            .code(),
        ErrorCode::UnsupportedEnvironment
    );
    assert_eq!(
        select_provider("windows", "auto").unwrap_err().code(),
        ErrorCode::UnsupportedEnvironment
    );
    let unknown = select_provider("linux", "docker").unwrap_err();
    assert_eq!(unknown.code(), ErrorCode::InvalidOptions);
    assert!(unknown
        .message()
        .contains("auto, systemd, process-group, macos or direct"));
}

#[test]
fn supported_report_prints_bind_root_and_provider() {
    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::prepare_sandboxes_root(&directory.path().join("sandboxes")).unwrap();
    let report = report(input(config(&root), "linux", "process-group"));
    assert!(report.supported, "{report:?}");
    assert!(report.error.is_none());
    assert_eq!(report.bind, "127.0.0.1:8081");
    assert_eq!(report.sandboxes_root, root.display().to_string());
    assert!(report.root_exists);
    assert_eq!(report.provider.as_deref(), Some("linux-process-group"));
    assert_eq!(report.provider_selection, "process-group");
    assert_eq!(report.settings_source, "absent");
    #[cfg(unix)]
    assert_eq!(report.root_mode.as_deref(), Some("0700"));
    for check in ["bind", "root", "settings", "provider"] {
        assert!(report.checks[check].ok, "{check}");
    }
}

#[test]
fn missing_root_is_unsupported_and_not_created() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("absent");
    let report = report(input(config(&root), "macos", "auto"));
    assert!(!report.supported);
    assert!(!report.root_exists);
    assert!(report.checks["root"]
        .error
        .as_deref()
        .unwrap()
        .contains("does not exist"));
    assert!(report.error.unwrap().contains("does not exist"));
    assert!(!root.exists());
}

#[cfg(unix)]
#[test]
fn permissive_root_is_unsupported() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    let report = report(input(config(&root), "linux", "auto"));
    assert!(!report.supported);
    assert!(report.checks["root"]
        .error
        .as_deref()
        .unwrap()
        .contains("0700"));
}

#[test]
fn invalid_provider_selection_is_unsupported() {
    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::prepare_sandboxes_root(&directory.path().join("sandboxes")).unwrap();
    let report = report(input(config(&root), "linux", "docker"));
    assert!(!report.supported);
    assert!(report.provider.is_none());
    assert!(report.checks["provider"].error.is_some());
}

#[test]
fn settings_errors_are_reported_with_their_path() {
    let directory = tempfile::tempdir().unwrap();
    let root = crate::config::prepare_sandboxes_root(&directory.path().join("sandboxes")).unwrap();
    let mut input = input(config(&root), "linux", "auto");
    let settings_path = std::env::temp_dir().join("peri-sandbox-doctor-settings.json");
    input.settings = Err(SwarmError::new(
        ErrorCode::InvalidOptions,
        "Invalid sandbox settings: periPath must be a normalized absolute path.",
    ));
    let report = report(input);
    assert!(!report.supported);
    assert_eq!(report.settings_source, "error");
    assert_eq!(report.settings, settings_path.display().to_string());
    assert!(report.checks["settings"]
        .error
        .as_deref()
        .unwrap()
        .contains("periPath"));
}
