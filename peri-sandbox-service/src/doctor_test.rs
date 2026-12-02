use std::path::{Path, PathBuf};

use super::*;
use crate::config::{BindAddress, BindPolicy, DEFAULT_IDLE_MS};
use crate::errors::ErrorCode;
use crate::lifecycle::launch::srt_runtime_from_value;
use crate::settings::{SettingsReport, SettingsSource};

const EXECUTABLE: &str = "/opt/peri/bin/peri-sandbox";
const SRT_CLI: &str = "/opt/srt/bin/srt";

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

fn probe() -> EnvironmentProbe {
    EnvironmentProbe::fixed()
        .with_executable(EXECUTABLE)
        .with_executable(SRT_CLI)
}

fn input(config: ServeConfig, platform: &str, selection: &str) -> DoctorInput {
    let settings_path = std::env::temp_dir().join("peri-sandbox-doctor-settings.json");
    DoctorInput {
        config,
        platform: platform.to_owned(),
        provider_selection: selection.to_owned(),
        settings: absent_settings(&settings_path),
        settings_path: Some(settings_path),
        executable: PathBuf::from(EXECUTABLE),
        srt: Ok(Some(SrtRuntime::new(SRT_CLI))),
        probe: probe(),
    }
}

fn prepared_root(directory: &tempfile::TempDir) -> PathBuf {
    crate::config::prepare_sandboxes_root(&directory.path().join("sandboxes")).unwrap()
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
    let unknown = select_provider("linux", "docker").unwrap_err();
    assert_eq!(unknown.code(), ErrorCode::InvalidOptions);
    assert!(unknown
        .message()
        .contains("auto, systemd, process-group, macos or direct"));
}

#[test]
fn linux_process_group_report_prints_the_actual_provider_and_quota_warning() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "process-group");
    input.probe = probe()
        .with_command("bwrap")
        .with_command("socat")
        .with_command("bash")
        .with_command("rg");
    let report = report(input);
    assert!(report.supported, "{report:?}");
    assert!(report.error.is_none());
    assert_eq!(report.bind, "127.0.0.1:8081");
    assert!(!report.auth);
    assert_eq!(report.sandboxes_root, root.display().to_string());
    assert!(report.root_exists);
    assert_eq!(report.provider.as_deref(), Some("linux-process-group"));
    assert_eq!(report.provider_selection, "process-group");
    assert_eq!(report.executable, EXECUTABLE);
    assert_eq!(report.srt_cli.as_deref(), Some(SRT_CLI));
    assert_eq!(report.settings_source, "absent");
    let warning = report.provider_warning.as_deref().unwrap();
    assert!(warning.contains("systemd-user-unit"), "{warning}");
    assert!(warning.contains("linux-process-group"), "{warning}");
    #[cfg(unix)]
    assert_eq!(report.root_mode.as_deref(), Some("0700"));
    for check in [
        "bind",
        "executable",
        "platform",
        "provider",
        "root",
        "settings",
        "srt",
        "token",
    ] {
        assert!(report.checks[check].ok, "{check}: {report:?}");
    }
}

#[test]
fn systemd_report_has_no_quota_warning() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "systemd");
    input.probe = probe()
        .with_command("systemd-run")
        .with_command("systemctl")
        .with_cgroup_v2(true);
    let report = report(input);
    assert!(report.supported, "{report:?}");
    assert_eq!(report.provider.as_deref(), Some("systemd-user-unit"));
    assert!(report.provider_warning.is_none());
}

#[test]
fn auto_on_linux_resolves_to_systemd_and_keeps_the_old_mapping() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "auto");
    input.probe = probe()
        .with_command("systemd-run")
        .with_command("systemctl")
        .with_cgroup_v2(true);
    let report = report(input);
    assert!(report.supported, "{report:?}");
    assert_eq!(report.provider_selection, "auto");
    assert_eq!(report.provider.as_deref(), Some("systemd-user-unit"));
    assert!(report.provider_warning.is_none());
}

#[test]
fn macos_report_requires_sandbox_exec() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let report = report(input(config(&root), "macos", "auto"));
    assert!(!report.supported);
    assert!(report.checks["provider"]
        .error
        .as_deref()
        .unwrap()
        .contains("sandbox-exec"));
    assert!(!report.checks["provider"].ok);
}

#[test]
fn macos_report_succeeds_with_sandbox_exec() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "macos", "auto");
    input.probe = probe().with_executable("/usr/bin/sandbox-exec");
    let report = report(input);
    assert!(report.supported, "{report:?}");
    assert_eq!(report.provider.as_deref(), Some("macos-process-group"));
}

#[test]
fn direct_needs_no_srt_or_isolation_tools() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "macos", "direct");
    input.srt = Ok(None);
    input.probe = EnvironmentProbe::fixed().with_executable(EXECUTABLE);
    let report = report(input);
    assert!(report.supported, "{report:?}");
    assert_eq!(report.provider.as_deref(), Some("direct"));
    assert!(report.srt_cli.is_none());
    assert!(report.provider_warning.is_some());
}

#[test]
fn direct_ignores_an_invalid_srt_cli_value() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "macos", "direct");
    // `serve` 对 direct 不读取该变量；doctor 的 srt 检查也必须放行。
    input.srt = srt_runtime_from_value(Some(std::ffi::OsStr::new("bin/srt")));
    input.probe = EnvironmentProbe::fixed().with_executable(EXECUTABLE);
    let report = report(input);
    assert!(report.supported, "{report:?}");
    assert!(report.checks["srt"].ok);
    assert!(report.srt_cli.is_none());
}

#[test]
fn isolated_provider_requires_the_srt_cli() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "process-group");
    input.srt = Ok(None);
    input.probe = probe()
        .with_command("bwrap")
        .with_command("socat")
        .with_command("bash")
        .with_command("rg");
    let report = report(input);
    assert!(!report.supported);
    let error = report.checks["srt"].error.as_deref().unwrap();
    assert!(error.contains(SRT_CLI_ENV), "{error}");
    assert!(
        report.checks["provider"].ok,
        "provider prerequisites are separate from the SRT CLI check"
    );
}

#[test]
fn linux_process_group_requires_ripgrep() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "process-group");
    input.probe = probe()
        .with_command("bwrap")
        .with_command("socat")
        .with_command("bash");
    let report = report(input);
    assert!(!report.supported);
    assert!(report.checks["provider"]
        .error
        .as_deref()
        .unwrap()
        .ends_with("unavailable: rg"));
}

#[test]
fn relative_srt_cli_is_reported_as_a_config_error() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "process-group");
    input.srt = srt_runtime_from_value(Some(std::ffi::OsStr::new("bin/srt")));
    let report = report(input);
    assert!(!report.supported);
    assert!(report.checks["srt"]
        .error
        .as_deref()
        .unwrap()
        .contains(SRT_CLI_ENV));
}

#[test]
fn unprivileged_account_is_required_for_isolated_providers() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "process-group");
    input.probe = probe()
        .with_command("bwrap")
        .with_command("socat")
        .with_command("bash")
        .with_unprivileged(false);
    let report = report(input);
    assert!(!report.supported);
    assert!(report.checks["provider"]
        .error
        .as_deref()
        .unwrap()
        .contains("unprivileged"));
}

#[test]
fn missing_worker_executable_is_unsupported() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "direct");
    input.probe = EnvironmentProbe::fixed();
    let report = report(input);
    assert!(!report.supported);
    assert!(report.checks["executable"]
        .error
        .as_deref()
        .unwrap()
        .contains("not executable"));
}

#[test]
fn windows_is_reported_as_unsupported_environment() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let report = report(input(config(&root), "windows", "auto"));
    assert!(!report.supported);
    assert!(report.checks["platform"]
        .error
        .as_deref()
        .unwrap()
        .contains("unsupported_environment"));
    assert!(report.provider.is_none());
}

#[test]
fn missing_root_is_unsupported_and_not_created() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("absent");
    let mut input = input(config(&root), "macos", "auto");
    input.probe = probe().with_executable("/usr/bin/sandbox-exec");
    let report = report(input);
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
    let root = prepared_root(&directory);
    let report = report(input(config(&root), "linux", "docker"));
    assert!(!report.supported);
    assert!(report.provider.is_none());
    let error = report.checks["provider"].error.as_deref().unwrap();
    assert!(error.contains("docker"), "{error}");
    assert!(error.contains("auto, systemd, process-group, macos or direct"));
}

#[test]
fn settings_errors_are_reported_with_their_path() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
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

#[test]
fn non_loopback_bind_without_a_token_fails_the_token_check() {
    let directory = tempfile::tempdir().unwrap();
    let root = prepared_root(&directory);
    let mut input = input(config(&root), "linux", "direct");
    input.config.bind = BindAddress {
        hostname: "0.0.0.0".to_owned(),
        port: 8081,
    };
    input.probe = EnvironmentProbe::fixed().with_executable(EXECUTABLE);
    let report = report(input);
    assert!(!report.supported);
    assert!(report.checks["bind"].ok);
    assert!(!report.checks["token"].ok);
    assert!(!report.auth);
}
