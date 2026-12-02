use super::*;

#[test]
fn auto_mapping_matches_bun() {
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
        select_provider("linux", "macos").unwrap_err().code(),
        ErrorCode::UnsupportedEnvironment
    );
    assert_eq!(
        select_provider("windows", "auto").unwrap_err().code(),
        ErrorCode::UnsupportedEnvironment
    );
}

#[test]
fn direct_is_available_on_every_platform() {
    assert_eq!(
        select_provider("macos", "direct").unwrap(),
        ProviderKind::Direct
    );
    assert_eq!(
        select_provider("linux", "direct").unwrap(),
        ProviderKind::Direct
    );
    assert_eq!(ProviderKind::Direct.as_str(), "direct");
}

#[test]
fn explicit_macos_selection_requires_macos() {
    assert_eq!(
        select_provider("macos", "macos").unwrap(),
        ProviderKind::MacosProcessGroup
    );
    let error = select_provider("linux", "macos").unwrap_err();
    assert!(error.message().contains("requires macos"));
}

#[test]
fn unknown_selection_lists_every_accepted_value() {
    let error = select_provider("linux", "docker").unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidOptions);
    assert!(error
        .message()
        .contains("auto, systemd, process-group, macos or direct"));
    assert!(error.message().contains("docker"));
}
