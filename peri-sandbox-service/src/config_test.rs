use std::collections::HashMap;
use std::path::Path;

use super::*;

fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
    let map: HashMap<String, OsString> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), OsString::from(value)))
        .collect();
    move |name| map.get(name).cloned()
}

fn home() -> &'static Path {
    Path::new("/home/tester")
}

#[test]
fn native_service_defaults_to_loopback() {
    let config = ServeConfig::from_lookup(&lookup(&[(TOKEN_ENV, "token")]), Some(home())).unwrap();
    assert_eq!(config.bind.hostname, "127.0.0.1");
    assert_eq!(config.bind.port, 8081);
    assert!(config.token.matches(Some("Bearer token")));
    assert_eq!(config.sandboxes_root, home().join(".peri-swarm/sandboxes"));
    assert_eq!(config.idle_ms, DEFAULT_IDLE_MS);
}

#[test]
fn loopback_hosts_need_no_opt_in() {
    for bind in ["127.0.0.1:9000", "localhost:9000", "[::1]:9000"] {
        let config = ServeConfig::from_lookup(
            &lookup(&[(BIND_ENV, bind), (TOKEN_ENV, "token")]),
            Some(home()),
        )
        .unwrap();
        assert_eq!(config.bind.port, 9000, "{bind}");
    }
}

#[test]
fn loopback_requires_a_token() {
    let error = ServeConfig::from_lookup(&lookup(&[]), Some(home())).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidConfig);
    assert!(error.message().contains(TOKEN_ENV));
}

#[test]
fn native_service_rejects_legacy_runtime_options() {
    for (name, value) in [(LEGACY_HTTP_ENV, "1"), (SRT_CLI_ENV, "/bin/srt")] {
        let error = ServeConfig::from_lookup(
            &lookup(&[(name, value), (TOKEN_ENV, "token")]),
            Some(home()),
        )
        .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidConfig);
        assert!(error.message().contains(name));
    }

    let disabled = [
        (LEGACY_HTTP_ENV, "0"),
        (SRT_CLI_ENV, ""),
        (TOKEN_ENV, "token"),
    ];
    assert!(ServeConfig::from_lookup(&lookup(&disabled), Some(home())).is_ok());
}

#[test]
fn non_loopback_requires_flag_and_token() {
    let no_flag = BindAddress::parse("0.0.0.0:8081", BindPolicy::default()).unwrap_err();
    assert_eq!(no_flag.code(), ErrorCode::InvalidConfig);
    assert!(no_flag.message().contains("loopback"));

    let no_token = BindAddress::parse(
        "0.0.0.0:8081",
        BindPolicy {
            allow_non_loopback: true,
            token_present: false,
        },
    )
    .unwrap_err();
    assert!(no_token.message().contains(TOKEN_ENV));

    let accepted = BindAddress::parse(
        "0.0.0.0:8081",
        BindPolicy {
            allow_non_loopback: true,
            token_present: true,
        },
    )
    .unwrap();
    assert_eq!(accepted.hostname, "0.0.0.0");
}

#[test]
fn allow_non_loopback_flag_variants() {
    for truthy in ["1", "true", "YES", " on "] {
        assert!(parse_allow_non_loopback(Some(truthy)).unwrap(), "{truthy}");
    }
    for falsy in ["0", "false", "No", "off"] {
        assert!(!parse_allow_non_loopback(Some(falsy)).unwrap(), "{falsy}");
    }
    assert!(!parse_allow_non_loopback(None).unwrap());
    let invalid = parse_allow_non_loopback(Some("maybe")).unwrap_err();
    assert_eq!(invalid.code(), ErrorCode::InvalidConfig);
}

#[test]
fn bind_port_must_be_one_to_65535() {
    for invalid in [
        "127.0.0.1",
        "127.0.0.1:",
        "127.0.0.1:0",
        "127.0.0.1:65536",
        "127.0.0.1:8a",
        ":8081",
    ] {
        let error = BindAddress::parse(invalid, BindPolicy::default()).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidConfig, "{invalid}");
    }
    let parsed = BindAddress::parse("127.0.0.1:65535", BindPolicy::default()).unwrap();
    assert_eq!(parsed.port, 65535);
}

#[test]
fn bind_display_brackets_ipv6() {
    let parsed = BindAddress::parse("[::1]:8081", BindPolicy::default()).unwrap();
    assert_eq!(parsed.display(), "[::1]:8081");
    assert_eq!(
        BindAddress::parse("localhost:8081", BindPolicy::default())
            .unwrap()
            .display(),
        "localhost:8081"
    );
}

#[test]
fn sandboxes_root_defaults_and_requires_absolute() {
    assert_eq!(
        resolve_sandboxes_root(None, Some(home())).unwrap(),
        home().join(".peri-swarm/sandboxes")
    );
    assert_eq!(
        resolve_sandboxes_root(Some(""), Some(home())).unwrap(),
        home().join(".peri-swarm/sandboxes")
    );
    let relative = resolve_sandboxes_root(Some("relative/root"), Some(home())).unwrap_err();
    assert!(relative.message().contains("absolute"));
    assert!(resolve_sandboxes_root(None, None).is_err());
    let absolute_root = std::env::temp_dir().join("sandboxes");
    assert_eq!(
        resolve_sandboxes_root(Some(absolute_root.to_str().unwrap()), None).unwrap(),
        absolute_root
    );
}

#[test]
fn idle_threshold_parsing() {
    assert_eq!(resolve_idle_ms(None).unwrap(), DEFAULT_IDLE_MS);
    assert_eq!(resolve_idle_ms(Some("  ")).unwrap(), DEFAULT_IDLE_MS);
    assert_eq!(resolve_idle_ms(Some("0")).unwrap(), 0);
    assert_eq!(resolve_idle_ms(Some("1500")).unwrap(), 1500);
    assert_eq!(
        resolve_idle_ms(Some("-1")).unwrap_err().code(),
        ErrorCode::InvalidConfig
    );
    assert_eq!(
        resolve_idle_ms(Some("1.5")).unwrap_err().code(),
        ErrorCode::InvalidConfig
    );
}

#[test]
fn token_config_rejects_whitespace_and_empty() {
    for invalid in ["", "a b"] {
        let error =
            ServeConfig::from_lookup(&lookup(&[(TOKEN_ENV, invalid)]), Some(home())).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidConfig);
        assert!(!error.message().contains(invalid) || invalid.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn normalized_absolute_path_rules() {
    assert!(is_normalized_absolute("/"));
    assert!(is_normalized_absolute("/srv/sandboxes"));
    assert!(is_normalized_absolute("/srv/sandboxes/sbx_0123/workspace"));
    assert!(!is_normalized_absolute("srv/sandboxes"));
    assert!(!is_normalized_absolute("/srv/../sandboxes"));
    assert!(!is_normalized_absolute("/srv//sandboxes"));
    assert!(!is_normalized_absolute("/srv/sandboxes/"));
    assert!(!is_normalized_absolute(""));
}

#[test]
fn prepare_root_creates_private_directory() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("nested/sandboxes");
    let prepared = prepare_sandboxes_root(&root).unwrap();
    assert!(prepared.is_dir());
    let inspection = inspect_sandboxes_root(&root).unwrap();
    assert!(inspection.exists);
    #[cfg(unix)]
    assert_eq!(inspection.mode, Some(0o700));
}

#[cfg(unix)]
#[test]
fn prepare_root_rejects_group_readable_directory() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o750)).unwrap();
    let error = prepare_sandboxes_root(&root).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidConfig);
    assert!(error.message().contains("0700"));
    // 已存在的目录不会被静默修权。
    assert_eq!(
        inspect_sandboxes_root(&root).unwrap_err().code(),
        ErrorCode::InvalidConfig
    );
}

#[cfg(unix)]
#[test]
fn root_symlink_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target");
    std::fs::create_dir(&target).unwrap();
    let link = directory.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let error = prepare_sandboxes_root(&link).unwrap_err();
    assert!(error.message().contains("real directory"));
}

#[test]
fn missing_root_is_reported_without_creating_it() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("absent");
    let inspection = inspect_sandboxes_root(&root).unwrap();
    assert!(!inspection.exists);
    assert!(!root.exists());
}
