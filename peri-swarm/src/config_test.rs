use std::collections::HashMap;
use std::time::Duration;

use tempfile::TempDir;

use super::*;

const TEST_KEY: &str = "test-deployment-key-value";

fn base_env(workspace: &TempDir) -> HashMap<String, String> {
    HashMap::from([
        (API_KEY_ENV.to_owned(), TEST_KEY.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ])
}

fn parse(env: HashMap<String, String>) -> Result<SwarmConfig, ConfigError> {
    SwarmConfig::from_env_map(|name| env.get(name).cloned())
}

#[test]
fn parses_defaults() {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = parse(base_env(&workspace)).expect("config");
    assert_eq!(config.bind_addr, DEFAULT_BIND.parse().expect("bind"));
    assert_eq!(config.sse_heartbeat, Duration::from_millis(15_000));
    assert_eq!(config.session_store.engine, "postgres");
    assert_eq!(config.session_store.access, StoreAccess::ReadWrite);
    assert!(config.session_store.locator.is_none());
    assert_eq!(
        config.workspace_root,
        std::fs::canonicalize(workspace.path()).expect("canonical")
    );
    assert!(config.api_key.verify(TEST_KEY));
}

#[test]
fn missing_api_key_is_reported_by_name_only() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut env = base_env(&workspace);
    env.remove(API_KEY_ENV);
    let error = parse(env).expect_err("missing key");
    assert_eq!(
        error.to_string(),
        "missing required environment variable PERI_SWARM_API_KEY"
    );
}

#[test]
fn debug_never_renders_the_api_key() {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = parse(base_env(&workspace)).expect("config");
    let rendered = format!("{config:?}");
    assert!(!rendered.contains(TEST_KEY));
    assert!(rendered.contains("<redacted>"));
}

#[test]
fn api_key_comparison_rejects_different_values_and_lengths() {
    let workspace = tempfile::tempdir().expect("workspace");
    let config = parse(base_env(&workspace)).expect("config");
    assert!(config.api_key.verify(TEST_KEY));
    assert!(!config.api_key.verify("test-deployment-key-valu"));
    assert!(!config.api_key.verify("test-deployment-key-value-x"));
    assert!(!config.api_key.verify(""));
}

#[test]
fn rejects_non_loopback_bind() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut env = base_env(&workspace);
    env.insert(BIND_ENV.to_owned(), "0.0.0.0:8787".to_owned());
    let error = parse(env).expect_err("non-loopback bind");
    assert!(error.to_string().contains("loopback"));
    // The error must name the opt-in that is missing.
    assert!(error.to_string().contains(BIND_ALLOW_NON_LOOPBACK_ENV));
}

#[test]
fn bind_opt_in_is_the_only_way_to_a_non_loopback_address() {
    let workspace = tempfile::tempdir().expect("workspace");

    for enabled in ["1", "true", "yes", "on", " TRUE "] {
        let mut env = base_env(&workspace);
        env.insert(BIND_ENV.to_owned(), "0.0.0.0:8787".to_owned());
        env.insert(BIND_ALLOW_NON_LOOPBACK_ENV.to_owned(), enabled.to_owned());
        let config = parse(env).expect("opted-in bind");
        assert_eq!(config.bind_addr.to_string(), "0.0.0.0:8787");
    }

    for disabled in ["0", "false", "no", "off"] {
        let mut env = base_env(&workspace);
        env.insert(BIND_ENV.to_owned(), "0.0.0.0:8787".to_owned());
        env.insert(BIND_ALLOW_NON_LOOPBACK_ENV.to_owned(), disabled.to_owned());
        let error = parse(env).expect_err("switch off");
        assert!(error.to_string().contains("loopback"));
    }

    let mut env = base_env(&workspace);
    env.insert(BIND_ALLOW_NON_LOOPBACK_ENV.to_owned(), "maybe".to_owned());
    let error = parse(env).expect_err("unknown switch value");
    assert!(error.to_string().contains(BIND_ALLOW_NON_LOOPBACK_ENV));
    assert!(error.to_string().contains("1/true/yes/on"));

    // A malformed address is still a parse error, not a policy error.
    let mut env = base_env(&workspace);
    env.insert(BIND_ENV.to_owned(), "not-an-address".to_owned());
    env.insert(BIND_ALLOW_NON_LOOPBACK_ENV.to_owned(), "1".to_owned());
    let error = parse(env).expect_err("malformed bind");
    assert!(error.to_string().contains("host:port"));
}

fn bun_env(workspace: &TempDir, value: &str) -> HashMap<String, String> {
    let mut env = base_env(workspace);
    env.insert(BUN_BASE_URL_ENV.to_owned(), value.to_owned());
    env
}

#[test]
fn a_loopback_bun_base_url_is_the_token_free_default() {
    let workspace = tempfile::tempdir().expect("workspace");
    for value in [
        "http://127.0.0.1:9000",
        "http://localhost:9000",
        "http://[::1]:9000",
    ] {
        let config =
            parse(bun_env(&workspace, value)).unwrap_or_else(|error| panic!("{value}: {error}"));
        assert_eq!(
            config.bun.base_url.expect("url").as_str(),
            format!("{value}/"),
            "{value}"
        );
    }
}

#[test]
fn a_non_loopback_bun_base_url_needs_the_explicit_opt_in() {
    let workspace = tempfile::tempdir().expect("workspace");

    for value in ["http://10.0.0.5:9000", "http://peri-sandbox:8081"] {
        let error = parse(bun_env(&workspace, value)).expect_err(value);
        let message = error.to_string();
        assert!(message.contains("loopback"), "{value}: {message}");
        // The error must name the opt-in that is missing.
        assert!(
            message.contains(BUN_ALLOW_NON_LOOPBACK_ENV),
            "{value}: {message}"
        );
    }

    for disabled in ["0", "false", "no", "off"] {
        let mut env = bun_env(&workspace, "http://peri-sandbox:8081");
        env.insert(BUN_ALLOW_NON_LOOPBACK_ENV.to_owned(), disabled.to_owned());
        let error = parse(env).expect_err(disabled);
        assert!(
            error.to_string().contains("loopback"),
            "{disabled}: {error}"
        );
    }
}

#[test]
fn the_bun_opt_in_accepts_a_private_literal_or_a_dns_name() {
    let workspace = tempfile::tempdir().expect("workspace");

    for value in [
        "http://peri-sandbox:8081",
        "http://10.20.30.40:8081",
        "http://172.16.0.1:8081",
        "http://192.168.1.2:8081",
        "http://169.254.1.1:8081",
        "http://[fd00::1]:8081",
    ] {
        for enabled in ["1", "true", " TRUE "] {
            let mut env = bun_env(&workspace, value);
            env.insert(BUN_ALLOW_NON_LOOPBACK_ENV.to_owned(), enabled.to_owned());
            let config = parse(env).unwrap_or_else(|error| panic!("{value}: {error}"));
            assert_eq!(
                config.bun.base_url.expect("url").as_str(),
                format!("{value}/"),
                "{value}"
            );
        }
    }
}

#[test]
fn an_opted_in_bun_bridge_still_rejects_unspecified_and_public_literals() {
    let workspace = tempfile::tempdir().expect("workspace");

    for (value, expected) in [
        ("http://0.0.0.0:8081", "unspecified address"),
        ("http://[::]:8081", "unspecified address"),
        ("http://8.8.8.8:8081", "public address"),
        ("http://192.0.2.1:8081", "public address"),
        ("http://224.0.0.1:8081", "multicast address"),
        ("http://[2001:db8::1]:8081", "public address"),
    ] {
        let mut env = bun_env(&workspace, value);
        env.insert(BUN_ALLOW_NON_LOOPBACK_ENV.to_owned(), "1".to_owned());
        let error = parse(env).expect_err(value);
        let message = error.to_string();
        assert!(message.contains(expected), "{value}: {message}");
        assert!(message.contains(BUN_BASE_URL_ENV), "{value}: {message}");
        assert!(message.contains(value), "{value}: {message}");
    }
}

#[test]
fn bun_base_url_keeps_its_http_and_shape_rules() {
    let workspace = tempfile::tempdir().expect("workspace");

    for (value, expected) in [
        ("http://127.0.0.1", "explicit port"),
        ("https://127.0.0.1:9000", "plaintext http"),
        ("http://user:pass@127.0.0.1:9000", "embedded credentials"),
        ("http://127.0.0.1:9000/?a=1", "query and fragment"),
        ("http://127.0.0.1:9000/#frag", "query and fragment"),
        ("not-a-url", "expected a URL"),
    ] {
        let error = parse(bun_env(&workspace, value)).expect_err(value);
        assert!(error.to_string().contains(expected), "{value}: {error}");
    }

    // A written default port is still an explicit port.
    let config = parse(bun_env(&workspace, "http://127.0.0.1:80")).expect("written port");
    assert_eq!(
        config.bun.base_url.expect("url").port_or_known_default(),
        Some(80)
    );
}

#[test]
fn the_bun_opt_in_switch_rejects_unknown_values() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut env = bun_env(&workspace, "http://peri-sandbox:8081");
    env.insert(BUN_ALLOW_NON_LOOPBACK_ENV.to_owned(), "maybe".to_owned());
    let error = parse(env).expect_err("unknown switch value");
    let message = error.to_string();
    assert!(message.contains(BUN_ALLOW_NON_LOOPBACK_ENV), "{message}");
    assert!(message.contains("1/true/yes/on"), "{message}");

    // The switch is parsed even when no Bun URL is configured: a typo is an
    // operator error, not a silently ignored variable.
    let mut env = base_env(&workspace);
    env.insert(BUN_ALLOW_NON_LOOPBACK_ENV.to_owned(), "maybe".to_owned());
    let error = parse(env).expect_err("switch without a URL");
    assert!(
        error.to_string().contains(BUN_ALLOW_NON_LOOPBACK_ENV),
        "{error}"
    );
}

#[test]
fn credential_fields_accept_names_not_values() {
    let workspace = tempfile::tempdir().expect("workspace");

    let mut env = base_env(&workspace);
    env.insert(
        STORE_CREDENTIAL_ENV.to_owned(),
        "PERI_SWARM_STORE_TOKEN".to_owned(),
    );
    env.insert(
        MODEL_CREDENTIAL_ENV.to_owned(),
        "ANTHROPIC_API_KEY".to_owned(),
    );
    let config = parse(env).expect("names");
    assert_eq!(
        config.session_store.credential_env.as_deref(),
        Some("PERI_SWARM_STORE_TOKEN")
    );
    assert_eq!(
        config.model.credential_env.as_deref(),
        Some("ANTHROPIC_API_KEY")
    );

    let mut env = base_env(&workspace);
    env.insert(STORE_CREDENTIAL_ENV.to_owned(), "sk-live-value".to_owned());
    let error = parse(env).expect_err("a secret value is not a variable name");
    assert!(error.to_string().contains("environment variable name"));

    let mut env = base_env(&workspace);
    env.insert(MODEL_ENV.to_owned(), "   ".to_owned());
    let error = parse(env).expect_err("empty model");
    assert!(error.to_string().contains("must not be empty"));
}

#[test]
fn session_store_requires_postgres_and_redacts_the_dsn() {
    let workspace = tempfile::tempdir().expect("workspace");
    let mut env = base_env(&workspace);
    env.insert(
        STORE_LOCATOR_ENV.to_owned(),
        "http://user:pass@127.0.0.1:8080/db/t/d/b/".to_owned(),
    );
    let error = parse(env).expect_err("HTTP is not a PostgreSQL DSN");
    assert!(error.to_string().contains("postgres://"));

    let mut env = base_env(&workspace);
    env.insert(
        STORE_LOCATOR_ENV.to_owned(),
        "postgres://user:secret@localhost:5444/peri".to_owned(),
    );
    let config = parse(env).expect("locator");
    assert!(!format!("{config:?}").contains("secret"));
    assert_eq!(
        config.session_store.locator.expect("url").as_str(),
        "postgres://user:secret@localhost:5444/peri"
    );
}

#[test]
fn heartbeat_bounds_are_enforced() {
    let workspace = tempfile::tempdir().expect("workspace");

    for value in ["0", "abc", "600001"] {
        let mut env = base_env(&workspace);
        env.insert(SSE_HEARTBEAT_MS_ENV.to_owned(), value.to_owned());
        let error = parse(env).expect_err("invalid heartbeat");
        assert!(error.to_string().contains("expected 1..=600000"));
    }

    let mut env = base_env(&workspace);
    env.insert(SSE_HEARTBEAT_MS_ENV.to_owned(), "25".to_owned());
    let config = parse(env).expect("heartbeat");
    assert_eq!(config.sse_heartbeat, Duration::from_millis(25));
}

#[test]
fn workspace_root_must_exist() {
    let missing = std::env::temp_dir().join("peri-swarm-missing-workspace-root");
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TEST_KEY.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            missing.to_string_lossy().into_owned(),
        ),
    ]);
    let error = parse(env).expect_err("missing workspace root");
    assert!(error.to_string().contains(WORKSPACE_ROOT_ENV));
}

const RIVET_ENDPOINT_VAR: &str = "PERI_SWARM_RIVET_ENDPOINT";

fn validate_endpoint(value: &str) -> Result<url::Url, ConfigError> {
    validate_rivet_endpoint(value, RIVET_ENDPOINT_VAR)
}

#[test]
fn rivet_endpoint_accepts_loopback_private_ula_and_link_local_literals() {
    for value in [
        "http://127.0.0.1:6420",
        "http://127.255.255.255:6420",
        "http://10.1.2.3:6420",
        "http://10.255.255.255:6420",
        "http://172.16.0.1:6420",
        "http://172.31.255.255:6420",
        "http://192.168.1.1:6420",
        "http://192.168.255.255:6420",
        "http://169.254.1.1:6420",
        "http://169.254.255.255:6420",
        "http://[::1]:6420",
        "http://[fc00::1]:6420",
        "http://[fd00::1]:6420",
        "http://[fe80::1]:6420",
        "http://[febf::1]:6420",
    ] {
        let url = validate_endpoint(value).unwrap_or_else(|error| panic!("{value}: {error}"));
        assert_eq!(url.scheme(), "http", "{value}");
    }
}

#[test]
fn rivet_endpoint_accepts_domains_without_resolving_them() {
    // No DNS lookup happens here: the deployment owns the private mapping.
    for value in [
        "http://rivet.internal:6420",
        "http://engine.invalid:6420",
        "http://localhost:6420",
    ] {
        validate_endpoint(value).unwrap_or_else(|error| panic!("{value}: {error}"));
    }
}

#[test]
fn rivet_endpoint_rejects_non_private_literal_addresses() {
    for (value, expected) in [
        ("http://192.0.2.1:6420", "public address"),
        ("http://8.8.8.8:6420", "public address"),
        ("http://172.32.0.1:6420", "public address"),
        ("http://192.169.0.1:6420", "public address"),
        ("http://169.255.0.1:6420", "public address"),
        ("http://0.0.0.0:6420", "unspecified address"),
        ("http://224.0.0.1:6420", "multicast address"),
        ("http://255.255.255.255:6420", "broadcast address"),
        ("http://[::]:6420", "unspecified address"),
        ("http://[2001:db8::1]:6420", "public address"),
        ("http://[ff02::1]:6420", "multicast address"),
        ("http://[fec0::1]:6420", "public address"),
    ] {
        let error = validate_endpoint(value).expect_err(value);
        let message = error.to_string();
        assert!(message.contains(expected), "{value}: {message}");
        // The message names the endpoint and the variable, not just "invalid".
        assert!(message.contains(RIVET_ENDPOINT_VAR), "{value}: {message}");
        assert!(message.contains(value), "{value}: {message}");
    }
}

#[test]
fn rivet_endpoint_accepts_a_written_default_port_and_still_requires_a_port() {
    for value in ["http://host:80", "http://127.0.0.1:80", "http://[::1]:80"] {
        let url = validate_endpoint(value).unwrap_or_else(|error| panic!("{value}: {error}"));
        assert_eq!(url.port_or_known_default(), Some(80), "{value}");
    }

    for value in [
        "http://host",
        "http://127.0.0.1",
        "http://[::1]",
        "http://host/path",
    ] {
        let error = validate_endpoint(value).expect_err(value);
        assert!(
            error.to_string().contains("explicit port"),
            "{value}: {error}"
        );
    }

    let error = validate_endpoint("http://host:80/path").expect_err("path");
    assert!(error.to_string().contains("path must be empty"), "{error}");
}

#[test]
fn rivet_endpoint_keeps_the_plaintext_and_shape_rules() {
    for (value, expected) in [
        ("https://127.0.0.1:6420", "plaintext"),
        ("ws://127.0.0.1:6420", "scheme must be http"),
        ("http://user:pass@127.0.0.1:6420", "embedded credentials"),
        ("http://127.0.0.1:6420/?a=1", "query and fragment"),
        ("http://127.0.0.1:6420/#frag", "query and fragment"),
        ("not-a-url", "expected a URL"),
    ] {
        let error = validate_endpoint(value).expect_err(value);
        assert!(error.to_string().contains(expected), "{value}: {error}");
    }
}

// ── PostgreSQL DSN identity ────────────────────────────────────────────────

#[test]
fn a_postgres_locator_renders_only_its_target() {
    let locator = PostgresLocator::parse(
        "postgresql://alice:secret@db.internal:55432/swarm_state?sslmode=require",
        STORE_LOCATOR_ENV,
    )
    .expect("DSN");
    assert_eq!(locator.target(), "postgres://db.internal:55432/swarm_state");
    assert!(!locator.target().contains("secret"), "{}", locator.target());
    assert!(!format!("{locator:?}").contains("secret"));
    // The default port is spelled out so two spellings of one target compare
    // and log identically.
    let default_port = PostgresLocator::parse(
        "postgres://alice@db.internal/swarm_state",
        STORE_LOCATOR_ENV,
    )
    .expect("DSN");
    assert_eq!(
        default_port.target(),
        "postgres://db.internal:5432/swarm_state"
    );
}

#[test]
fn the_same_database_is_decided_by_host_port_and_path() {
    let base = PostgresLocator::parse(
        "postgresql://alice:secret@127.0.0.1:5432/session",
        STORE_LOCATOR_ENV,
    )
    .expect("DSN");
    for same in [
        "postgres://bob:other@127.0.0.1:5432/session",
        "postgresql://127.0.0.1/session",
        "postgresql://127.0.0.1:5432/session?options=-c%20search_path%3Dswarm",
    ] {
        let other = PostgresLocator::parse(same, STORE_LOCATOR_ENV).expect("DSN");
        assert!(base.same_database(&other), "{same} is the same database");
    }
    for distinct in [
        "postgresql://127.0.0.1:5432/swarm_state",
        "postgresql://127.0.0.1:5433/session",
        "postgresql://db.internal:5432/session",
    ] {
        let other = PostgresLocator::parse(distinct, STORE_LOCATOR_ENV).expect("DSN");
        assert!(
            !base.same_database(&other),
            "{distinct} is a different database"
        );
    }
}

#[test]
fn a_postgres_locator_rejects_non_dsn_shapes() {
    for value in [
        "http://127.0.0.1:9497/db/swarm/main/",
        "libsql://example.test/db",
        "/tmp/swarm.db",
        "postgres:///no-host",
        "postgres://127.0.0.1:5432/session#frag",
    ] {
        let error = PostgresLocator::parse(value, STORE_LOCATOR_ENV).expect_err(value);
        assert!(
            error.to_string().contains(STORE_LOCATOR_ENV),
            "{value}: {error}"
        );
    }
}
