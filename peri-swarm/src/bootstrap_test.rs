//! Configuration and failure-path tests for the S6b process entry.
//!
//! No database is contacted: these tests only prove that the entry parses one
//! environment shape and fails visibly when the remote deployment is missing,
//! instead of degrading to a local store.

use std::collections::HashMap;
use std::time::Duration;

use peri_acp_types::session_store::SessionStoreLocator;

use super::BootstrapError;
#[cfg(feature = "rivet")]
use super::{preflight_external_engine, RivetConfig};
use super::{
    BootstrapConfig, RivetEngineSpawn, DEFAULT_BOOTSTRAP_BIND, DEFAULT_RIVET_ENDPOINT,
    DEFAULT_RIVET_NAMESPACE, DEFAULT_RIVET_POOL, DEFAULT_STORE_ENGINE, MACHINE_ID_ENV,
    RIVET_ENDPOINT_ENV, RIVET_ENGINE_SPAWN_ENV, RIVET_NAMESPACE_ENV, RIVET_POOL_ENV,
    RIVET_TOKEN_ENV, SESSION_STORE_ENV, SETTINGS_JSON_ENV, STATE_STORE_ENV, STORE_ENGINE_ENV,
};
use crate::config::{
    ConfigError, API_KEY_ENV, BIND_ALLOW_NON_LOOPBACK_ENV, BIND_ENV, DEFAULT_SESSION_IDLE_SECS,
    DEFAULT_SSE_HEARTBEAT_MS, DEFAULT_STATS_INTERVAL_SECS, MODEL_ENV,
    SANDBOX_ALLOW_NON_LOOPBACK_ENV, SANDBOX_BASE_URL_ENV, SANDBOX_BEARER_ENV, SANDBOX_TOKEN_ENV,
    SESSION_IDLE_SECS_ENV, SSE_HEARTBEAT_MS_ENV, STATS_INTERVAL_SECS_ENV, WORKSPACE_ROOT_ENV,
};

/// A named variable for the sandbox bearer-token indirection.
const NAMED_TOKEN_ENV: &str = "PERI_TEST_NAMED_TOKEN";
const NAMED_TOKEN_VALUE: &str = "named-secret-value";
const RIVET_TOKEN_ENV_NAME: &str = "PERI_TEST_ENGINE_TOKEN";
const RIVET_TOKEN_VALUE: &str = "engine-secret-value";
/// A private plaintext address: syntactically valid but not loopback.
const EXTERNAL_ENDPOINT: &str = "http://10.20.30.40:6420";
/// The compose-network spelling of the sandbox service: a DNS name on a
/// non-loopback host.
const NON_LOOPBACK_SANDBOX_URL: &str = "http://peri-sandbox:8081";
const MACHINE_ID: &str = "0192f0c4-0000-7000-8000-0000000000aa";
const ROOT_NAME: &str = "peri-swarm-bootstrap-test";
/// Virtual workspace identity, without a shared filesystem fixture.
fn workspace_root() -> String {
    std::env::temp_dir()
        .join(ROOT_NAME)
        .to_string_lossy()
        .into_owned()
}

const SESSION_STORE_VALUE: &str = "postgresql://alice:private-pg-password@127.0.0.1:5432/session";
/// Same instance, **different database**: the supported deployment.
const STATE_STORE_VALUE: &str = "postgresql://alice:private-pg-password@127.0.0.1:5432/swarm_state";
/// Closed loopback port: the bind-order tests must fail on `Bind`, never on a
/// store error, so a reachable developer database cannot mask the ordering.
const UNREACHABLE_SESSION_STORE: &str =
    "postgresql://alice:private-pg-password@127.0.0.1:1/session";
const UNREACHABLE_STATE_STORE: &str =
    "postgresql://alice:private-pg-password@127.0.0.1:1/swarm_state";

fn base_env() -> Vec<(&'static str, String)> {
    vec![
        (API_KEY_ENV, "test-deployment-key".to_owned()),
        (SESSION_STORE_ENV, SESSION_STORE_VALUE.to_owned()),
        (STATE_STORE_ENV, STATE_STORE_VALUE.to_owned()),
        (MACHINE_ID_ENV, MACHINE_ID.to_owned()),
        (WORKSPACE_ROOT_ENV, workspace_root()),
    ]
}

fn parse(overrides: &[(&str, Option<&str>)]) -> Result<BootstrapConfig, ConfigError> {
    parse_for_mode(overrides, false)
}

fn parse_for_mode(
    overrides: &[(&str, Option<&str>)],
    mini: bool,
) -> Result<BootstrapConfig, ConfigError> {
    let mut env: HashMap<String, String> = base_env()
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
    for (name, value) in overrides {
        match value {
            Some(value) => {
                env.insert((*name).to_owned(), (*value).to_owned());
            }
            None => {
                env.remove(*name);
            }
        }
    }
    BootstrapConfig::from_env_map_for_mode(|name| env.get(name).cloned(), mini)
}

fn expect_invalid(result: Result<BootstrapConfig, ConfigError>, variable: &str) -> String {
    match result {
        Err(ConfigError::Invalid {
            variable: found,
            reason,
        }) => {
            assert_eq!(found, variable);
            reason
        }
        other => panic!("expected Invalid({variable}), got {other:?}"),
    }
}

fn expect_missing(result: Result<BootstrapConfig, ConfigError>, variable: &str) {
    match result {
        Err(ConfigError::MissingEnv(found)) => assert_eq!(found, variable),
        other => panic!("expected MissingEnv({variable}), got {other:?}"),
    }
}

#[tokio::test]
async fn disabled_vault_runtime_preserves_the_actor_ordinary_bridge() {
    let config = parse(&[
        (SANDBOX_BASE_URL_ENV, Some("http://127.0.0.1:8081")),
        (SANDBOX_TOKEN_ENV, Some("outer-secret")),
    ])
    .unwrap();
    let (vaults, tls) = super::vaults::runtime_config(&config).await.unwrap();
    assert!(tls.is_none());
    let actor = config.actor_config(
        vaults,
        crate::actor::DeploymentCapabilityProfile::ClusterClosed,
    );
    assert!(actor.sandbox.is_some());
    assert!(format!("{:?}", actor.vaults).contains("bridge: false"));
}

#[test]
fn bootstrap_does_not_let_rivet_use_the_vault_key_variable() {
    let encoded = crate::vaults::test_support::fresh_key_env();
    let result = parse(&[
        ("PERI_SWARM_VAULTS_ENABLED", Some("true")),
        ("PERI_SWARM_VAULT_KEY", Some(encoded.as_str())),
        (RIVET_TOKEN_ENV, Some("PERI_SWARM_VAULT_KEY")),
    ]);
    assert!(matches!(
        result,
        Err(ConfigError::Invalid {
            variable: RIVET_TOKEN_ENV,
            ..
        })
    ));
}

// ── complete configuration ──────────────────────────────────────────────────

#[test]
fn complete_environment_parses_with_bootstrap_defaults() {
    let config = parse(&[]).expect("configuration");
    assert_eq!(config.bind_addr.to_string(), DEFAULT_BOOTSTRAP_BIND);
    assert_eq!(config.store_engine, DEFAULT_STORE_ENGINE);
    assert_eq!(config.machine_id.to_string(), MACHINE_ID);
    let root = workspace_root();
    assert_eq!(config.workspace_root.to_str(), Some(root.as_str()));
    assert!(config.model.is_none());
    assert!(config.settings_json.is_none());
    assert_eq!(config.session_store_locator.as_str(), SESSION_STORE_VALUE);
    assert_eq!(config.state_store_locator.as_str(), STATE_STORE_VALUE);
}

#[test]
fn mini_ignores_rivet_credential_references_from_a_full_deployment() {
    let mut env: HashMap<_, _> = base_env().into_iter().collect();
    env.extend([
        (RIVET_ENDPOINT_ENV, EXTERNAL_ENDPOINT.to_owned()),
        (RIVET_ENGINE_SPAWN_ENV, "never".to_owned()),
        (RIVET_TOKEN_ENV, RIVET_TOKEN_ENV_NAME.to_owned()),
    ]);
    let lookup = |name: &str| env.get(name).cloned();
    let mini = BootstrapConfig::from_env_map_for_mode(lookup, true).expect("mini config");
    assert_eq!(mini.rivet.endpoint_string(), DEFAULT_RIVET_ENDPOINT);
    assert_eq!(mini.session_store_locator.as_str(), SESSION_STORE_VALUE);
    assert_eq!(mini.state_store_locator.as_str(), STATE_STORE_VALUE);

    let reason = expect_invalid(BootstrapConfig::from_env_map(lookup), RIVET_TOKEN_ENV);
    assert_eq!(reason, format!("{RIVET_TOKEN_ENV_NAME} is not set"));
}

#[test]
fn heartbeat_defaults_to_fifteen_seconds_and_reaches_the_gateway_config() {
    let config = parse(&[]).expect("configuration");
    assert_eq!(
        config.sse_heartbeat,
        Duration::from_millis(DEFAULT_SSE_HEARTBEAT_MS)
    );
    // The SSE handler reads this value from `AppState::config`, so the entry
    // must not reset it while building the gateway configuration.
    assert_eq!(config.swarm_config().sse_heartbeat, config.sse_heartbeat);
}

#[test]
fn a_configured_heartbeat_reaches_the_gateway_config() {
    for value in ["1000", "3000"] {
        let config = parse(&[(SSE_HEARTBEAT_MS_ENV, Some(value))]).expect("configuration");
        let expected = Duration::from_millis(value.parse().expect("milliseconds"));
        assert_eq!(config.sse_heartbeat, expected);
        assert_eq!(config.swarm_config().sse_heartbeat, expected);
    }
}

#[test]
fn invalid_heartbeat_fails_the_start() {
    for value in ["0", "abc", "600001"] {
        let reason = expect_invalid(
            parse(&[(SSE_HEARTBEAT_MS_ENV, Some(value))]),
            SSE_HEARTBEAT_MS_ENV,
        );
        assert!(reason.contains("1..=600000"), "{reason}");
    }
}

#[test]
fn session_idle_defaults_to_five_minutes_and_zero_disables_it() {
    let config = parse(&[]).expect("configuration");
    assert_eq!(
        config.session_idle,
        Some(Duration::from_secs(DEFAULT_SESSION_IDLE_SECS))
    );

    let config = parse(&[(SESSION_IDLE_SECS_ENV, Some("0"))]).expect("configuration");
    assert_eq!(config.session_idle, None, "0 disables idle retirement");

    let config = parse(&[(SESSION_IDLE_SECS_ENV, Some("7"))]).expect("configuration");
    assert_eq!(config.session_idle, Some(Duration::from_secs(7)));
}

#[test]
fn stats_interval_defaults_to_one_minute_and_zero_disables_it() {
    let config = parse(&[]).expect("configuration");
    assert_eq!(
        config.stats_interval,
        Some(Duration::from_secs(DEFAULT_STATS_INTERVAL_SECS))
    );

    let config = parse(&[(STATS_INTERVAL_SECS_ENV, Some("0"))]).expect("configuration");
    assert_eq!(config.stats_interval, None, "0 disables periodic snapshots");

    let config = parse(&[(STATS_INTERVAL_SECS_ENV, Some("7"))]).expect("configuration");
    assert_eq!(config.stats_interval, Some(Duration::from_secs(7)));
}

#[test]
fn invalid_stats_interval_fails_the_start() {
    for value in ["abc", "-1", "", "18446744073709551615"] {
        let reason = expect_invalid(
            parse(&[(STATS_INTERVAL_SECS_ENV, Some(value))]),
            STATS_INTERVAL_SECS_ENV,
        );
        assert!(reason.contains("seconds"), "{reason}");
    }
}

#[test]
fn invalid_session_idle_fails_the_start() {
    for value in ["abc", "-1", "", "18446744073709551615"] {
        let reason = expect_invalid(
            parse(&[(SESSION_IDLE_SECS_ENV, Some(value))]),
            SESSION_IDLE_SECS_ENV,
        );
        assert!(reason.contains("seconds"), "{reason}");
    }
}

#[test]
fn state_store_configuration_carries_the_dsn_and_nothing_else() {
    let config = parse(&[]).expect("configuration");
    let state = config.state_store_config();
    assert_eq!(state.locator.as_str(), STATE_STORE_VALUE);
    let rendered = format!("{state:?}");
    assert!(
        !rendered.contains("private-pg-password"),
        "the state store config must not render its DSN: {rendered}"
    );
    assert_eq!(
        state.locator.target(),
        "postgres://127.0.0.1:5432/swarm_state"
    );
}

#[test]
fn optional_model_and_settings_are_carried_verbatim() {
    let settings = r#"{"config":{"model":"stub"}}"#;
    let config = parse(&[
        (MODEL_ENV, Some("stub-model")),
        (SETTINGS_JSON_ENV, Some(settings)),
    ])
    .expect("configuration");
    assert_eq!(config.model.as_deref(), Some("stub-model"));
    assert_eq!(config.settings_json.as_deref(), Some(settings));
}

#[test]
fn a_configured_sandbox_service_carries_the_url_and_outer_token() {
    let config = parse(&[
        (SANDBOX_BASE_URL_ENV, Some("http://127.0.0.1:8081")),
        (SANDBOX_TOKEN_ENV, Some("outer-secret")),
    ])
    .expect("configuration");
    let sandbox = config.sandbox.as_ref().expect("sandbox service");
    assert_eq!(sandbox.base_url.as_str(), "http://127.0.0.1:8081/");
    assert_eq!(sandbox.token.as_deref(), Some("outer-secret"));
    let actor = config.actor_config(
        Default::default(),
        crate::actor::DeploymentCapabilityProfile::ClusterClosed,
    );
    assert!(actor.sandbox.is_some());
    let rendered = format!("{actor:?}");
    assert!(!rendered.contains("outer-secret"), "{rendered}");
    assert!(rendered.contains("<redacted>"), "{rendered}");
}

#[test]
fn a_loopback_sandbox_service_without_a_token_fails_the_start() {
    // The outer Bearer is the only authentication the service verifies, so a
    // configured base URL is never anonymous — loopback included.
    let reason = expect_invalid(
        parse(&[(SANDBOX_BASE_URL_ENV, Some("http://127.0.0.1:8081"))]),
        SANDBOX_TOKEN_ENV,
    );
    assert!(reason.contains(SANDBOX_BASE_URL_ENV), "{reason}");
}

#[test]
fn the_named_token_variable_is_accepted() {
    let config = parse(&[
        (SANDBOX_BASE_URL_ENV, Some("http://127.0.0.1:8082")),
        (SANDBOX_BEARER_ENV, Some(NAMED_TOKEN_ENV)),
        (NAMED_TOKEN_ENV, Some(NAMED_TOKEN_VALUE)),
    ])
    .expect("configuration");
    let sandbox = config.sandbox.as_ref().expect("sandbox service");
    assert_eq!(sandbox.base_url.as_str(), "http://127.0.0.1:8082/");
    assert_eq!(sandbox.token.as_deref(), Some(NAMED_TOKEN_VALUE));
}

#[test]
fn an_unconfigured_bridge_leaves_hosted_requests_to_fail_at_session_creation() {
    let config = parse(&[]).expect("configuration");
    assert!(config.sandbox.is_none());
    assert!(config
        .actor_config(
            Default::default(),
            crate::actor::DeploymentCapabilityProfile::ClusterClosed
        )
        .sandbox
        .is_none());
}

#[test]
fn invalid_sandbox_token_configuration_fails_the_start() {
    let reason = expect_invalid(
        parse(&[(SANDBOX_TOKEN_ENV, Some("outer-secret"))]),
        SANDBOX_TOKEN_ENV,
    );
    assert!(reason.contains(SANDBOX_BASE_URL_ENV), "{reason}");

    let reason = expect_invalid(
        parse(&[
            (SANDBOX_BASE_URL_ENV, Some("http://127.0.0.1:8081")),
            (SANDBOX_TOKEN_ENV, Some("outer secret")),
        ]),
        SANDBOX_TOKEN_ENV,
    );
    assert!(reason.contains("whitespace"), "{reason}");

    let reason = expect_invalid(
        parse(&[
            (SANDBOX_BASE_URL_ENV, Some("http://127.0.0.1:8081")),
            (SANDBOX_TOKEN_ENV, Some("outer-secret")),
            (SANDBOX_BEARER_ENV, Some(NAMED_TOKEN_ENV)),
        ]),
        SANDBOX_TOKEN_ENV,
    );
    assert!(reason.contains(SANDBOX_BEARER_ENV), "{reason}");

    // The named token variable must be set.
    let reason = expect_invalid(
        parse(&[
            (SANDBOX_BASE_URL_ENV, Some("http://127.0.0.1:8081")),
            (SANDBOX_BEARER_ENV, Some("PERI_TEST_MISSING_OUTER_TOKEN")),
        ]),
        SANDBOX_BEARER_ENV,
    );
    assert!(reason.contains("PERI_TEST_MISSING_OUTER_TOKEN"), "{reason}");
}

#[test]
fn a_non_loopback_sandbox_service_requires_the_outer_token() {
    // Without the opt-in the URL itself is rejected, before the token rule.
    let reason = expect_invalid(
        parse(&[(SANDBOX_BASE_URL_ENV, Some(NON_LOOPBACK_SANDBOX_URL))]),
        SANDBOX_BASE_URL_ENV,
    );
    assert!(reason.contains(SANDBOX_ALLOW_NON_LOOPBACK_ENV), "{reason}");

    // An opted-in service without a token would be an unauthenticated sandbox
    // executor: the outer Bearer is the only credential the service verifies.
    let reason = expect_invalid(
        parse(&[
            (SANDBOX_BASE_URL_ENV, Some(NON_LOOPBACK_SANDBOX_URL)),
            (SANDBOX_ALLOW_NON_LOOPBACK_ENV, Some("1")),
        ]),
        SANDBOX_TOKEN_ENV,
    );
    assert!(reason.contains(SANDBOX_BASE_URL_ENV), "{reason}");
    assert!(reason.contains(SANDBOX_TOKEN_ENV), "{reason}");
    assert!(reason.contains(SANDBOX_BEARER_ENV), "{reason}");
}

#[test]
fn an_opted_in_non_loopback_sandbox_service_carries_the_token_without_rendering_it() {
    for token_overrides in [
        vec![(SANDBOX_TOKEN_ENV, Some("outer-secret"))],
        vec![
            (SANDBOX_BEARER_ENV, Some(NAMED_TOKEN_ENV)),
            (NAMED_TOKEN_ENV, Some(NAMED_TOKEN_VALUE)),
        ],
    ] {
        let mut overrides = vec![
            (SANDBOX_BASE_URL_ENV, Some(NON_LOOPBACK_SANDBOX_URL)),
            (SANDBOX_ALLOW_NON_LOOPBACK_ENV, Some("1")),
        ];
        overrides.extend(token_overrides);

        let config = parse(&overrides).expect("opted-in service");
        let sandbox = config.sandbox.as_ref().expect("sandbox service");
        assert_eq!(
            sandbox.base_url.as_str(),
            format!("{NON_LOOPBACK_SANDBOX_URL}/")
        );
        assert!(sandbox.token.is_some());
        let rendered = format!("{sandbox:?} {config:?}");
        assert!(!rendered.contains("outer-secret"), "{rendered}");
        assert!(!rendered.contains(NAMED_TOKEN_VALUE), "{rendered}");
    }
}

#[test]
fn actor_configuration_carries_the_remote_deployment() {
    let config = parse(&[]).expect("configuration");
    let actor = config.actor_config(
        Default::default(),
        crate::actor::DeploymentCapabilityProfile::ClusterClosed,
    );
    assert!(actor.session_store_path.is_none());
    let deployment = actor.session_store.expect("remote deployment");
    assert_eq!(deployment.engine_name(), Some(DEFAULT_STORE_ENGINE));
    assert_eq!(deployment.credential_env_name(), None);
    assert!(!format!("{deployment:?} {config:?}").contains("private-pg-password"));
    match deployment.locator() {
        SessionStoreLocator::Locator(raw) => {
            assert_eq!(raw, SESSION_STORE_VALUE);
        }
        other => panic!("expected a remote locator, got {other:?}"),
    }
    assert_eq!(
        actor.machine_id.map(|id| id.to_string()),
        Some(MACHINE_ID.to_owned())
    );
    let root = workspace_root();
    assert_eq!(
        actor.workspace_root.as_deref().and_then(|p| p.to_str()),
        Some(root.as_str())
    );
}

#[test]
fn debug_output_never_renders_the_api_key_or_a_dsn_credential() {
    let config = parse(&[(SETTINGS_JSON_ENV, Some(r#"{"apiKey":"provider-secret"}"#))])
        .expect("configuration");
    let rendered = format!("{config:?}");
    assert!(!rendered.contains("provider-secret"));
    assert!(!rendered.contains("deployment-key"), "{rendered}");
    assert!(!rendered.contains("private-pg-password"), "{rendered}");
    assert!(rendered.contains(MACHINE_ID), "{rendered}");
}

// ── missing remote configuration fails the start ───────────────────────────

#[test]
fn missing_api_key_fails_the_start() {
    expect_missing(parse(&[(API_KEY_ENV, None)]), API_KEY_ENV);
}

#[test]
fn missing_session_store_fails_the_start() {
    expect_missing(parse(&[(SESSION_STORE_ENV, None)]), SESSION_STORE_ENV);
}

#[test]
fn missing_state_store_fails_the_start() {
    expect_missing(parse(&[(STATE_STORE_ENV, None)]), STATE_STORE_ENV);
}

#[test]
fn one_remote_store_alone_is_not_enough() {
    // Only the state store: the session store is still required.
    expect_missing(parse(&[(SESSION_STORE_ENV, None)]), SESSION_STORE_ENV);
    // Only the session store: the state store is still required.
    expect_missing(parse(&[(STATE_STORE_ENV, None)]), STATE_STORE_ENV);
}

#[test]
fn missing_machine_id_fails_the_start() {
    expect_missing(parse(&[(MACHINE_ID_ENV, None)]), MACHINE_ID_ENV);
}

#[test]
fn missing_workspace_root_fails_the_start() {
    expect_missing(parse(&[(WORKSPACE_ROOT_ENV, None)]), WORKSPACE_ROOT_ENV);
}

#[test]
fn the_removed_store_token_variable_is_ignored() {
    // A deployment that still exports the Loom-era variable must keep starting:
    // the variable is simply not read any more (rollback convenience).
    let config = parse(&[("PERI_SWARM_STORE_TOKEN_ENV", Some("ignored"))])
        .expect("an unknown variable is not an error");
    assert_eq!(config.state_store_locator.as_str(), STATE_STORE_VALUE);
}

// ── shape validation ───────────────────────────────────────────────────────

#[test]
fn local_store_locators_are_rejected() {
    expect_invalid(
        parse(&[(SESSION_STORE_ENV, Some("/tmp/threads.db"))]),
        SESSION_STORE_ENV,
    );
    expect_invalid(
        parse(&[(SESSION_STORE_ENV, Some("libsql://example.test/db"))]),
        SESSION_STORE_ENV,
    );
}

#[test]
fn http_session_store_is_rejected() {
    expect_invalid(
        parse(&[(
            SESSION_STORE_ENV,
            Some("http://user:pass@127.0.0.1:8342/db/main/main/dev/"),
        )]),
        SESSION_STORE_ENV,
    );
}

#[test]
fn state_store_requires_a_postgres_dsn() {
    expect_invalid(
        parse(&[(STATE_STORE_ENV, Some("/tmp/swarm.db"))]),
        STATE_STORE_ENV,
    );
    let reason = expect_invalid(
        parse(&[(STATE_STORE_ENV, Some("libsql://example.test/db"))]),
        STATE_STORE_ENV,
    );
    assert!(reason.contains("no longer supported"), "{reason}");
    let reason = expect_invalid(
        parse(&[(
            STATE_STORE_ENV,
            Some("http://127.0.0.1:9497/db/swarm/main/"),
        )]),
        STATE_STORE_ENV,
    );
    assert!(reason.contains("no longer supported"), "{reason}");
}

#[test]
fn state_store_rejects_the_postgres_session_database() {
    let reason = expect_invalid(
        parse(&[(STATE_STORE_ENV, Some(SESSION_STORE_VALUE))]),
        STATE_STORE_ENV,
    );
    assert!(reason.contains("dedicated PostgreSQL database"), "{reason}");
    assert!(
        reason.contains("postgres://127.0.0.1:5432/session"),
        "the error names the shared database: {reason}"
    );
    assert!(
        !reason.contains("private-pg-password"),
        "the error must not echo the DSN: {reason}"
    );

    // Credentials and query parameters do not make it a different database.
    for same in [
        "postgres://bob:other@127.0.0.1:5432/session",
        "postgresql://alice@127.0.0.1/session",
        "postgresql://alice@127.0.0.1:5432/session?sslmode=require",
    ] {
        expect_invalid(parse(&[(STATE_STORE_ENV, Some(same))]), STATE_STORE_ENV);
    }
}

#[test]
fn a_second_database_on_the_same_instance_is_accepted() {
    for distinct in [
        "postgres://127.0.0.1:5432/swarm_state",
        "postgresql://127.0.0.1/session_2",
        "postgresql://db.internal:5432/session",
        "postgresql://127.0.0.1:55432/session",
    ] {
        let config = parse(&[(STATE_STORE_ENV, Some(distinct))]).expect("distinct database");
        assert_eq!(config.state_store_locator.as_str(), distinct);
    }
}

#[test]
fn non_uuid_machine_id_is_rejected() {
    expect_invalid(
        parse(&[(MACHINE_ID_ENV, Some("machine-1"))]),
        MACHINE_ID_ENV,
    );
}

#[test]
fn relative_or_unnormalized_workspace_root_is_rejected() {
    expect_invalid(
        parse(&[(WORKSPACE_ROOT_ENV, Some("relative/path"))]),
        WORKSPACE_ROOT_ENV,
    );
    let unnormalized = format!("{}/../peri", workspace_root());
    expect_invalid(
        parse(&[(WORKSPACE_ROOT_ENV, Some(unnormalized.as_str()))]),
        WORKSPACE_ROOT_ENV,
    );
}

#[test]
fn non_loopback_bind_is_rejected() {
    let reason = expect_invalid(parse(&[(BIND_ENV, Some("0.0.0.0:8080"))]), BIND_ENV);
    assert!(reason.contains("loopback"), "{reason}");
    assert!(reason.contains(BIND_ALLOW_NON_LOOPBACK_ENV), "{reason}");
    expect_invalid(parse(&[(BIND_ENV, Some("not-an-address"))]), BIND_ENV);
}

#[test]
fn the_bind_opt_in_allows_a_non_loopback_address_and_rejects_other_values() {
    let config = parse(&[
        (BIND_ENV, Some("0.0.0.0:8080")),
        (BIND_ALLOW_NON_LOOPBACK_ENV, Some("1")),
    ])
    .expect("opted-in bind");
    assert_eq!(config.bind_addr.to_string(), "0.0.0.0:8080");
    // The gateway config receives the same accepted address.
    assert_eq!(config.swarm_config().bind_addr, config.bind_addr);

    // An explicit off value keeps the loopback rule.
    let reason = expect_invalid(
        parse(&[
            (BIND_ENV, Some("0.0.0.0:8080")),
            (BIND_ALLOW_NON_LOOPBACK_ENV, Some("off")),
        ]),
        BIND_ENV,
    );
    assert!(reason.contains("loopback"), "{reason}");

    let reason = expect_invalid(
        parse(&[(BIND_ALLOW_NON_LOOPBACK_ENV, Some("maybe"))]),
        BIND_ALLOW_NON_LOOPBACK_ENV,
    );
    assert!(reason.contains("1/true/yes/on"), "{reason}");
}

// ── rivet engine configuration (M1) ────────────────────────────────────────

#[test]
fn the_default_engine_configuration_matches_the_former_constants() {
    let config = parse(&[]).expect("configuration");
    let rivet = &config.rivet;
    // The client-facing spelling has no trailing slash: byte-identical to the
    // constant the process used before M1.
    assert_eq!(rivet.endpoint_string(), DEFAULT_RIVET_ENDPOINT);
    assert_eq!(rivet.endpoint_string(), "http://127.0.0.1:6420");
    assert_eq!(rivet.endpoint.as_str(), "http://127.0.0.1:6420/");
    assert_eq!(rivet.token_env, None);
    assert_eq!(rivet.namespace, DEFAULT_RIVET_NAMESPACE);
    assert_eq!(rivet.pool, DEFAULT_RIVET_POOL);
    assert_eq!(rivet.engine_spawn, RivetEngineSpawn::Always);
    assert_eq!(rivet.engine_spawn.as_str(), "always");
}

#[test]
fn a_loopback_endpoint_may_be_overridden_and_never_needs_no_token() {
    // Replica B in the M1 topology: attach to an engine someone else started.
    let config = parse(&[
        (RIVET_ENDPOINT_ENV, Some("http://localhost:7420/")),
        (RIVET_ENGINE_SPAWN_ENV, Some("never")),
    ])
    .expect("loopback external engine");
    assert_eq!(config.rivet.endpoint_string(), "http://localhost:7420");
    assert_eq!(config.rivet.engine_spawn, RivetEngineSpawn::Never);
    assert_eq!(config.rivet.token_env, None);

    let auto = parse(&[(RIVET_ENGINE_SPAWN_ENV, Some("AUTO"))]).expect("auto on loopback");
    assert_eq!(auto.rivet.engine_spawn, RivetEngineSpawn::Auto);
    assert_eq!(auto.rivet.engine_spawn.as_str(), "auto");
}

#[test]
fn an_unknown_spawn_mode_is_rejected() {
    let reason = expect_invalid(
        parse(&[(RIVET_ENGINE_SPAWN_ENV, Some("sometimes"))]),
        RIVET_ENGINE_SPAWN_ENV,
    );
    assert!(reason.contains("always, auto or never"), "{reason}");
}

#[test]
fn https_engine_endpoints_are_rejected_until_tls_is_designed() {
    let reason = expect_invalid(
        parse(&[(RIVET_ENDPOINT_ENV, Some("https://engine.internal:6420"))]),
        RIVET_ENDPOINT_ENV,
    );
    assert!(reason.contains("plaintext"), "{reason}");
    assert!(reason.contains("TLS"), "{reason}");
}

#[test]
fn a_public_or_unspecified_literal_endpoint_is_rejected() {
    // The engine token must never leave for a public address; this is the
    // environment-level check of the rule owned by `config::validate_rivet_endpoint`.
    for (value, expected) in [
        ("http://192.0.2.1:6420", "public address"),
        ("http://8.8.8.8:6420", "public address"),
        ("http://0.0.0.0:6420", "unspecified address"),
        ("http://[::]:6420", "unspecified address"),
        ("http://[2001:db8::1]:6420", "public address"),
    ] {
        let reason = expect_invalid(
            parse(&[(RIVET_ENDPOINT_ENV, Some(value))]),
            RIVET_ENDPOINT_ENV,
        );
        assert!(reason.contains(expected), "{value}: {reason}");
        assert!(reason.contains(value), "{value}: {reason}");
    }
}

#[test]
fn engine_endpoint_shape_is_validated() {
    for (value, expected) in [
        ("ws://127.0.0.1:6420", "http"),
        ("http://127.0.0.1:6420/path", "path"),
        ("http://127.0.0.1:6420/?a=1", "query and fragment"),
        ("http://127.0.0.1:6420/#frag", "query and fragment"),
        ("http://user:pass@127.0.0.1:6420", "embedded credentials"),
        ("http://127.0.0.1", "explicit port"),
        ("not-a-url", "URL"),
    ] {
        let reason = expect_invalid(
            parse(&[(RIVET_ENDPOINT_ENV, Some(value))]),
            RIVET_ENDPOINT_ENV,
        );
        assert!(reason.contains(expected), "{value}: {reason}");
    }
}

#[test]
fn a_non_loopback_endpoint_requires_never_and_a_token_variable() {
    // Default spawn (`always`) with a remote address is a contradiction: the
    // local engine would never be the one answering.
    let reason = expect_invalid(
        parse(&[(RIVET_ENDPOINT_ENV, Some(EXTERNAL_ENDPOINT))]),
        RIVET_ENGINE_SPAWN_ENV,
    );
    assert!(reason.contains("never"), "{reason}");
    assert!(reason.contains(EXTERNAL_ENDPOINT), "{reason}");

    expect_invalid(
        parse(&[
            (RIVET_ENDPOINT_ENV, Some(EXTERNAL_ENDPOINT)),
            (RIVET_ENGINE_SPAWN_ENV, Some("auto")),
        ]),
        RIVET_ENGINE_SPAWN_ENV,
    );

    // `never` alone is not enough: the engine token must come from somewhere.
    let reason = expect_invalid(
        parse(&[
            (RIVET_ENDPOINT_ENV, Some(EXTERNAL_ENDPOINT)),
            (RIVET_ENGINE_SPAWN_ENV, Some("never")),
        ]),
        RIVET_TOKEN_ENV,
    );
    assert!(reason.contains(EXTERNAL_ENDPOINT), "{reason}");
}

#[test]
fn an_external_engine_configuration_keeps_only_the_token_variable_name() {
    let config = parse(&[
        (RIVET_ENDPOINT_ENV, Some(EXTERNAL_ENDPOINT)),
        (RIVET_ENGINE_SPAWN_ENV, Some("never")),
        (RIVET_TOKEN_ENV, Some(RIVET_TOKEN_ENV_NAME)),
        (RIVET_TOKEN_ENV_NAME, Some(RIVET_TOKEN_VALUE)),
        (RIVET_NAMESPACE_ENV, Some("prod-eu")),
        (RIVET_POOL_ENV, Some("swarm-prod")),
    ])
    .expect("external engine");
    assert_eq!(config.rivet.endpoint_string(), EXTERNAL_ENDPOINT);
    assert_eq!(
        config.rivet.token_env.as_deref(),
        Some(RIVET_TOKEN_ENV_NAME)
    );
    assert_eq!(config.rivet.namespace, "prod-eu");
    assert_eq!(config.rivet.pool, "swarm-prod");
    assert_eq!(config.rivet.engine_spawn, RivetEngineSpawn::Never);

    let rendered = format!("{config:?}");
    assert!(!rendered.contains(RIVET_TOKEN_VALUE), "{rendered}");
    assert!(rendered.contains(RIVET_TOKEN_ENV_NAME), "{rendered}");
    let rivet = format!("{:?}", config.rivet);
    assert!(!rivet.contains(RIVET_TOKEN_VALUE), "{rivet}");
}

#[test]
fn token_variable_name_and_lookup_failures_are_reported() {
    // A token value in the name slot.
    let reason = expect_invalid(
        parse(&[(RIVET_TOKEN_ENV, Some("eng-secret-literal"))]),
        RIVET_TOKEN_ENV,
    );
    assert!(reason.contains("variable name"), "{reason}");

    // The named variable must exist and be non-empty.
    let reason = expect_invalid(
        parse(&[(RIVET_TOKEN_ENV, Some("PERI_TEST_MISSING_ENGINE_TOKEN"))]),
        RIVET_TOKEN_ENV,
    );
    assert!(
        reason.contains("PERI_TEST_MISSING_ENGINE_TOKEN"),
        "{reason}"
    );
    let reason = expect_invalid(
        parse(&[
            (RIVET_TOKEN_ENV, Some(RIVET_TOKEN_ENV_NAME)),
            (RIVET_TOKEN_ENV_NAME, Some("  ")),
        ]),
        RIVET_TOKEN_ENV,
    );
    assert!(reason.contains("empty"), "{reason}");
}

#[test]
fn namespace_and_pool_are_validated_as_deployment_identity() {
    for (variable, value) in [
        (RIVET_NAMESPACE_ENV, ""),
        (RIVET_NAMESPACE_ENV, "  "),
        (RIVET_NAMESPACE_ENV, "prod eu"),
    ] {
        let reason = expect_invalid(parse(&[(variable, Some(value))]), variable);
        assert!(
            reason.contains("empty") || reason.contains("whitespace"),
            "{value:?}: {reason}"
        );
    }
    let too_long = "x".repeat(129);
    let reason = expect_invalid(
        parse(&[(RIVET_POOL_ENV, Some(too_long.as_str()))]),
        RIVET_POOL_ENV,
    );
    assert!(reason.contains("128"), "{reason}");

    let config = parse(&[
        (RIVET_NAMESPACE_ENV, Some("prod-eu")),
        (RIVET_POOL_ENV, Some("swarm-prod")),
    ])
    .expect("identity");
    assert_eq!(config.rivet.namespace, "prod-eu");
    assert_eq!(config.rivet.pool, "swarm-prod");
}

#[cfg(feature = "rivet")]
fn rivet_for(endpoint: &str, spawn: RivetEngineSpawn) -> RivetConfig {
    RivetConfig {
        endpoint: url::Url::parse(endpoint).expect("endpoint"),
        token_env: None,
        namespace: "default".to_owned(),
        pool: "peri-swarm".to_owned(),
        engine_spawn: spawn,
    }
}

#[cfg(feature = "rivet")]
#[tokio::test]
async fn an_unreachable_external_engine_fails_before_any_store_is_opened() {
    // Reserve a loopback port and release it: nothing listens on it afterwards.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("probe port");
    let port = listener.local_addr().expect("probe addr").port();
    drop(listener);

    let rivet = rivet_for(&format!("http://127.0.0.1:{port}"), RivetEngineSpawn::Never);
    match preflight_external_engine(&rivet).await {
        Err(BootstrapError::RivetUnreachable { endpoint, reason }) => {
            assert_eq!(endpoint, format!("http://127.0.0.1:{port}"));
            assert!(reason.contains("local engine"), "{reason}");
            assert!(reason.contains(RIVET_ENGINE_SPAWN_ENV), "{reason}");
        }
        other => panic!("expected RivetUnreachable, got {other:?}"),
    }
}

#[cfg(feature = "rivet")]
#[tokio::test]
async fn a_reachable_external_engine_passes_the_probe_and_local_modes_skip_it() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let port = listener.local_addr().expect("addr").port();
    let rivet = rivet_for(&format!("http://127.0.0.1:{port}"), RivetEngineSpawn::Never);
    preflight_external_engine(&rivet)
        .await
        .expect("the listener is reachable");
    drop(listener);

    // `always`/`auto` never probe: the local engine may not exist yet.
    let local = rivet_for(
        &format!("http://127.0.0.1:{port}"),
        RivetEngineSpawn::Always,
    );
    preflight_external_engine(&local)
        .await
        .expect("local modes do not probe");
}

#[cfg(feature = "rivet")]
#[tokio::test]
async fn a_bind_conflict_fails_before_any_store_is_opened() {
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("occupied port");
    let addr = occupied.local_addr().expect("occupied addr");
    let bind = addr.to_string();
    let config = parse(&[
        (BIND_ENV, Some(bind.as_str())),
        (SESSION_STORE_ENV, Some(UNREACHABLE_SESSION_STORE)),
        (STATE_STORE_ENV, Some(UNREACHABLE_STATE_STORE)),
    ])
    .expect("config");

    let error = super::run(config)
        .await
        .expect_err("the address is claimed");
    match error {
        BootstrapError::Bind { addr: reported, .. } => assert_eq!(reported, addr),
        other => panic!("expected Bind before any store, got {other:?}"),
    }

    drop(occupied);
    tokio::net::TcpListener::bind(addr)
        .await
        .expect("the failed start releases the address");
}

#[tokio::test]
async fn mini_reports_a_bind_conflict_before_any_store_is_opened() {
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("occupied port");
    let addr = occupied.local_addr().expect("occupied addr");
    let bind = addr.to_string();
    let config = parse_for_mode(
        &[
            (BIND_ENV, Some(bind.as_str())),
            (SESSION_STORE_ENV, Some(UNREACHABLE_SESSION_STORE)),
            (STATE_STORE_ENV, Some(UNREACHABLE_STATE_STORE)),
        ],
        true,
    )
    .expect("config");

    let error = super::run_mini(config)
        .await
        .expect_err("the address is claimed");
    match error {
        BootstrapError::Bind { addr: reported, .. } => assert_eq!(reported, addr),
        other => panic!("expected Bind before any store, got {other:?}"),
    }

    drop(occupied);
    tokio::net::TcpListener::bind(addr)
        .await
        .expect("the failed start releases the address");
}

#[test]
fn malformed_settings_json_is_rejected() {
    expect_invalid(
        parse(&[(SETTINGS_JSON_ENV, Some("{oops"))]),
        SETTINGS_JSON_ENV,
    );
}

#[test]
fn empty_engine_name_is_rejected() {
    expect_invalid(parse(&[(STORE_ENGINE_ENV, Some(" "))]), STORE_ENGINE_ENV);
}
