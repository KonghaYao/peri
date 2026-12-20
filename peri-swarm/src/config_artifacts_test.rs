use std::collections::HashMap;
use std::time::Duration;

use tempfile::TempDir;

use super::*;
use crate::config::{ConfigError, SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn parse(values: &HashMap<String, String>) -> Result<Option<ArtifactsConfig>, ConfigError> {
    ArtifactsConfig::from_env_map(&|name| values.get(name).cloned())
}

fn fs_env(root: &str) -> HashMap<String, String> {
    env(&[(BACKEND_ENV, "fs"), (ROOT_ENV, root)])
}

/// Platform-absolute directory under the OS temp root. Tests only parse the
/// path; they never touch the filesystem. Windows rejects `/`-rooted paths as
/// relative, so fixtures cannot hardcode POSIX absolute paths.
fn absolute_test_path(parts: &[&str]) -> PathBuf {
    let mut path = std::env::temp_dir();
    for part in parts {
        path.push(part);
    }
    path
}

fn absolute_test_path_string(parts: &[&str]) -> String {
    absolute_test_path(parts)
        .to_str()
        .expect("temp paths must be valid UTF-8")
        .to_owned()
}

#[test]
fn unset_backend_without_settings_disables_artifacts() {
    let parsed = parse(&HashMap::new()).expect("empty environment");
    assert!(parsed.is_none());
}

#[test]
fn orphan_artifact_settings_without_backend_fail_closed() {
    let variables = [
        ROOT_ENV,
        STAGING_DIR_ENV,
        MAX_FILE_BYTES_ENV,
        READ_CONCURRENCY_ENV,
        IO_TIMEOUT_MS_ENV,
        S3_BUCKET_ENV,
        S3_REGION_ENV,
        S3_ENDPOINT_ENV,
        S3_PREFIX_ENV,
        S3_FORCE_PATH_STYLE_ENV,
        S3_ACCESS_KEY_ENV,
        S3_SECRET_KEY_ENV,
        S3_SESSION_TOKEN_ENV,
    ];
    for variable in variables {
        let values = env(&[(variable, "value")]);
        let error = parse(&values).expect_err(variable);
        match error {
            ConfigError::Invalid {
                variable: named,
                reason,
            } => {
                assert_eq!(named, BACKEND_ENV);
                assert!(
                    reason.contains(variable),
                    "the error must name the orphan variable: {reason}"
                );
            }
            other => panic!("unexpected error for {variable}: {other}"),
        }
    }
    let error = parse(&env(&[(BACKEND_ENV, "   ")])).expect_err("blank backend");
    assert!(matches!(
        error,
        ConfigError::Invalid {
            variable: BACKEND_ENV,
            ..
        }
    ));
}

#[test]
fn mini_data_environment_never_configures_artifacts() {
    let workspace: TempDir = tempfile::tempdir().expect("workspace");
    let values = env(&[
        (API_KEY_ENV, "0123456789abcdef01234567"),
        (
            WORKSPACE_ROOT_ENV,
            workspace.path().to_str().expect("utf-8 workspace"),
        ),
        ("PERI_MINI_DATA", "/tmp/peri-mini-data"),
    ]);
    let config = SwarmConfig::from_env_map(|name: &str| values.get(name).cloned())
        .expect("artifact variables do not affect an unset backend");
    assert!(config.artifacts.is_none());
}

#[test]
fn fs_backend_requires_a_dedicated_absolute_root_and_defaults_staging() {
    let root = absolute_test_path_string(&["peri", "artifacts", "root"]);
    let parsed = parse(&fs_env(&root))
        .expect("valid fs config")
        .expect("configured");
    match &parsed.backend {
        ArtifactsBackend::Fs(fs) => assert_eq!(fs.root, PathBuf::from(&root)),
        other => panic!("expected fs backend: {other:?}"),
    }
    assert_eq!(parsed.backend.name(), "fs");
    assert_eq!(parsed.staging_dir, PathBuf::from(&root).join(".staging"));
    assert_eq!(parsed.max_file_bytes, DEFAULT_MAX_FILE_BYTES);
    assert_eq!(parsed.read_concurrency, DEFAULT_READ_CONCURRENCY);
    assert_eq!(
        parsed.io_timeout,
        Duration::from_millis(DEFAULT_IO_TIMEOUT_MS)
    );

    let staging = absolute_test_path_string(&["peri", "artifacts", "staging"]);
    let custom = parse(&env(&[
        (BACKEND_ENV, "fs"),
        (ROOT_ENV, root.as_str()),
        (STAGING_DIR_ENV, staging.as_str()),
        (MAX_FILE_BYTES_ENV, "65536"),
        (READ_CONCURRENCY_ENV, "3"),
        (IO_TIMEOUT_MS_ENV, "2500"),
    ]))
    .expect("explicit bounds")
    .expect("configured");
    assert_eq!(custom.staging_dir, PathBuf::from(&staging));
    assert_eq!(custom.max_file_bytes, 65_536);
    assert_eq!(custom.read_concurrency, 3);
    assert_eq!(custom.io_timeout, Duration::from_millis(2_500));
}

#[test]
fn fs_backend_rejects_missing_relative_root_and_parent_traversal() {
    let missing_root = env(&[(BACKEND_ENV, "fs")]);
    assert!(matches!(
        parse(&missing_root).expect_err("missing root"),
        ConfigError::MissingEnv(ROOT_ENV)
    ));

    let root = absolute_test_path_string(&["peri", "artifacts", "root"]);
    let escape_root = absolute_test_path_string(&["peri", "artifacts", "..", "escape"]);
    let nul_root = format!("{root}\0b");
    let padded_root = format!(" {root} ");
    // `/` is the filesystem root on Unix; on Windows it is drive-relative and
    // is rejected before the dedicated-directory check.
    for root in [
        "",
        "relative/path",
        "/",
        escape_root.as_str(),
        nul_root.as_str(),
        padded_root.as_str(),
    ] {
        let error = parse(&fs_env(root)).expect_err(root);
        assert!(
            matches!(
                error,
                ConfigError::Invalid {
                    variable: ROOT_ENV,
                    ..
                }
            ),
            "{root}: {error}"
        );
    }

    let escape_staging = absolute_test_path_string(&["peri", "artifacts", "..", "staging"]);
    let nul_staging = format!("{root}\0b");
    for staging in [
        "",
        "relative/staging",
        "/",
        escape_staging.as_str(),
        nul_staging.as_str(),
    ] {
        let mut values = fs_env(&root);
        values.insert(STAGING_DIR_ENV.to_owned(), staging.to_owned());
        let error = parse(&values).expect_err(staging);
        assert!(
            matches!(
                error,
                ConfigError::Invalid {
                    variable: STAGING_DIR_ENV,
                    ..
                }
            ),
            "{staging}: {error}"
        );
    }
}

#[test]
fn fs_backend_accepts_the_exact_bounds_and_rejects_out_of_range_values() {
    let root = absolute_test_path_string(&["peri", "artifacts", "root"]);
    let mut boundary = fs_env(&root);
    boundary.insert(
        MAX_FILE_BYTES_ENV.to_owned(),
        MAX_MAX_FILE_BYTES.to_string(),
    );
    boundary.insert(
        READ_CONCURRENCY_ENV.to_owned(),
        MAX_READ_CONCURRENCY.to_string(),
    );
    boundary.insert(IO_TIMEOUT_MS_ENV.to_owned(), MAX_IO_TIMEOUT_MS.to_string());
    let parsed = parse(&boundary).expect("max bounds").expect("configured");
    assert_eq!(parsed.max_file_bytes, MAX_MAX_FILE_BYTES);
    assert_eq!(parsed.read_concurrency, MAX_READ_CONCURRENCY);
    assert_eq!(parsed.io_timeout, Duration::from_millis(MAX_IO_TIMEOUT_MS));

    let mut minimum = fs_env(&root);
    minimum.insert(MAX_FILE_BYTES_ENV.to_owned(), "1".to_owned());
    minimum.insert(READ_CONCURRENCY_ENV.to_owned(), "1".to_owned());
    minimum.insert(IO_TIMEOUT_MS_ENV.to_owned(), "1".to_owned());
    let parsed = parse(&minimum).expect("min bounds").expect("configured");
    assert_eq!(parsed.max_file_bytes, 1);
    assert_eq!(parsed.read_concurrency, 1);
    assert_eq!(parsed.io_timeout, Duration::from_millis(1));

    for (variable, value) in [
        (MAX_FILE_BYTES_ENV, "0"),
        (
            MAX_FILE_BYTES_ENV,
            (MAX_MAX_FILE_BYTES + 1).to_string().as_str(),
        ),
        (MAX_FILE_BYTES_ENV, "many"),
        (READ_CONCURRENCY_ENV, "0"),
        (
            READ_CONCURRENCY_ENV,
            (MAX_READ_CONCURRENCY + 1).to_string().as_str(),
        ),
        (READ_CONCURRENCY_ENV, "wide"),
        (IO_TIMEOUT_MS_ENV, "0"),
        (
            IO_TIMEOUT_MS_ENV,
            (MAX_IO_TIMEOUT_MS + 1).to_string().as_str(),
        ),
        (IO_TIMEOUT_MS_ENV, "slow"),
    ] {
        let mut values = fs_env(&root);
        values.insert(variable.to_owned(), value.to_owned());
        let error = parse(&values).expect_err(value);
        assert!(
            matches!(
                error,
                ConfigError::Invalid {
                    variable: named,
                    ..
                } if named == variable
            ),
            "{variable}={value}: {error}"
        );
    }
}

#[test]
fn fs_backend_ignores_s3_only_settings() {
    let root = absolute_test_path_string(&["peri", "artifacts", "root"]);
    let values = env(&[
        (BACKEND_ENV, "fs"),
        (ROOT_ENV, root.as_str()),
        (S3_BUCKET_ENV, "bucket"),
        (S3_REGION_ENV, "us-east-1"),
        (S3_ACCESS_KEY_ENV, "not a variable name"),
    ]);
    let parsed = parse(&values)
        .expect("fs ignores s3 settings")
        .expect("configured");
    assert!(matches!(parsed.backend, ArtifactsBackend::Fs(_)));
}

#[test]
fn unknown_backend_is_rejected() {
    let error = parse(&env(&[(BACKEND_ENV, "memory")])).expect_err("unknown backend");
    match error {
        ConfigError::Invalid {
            variable: BACKEND_ENV,
            reason,
        } => assert!(reason.contains("fs or s3")),
        other => panic!("unexpected error: {other}"),
    }
}

#[cfg(not(feature = "artifacts-s3"))]
#[test]
fn s3_requires_the_feature_in_this_build() {
    let staging = absolute_test_path_string(&["peri", "artifacts", "s3-staging"]);
    let values = env(&[
        (BACKEND_ENV, "s3"),
        (STAGING_DIR_ENV, staging.as_str()),
        (S3_BUCKET_ENV, "bucket"),
        (S3_REGION_ENV, "us-east-1"),
        ("AWS_ACCESS_KEY_ID", "access"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
    ]);
    let error = parse(&values).expect_err("s3 feature is off");
    match error {
        ConfigError::Invalid {
            variable: BACKEND_ENV,
            reason,
        } => assert!(reason.contains("artifacts-s3")),
        other => panic!("unexpected error: {other}"),
    }
}

#[cfg(feature = "artifacts-s3")]
fn s3_staging_path() -> String {
    absolute_test_path_string(&["peri", "artifacts", "s3-staging"])
}

#[cfg(feature = "artifacts-s3")]
fn s3_env() -> HashMap<String, String> {
    let staging = s3_staging_path();
    env(&[
        (BACKEND_ENV, "s3"),
        (STAGING_DIR_ENV, staging.as_str()),
        (S3_BUCKET_ENV, "artifacts-bucket"),
        (S3_REGION_ENV, "eu-west-1"),
        (S3_ENDPOINT_ENV, "https://s3.example.test"),
        (S3_PREFIX_ENV, "/peri/artifacts/"),
        (S3_FORCE_PATH_STYLE_ENV, "false"),
        ("AWS_ACCESS_KEY_ID", "ACCESS-VALUE"),
        ("AWS_SECRET_ACCESS_KEY", "SECRET-VALUE"),
        ("AWS_SESSION_TOKEN", "TOKEN-VALUE"),
    ])
}

#[cfg(feature = "artifacts-s3")]
#[test]
fn s3_backend_parses_defaults_and_redacts_credentials() {
    let parsed = parse(&s3_env())
        .expect("valid s3 config")
        .expect("configured");
    let s3 = match &parsed.backend {
        ArtifactsBackend::S3(s3) => s3,
        other => panic!("expected s3 backend: {other:?}"),
    };
    assert_eq!(parsed.backend.name(), "s3");
    assert_eq!(s3.bucket, "artifacts-bucket");
    assert_eq!(s3.region, "eu-west-1");
    assert_eq!(s3.endpoint.as_deref(), Some("https://s3.example.test"));
    assert_eq!(s3.prefix.as_deref(), Some("peri/artifacts"));
    assert!(!s3.force_path_style);
    assert_eq!(s3.access_key_id.as_str(), "ACCESS-VALUE");
    assert_eq!(s3.secret_access_key.as_str(), "SECRET-VALUE");
    assert!(s3.session_token.is_none());
    assert_eq!(parsed.staging_dir, PathBuf::from(s3_staging_path()));

    let rendered = format!("{parsed:?}");
    for secret in ["ACCESS-VALUE", "SECRET-VALUE", "TOKEN-VALUE"] {
        assert!(
            !rendered.contains(secret),
            "Debug leaked a credential: {rendered}"
        );
    }
    assert!(rendered.contains("artifacts-bucket"));
    assert!(rendered.contains("credentials_configured"));

    let staging = s3_staging_path();
    let defaults = env(&[
        (BACKEND_ENV, "s3"),
        (STAGING_DIR_ENV, staging.as_str()),
        (S3_BUCKET_ENV, "bucket"),
        (S3_REGION_ENV, "us-east-1"),
        ("AWS_ACCESS_KEY_ID", "access"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
    ]);
    let parsed = parse(&defaults).expect("defaults").expect("configured");
    let s3 = match &parsed.backend {
        ArtifactsBackend::S3(s3) => s3,
        other => panic!("expected s3 backend: {other:?}"),
    };
    assert!(s3.force_path_style);
    assert!(s3.endpoint.is_none());
    assert!(s3.prefix.is_none());
    assert!(s3.session_token.is_none());
}

#[cfg(feature = "artifacts-s3")]
#[test]
fn s3_backend_reads_only_the_selected_credential_variables() {
    let staging = s3_staging_path();
    let mut values = env(&[
        (BACKEND_ENV, "s3"),
        (STAGING_DIR_ENV, staging.as_str()),
        (S3_BUCKET_ENV, "bucket"),
        (S3_REGION_ENV, "us-east-1"),
        (S3_ACCESS_KEY_ENV, "APP_ACCESS_KEY_ID"),
        (S3_SECRET_KEY_ENV, "APP_SECRET_ACCESS_KEY"),
        (S3_SESSION_TOKEN_ENV, "APP_SESSION_TOKEN"),
        ("APP_ACCESS_KEY_ID", "custom-access"),
        ("APP_SECRET_ACCESS_KEY", "custom-secret"),
        ("APP_SESSION_TOKEN", "custom-token"),
        ("AWS_ACCESS_KEY_ID", "wrong-access"),
        ("AWS_SECRET_ACCESS_KEY", "wrong-secret"),
    ]);
    let parsed = ArtifactsConfig::from_env_map(&|name| match name {
        "AWS_ACCESS_KEY_ID" | "AWS_SECRET_ACCESS_KEY" => {
            panic!("selector overrides must not read the default credential")
        }
        other => values.get(other).cloned(),
    })
    .expect("custom selectors")
    .expect("configured");
    let s3 = match &parsed.backend {
        ArtifactsBackend::S3(s3) => s3,
        other => panic!("expected s3 backend: {other:?}"),
    };
    assert_eq!(s3.access_key_id.as_str(), "custom-access");
    assert_eq!(s3.secret_access_key.as_str(), "custom-secret");
    assert_eq!(
        s3.session_token.as_ref().map(|value| value.as_str()),
        Some("custom-token")
    );
    let rendered = format!("{parsed:?}");
    for secret in [
        "custom-access",
        "custom-secret",
        "custom-token",
        "APP_ACCESS_KEY_ID",
    ] {
        assert!(!rendered.contains(secret), "Debug leaked: {rendered}");
    }

    values.insert(S3_SECRET_KEY_ENV.to_owned(), "APP_ACCESS_KEY_ID".to_owned());
    assert!(matches!(
        parse(&values).expect_err("same selector"),
        ConfigError::Invalid {
            variable: S3_SECRET_KEY_ENV,
            ..
        }
    ));
}

#[cfg(feature = "artifacts-s3")]
#[test]
fn s3_backend_rejects_invalid_settings_without_echoing_values() {
    let base = s3_env();
    let mut missing_bucket = base.clone();
    missing_bucket.remove(S3_BUCKET_ENV);
    assert!(matches!(
        parse(&missing_bucket).expect_err("missing bucket"),
        ConfigError::MissingEnv(S3_BUCKET_ENV)
    ));
    let mut missing_region = base.clone();
    missing_region.remove(S3_REGION_ENV);
    assert!(matches!(
        parse(&missing_region).expect_err("missing region"),
        ConfigError::MissingEnv(S3_REGION_ENV)
    ));
    let mut missing_staging = base.clone();
    missing_staging.remove(STAGING_DIR_ENV);
    assert!(matches!(
        parse(&missing_staging).expect_err("missing staging"),
        ConfigError::MissingEnv(STAGING_DIR_ENV)
    ));

    for (variable, value) in [(S3_BUCKET_ENV, "   "), (S3_REGION_ENV, " ")] {
        let mut values = base.clone();
        values.insert(variable.to_owned(), value.to_owned());
        assert!(
            matches!(
                parse(&values).expect_err("blank required setting"),
                ConfigError::MissingEnv(named) if named == variable
            ),
            "{variable}={value:?} must be missing"
        );
    }

    for (variable, value) in [
        (S3_BUCKET_ENV, "bad bucket"),
        (S3_BUCKET_ENV, "bucket\n"),
        (S3_REGION_ENV, "us east 1"),
        (S3_ENDPOINT_ENV, "ftp://example.test"),
        (S3_ENDPOINT_ENV, "https://user:pass@example.test"),
        (S3_ENDPOINT_ENV, "https://example.test?secret=1"),
        (S3_ENDPOINT_ENV, "not a url"),
        (S3_PREFIX_ENV, ".."),
        (S3_PREFIX_ENV, "a//b"),
        (S3_PREFIX_ENV, "a/./b"),
        (S3_PREFIX_ENV, "a/\u{7f}b"),
        (S3_FORCE_PATH_STYLE_ENV, "maybe"),
        (S3_ACCESS_KEY_ENV, "not a variable"),
        (S3_ACCESS_KEY_ENV, "AWS_SECRET_ACCESS_KEY"),
        (S3_SECRET_KEY_ENV, S3_BUCKET_ENV),
        (S3_ACCESS_KEY_ENV, "UNSET_ACCESS_KEY"),
        (S3_SECRET_KEY_ENV, "UNSET_SECRET_KEY"),
    ] {
        let mut values = base.clone();
        values.insert(variable.to_owned(), value.to_owned());
        let error = parse(&values).expect_err(&format!("{variable}={value}"));
        match error {
            ConfigError::Invalid { reason, .. } => {
                for secret in ["ACCESS-VALUE", "SECRET-VALUE", "TOKEN-VALUE"] {
                    assert!(
                        !reason.contains(secret),
                        "error leaked a credential: {reason}"
                    );
                }
            }
            other => panic!("{variable}={value}: unexpected error {other}"),
        }
    }
}

#[cfg(feature = "artifacts-s3")]
#[test]
fn s3_backend_accepts_a_blank_prefix_as_none() {
    let mut values = s3_env();
    values.insert(S3_PREFIX_ENV.to_owned(), "///".to_owned());
    let parsed = parse(&values).expect("blank prefix").expect("configured");
    let s3 = match &parsed.backend {
        ArtifactsBackend::S3(s3) => s3,
        other => panic!("expected s3 backend: {other:?}"),
    };
    assert!(s3.prefix.is_none());
}

#[test]
fn artifact_endpoints_require_https() {
    for endpoint in ["http://storage.example:9000", "http://127.0.0.1:9000"] {
        assert!(super::validate_endpoint(endpoint).is_err());
    }
    assert!(super::validate_endpoint("https://storage.example:9000").is_ok());
}
