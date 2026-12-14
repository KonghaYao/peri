use std::path::PathBuf;

use axum::routing::get;
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;

use super::*;
#[cfg(feature = "rivet")]
use crate::bootstrap::RIVET_ENDPOINT_ENV;
use crate::bootstrap::{MACHINE_ID_ENV, SESSION_STORE_ENV, SETTINGS_JSON_ENV, STATE_STORE_ENV};
use crate::config::{
    API_KEY_ENV, SANDBOX_BASE_URL_ENV, SANDBOX_TOKEN_ENV, SETTINGS_PATH_ENV, WORKSPACE_ROOT_ENV,
};

const API_CANARY: &str = "canary-api-key-7c1f";
const DB_PASSWORD_CANARY: &str = "canary-db-password-93d2";
const SANDBOX_TOKEN_CANARY: &str = "canary-sandbox-token-41a7";
const VAULT_KEY_CANARY: &str = "canary-vault-key-5b0e";
const SESSION_ID_CANARY: &str = "01a25d47-8abf-7583-bce9-67bef7593d50";
const SETTINGS_KEY_CANARY: &str = "canary-settings-provider-key-2f87";
const MACHINE_ID: &str = "0192f0c4-0000-7000-8000-00000000bb02";
const VAULTS_ENABLED: &str = "PERI_SWARM_VAULTS_ENABLED";
const VAULT_KEY: &str = "PERI_SWARM_VAULT_KEY";
const VAULT_KEY_ENV: &str = "PERI_SWARM_VAULT_KEY_ENV";
const VAULT_TLS_CERT: &str = "PERI_SWARM_VAULT_TLS_CERT_FILE";
const OTEL_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

fn base_pairs() -> Vec<(String, String)> {
    let root = std::env::temp_dir().join("peri-check-config-workspace");
    vec![
        (API_KEY_ENV.to_owned(), API_CANARY.to_owned()),
        (
            SESSION_STORE_ENV.to_owned(),
            format!("postgres://user:{DB_PASSWORD_CANARY}@127.0.0.1:5432/peri_session"),
        ),
        (
            STATE_STORE_ENV.to_owned(),
            format!("postgres://user:{DB_PASSWORD_CANARY}@127.0.0.1:5432/peri_state"),
        ),
        (MACHINE_ID_ENV.to_owned(), MACHINE_ID.to_owned()),
        (WORKSPACE_ROOT_ENV.to_owned(), root.display().to_string()),
        (
            SETTINGS_JSON_ENV.to_owned(),
            format!(
                "{{\"config\":{{\"profiles\":{{\"sonnet\":{{\"provider\":\"local\",\"model\":\"stub\"}}}},\"providers\":[{{\"id\":\"local\",\"apiKey\":\"{SETTINGS_KEY_CANARY}\"}}]}}}}"
            ),
        ),
    ]
}

fn set(pairs: &mut Vec<(String, String)>, name: &str, value: impl Into<String>) {
    let value = value.into();
    if let Some(existing) = pairs.iter_mut().find(|(key, _)| key == name) {
        existing.1 = value;
    } else {
        pairs.push((name.to_owned(), value));
    }
}

fn remove(pairs: &mut Vec<(String, String)>, name: &str) {
    pairs.retain(|(key, _)| key != name);
}

fn mini(probe: bool) -> CheckOptions {
    CheckOptions {
        mode: CheckMode::Mini,
        probe,
        compare: None,
    }
}

async fn run(pairs: &[(String, String)], options: CheckOptions) -> CheckOutcome {
    run_with_env(options, &CheckEnv::from_pairs(pairs.to_vec())).await
}

fn status(report: &CheckReport, id: &str) -> CheckStatus {
    report
        .check(id)
        .unwrap_or_else(|| panic!("missing check {id}"))
        .status
}

fn assert_no_canary(text: &str) {
    for canary in [
        API_CANARY,
        DB_PASSWORD_CANARY,
        SANDBOX_TOKEN_CANARY,
        VAULT_KEY_CANARY,
        SETTINGS_KEY_CANARY,
        SESSION_ID_CANARY,
        MACHINE_ID,
    ] {
        assert!(!text.contains(canary), "report leaked {canary}");
    }
}

fn full_text(outcome: &CheckOutcome) -> String {
    let mut text = render_text(&outcome.report);
    text.push_str(&render_json(&outcome.report));
    if let Some(comparison) = &outcome.comparison {
        text.push_str(&render_comparison_text(comparison));
    }
    if let Some(error) = &outcome.comparison_error {
        text.push_str(error);
    }
    text
}

#[tokio::test]
async fn the_default_report_is_structural_without_touching_databases() {
    let pairs = base_pairs();
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.report.build.requested_mode, CheckMode::Mini);
    assert_eq!(status(&outcome.report, "config.api_key"), CheckStatus::Ok);
    assert_eq!(
        status(&outcome.report, "config.state_store"),
        CheckStatus::Ok
    );
    assert_eq!(
        status(&outcome.report, "config.sandbox_url"),
        CheckStatus::Skipped
    );
    assert_eq!(
        status(&outcome.report, "config.model_settings"),
        CheckStatus::Ok
    );
    assert!(outcome.report.capabilities.model);
    assert!(!outcome
        .report
        .checks
        .iter()
        .any(|check| check.id.starts_with("probe.")));
    let unverified: Vec<_> = outcome
        .report
        .unverified
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert!(unverified.contains(&"probe.state_store"));
    assert!(unverified.contains(&"probe.session_store"));
    assert_no_canary(&full_text(&outcome));
}

#[tokio::test]
async fn a_missing_api_key_is_located_without_echoing_any_value() {
    let mut pairs = base_pairs();
    remove(&mut pairs, API_KEY_ENV);
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(outcome.report.checks.len(), 1);
    let check = &outcome.report.checks[0];
    assert_eq!(check.id, CONFIG_PARSE_ID);
    assert_eq!(check.status, CheckStatus::Invalid);
    assert_eq!(check.source, API_KEY_ENV);
    assert_eq!(check.detail, "missing required environment variable");
    assert_no_canary(&full_text(&outcome));
}

#[tokio::test]
async fn two_databases_that_are_the_same_are_invalid() {
    let mut pairs = base_pairs();
    set(
        &mut pairs,
        STATE_STORE_ENV,
        format!("postgres://other:{DB_PASSWORD_CANARY}@127.0.0.1:5432/peri_session"),
    );
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    let check = &outcome.report.checks[0];
    assert_eq!(check.id, CONFIG_PARSE_ID);
    assert_eq!(check.source, STATE_STORE_ENV);
    assert!(check
        .detail
        .contains("must not resolve to the same database"));
    assert_no_canary(&full_text(&outcome));
}

#[tokio::test]
async fn an_invalid_dsn_reports_a_fixed_reason_without_the_input() {
    let mut pairs = base_pairs();
    set(&mut pairs, SESSION_STORE_ENV, "not-a-dsn-canary");
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    let check = &outcome.report.checks[0];
    assert_eq!(check.source, SESSION_STORE_ENV);
    assert_eq!(check.detail, "expected a postgres:// or postgresql:// DSN");
    assert!(!full_text(&outcome).contains("not-a-dsn-canary"));
}

#[tokio::test]
async fn sandbox_url_and_token_are_checked_as_a_pair() {
    let mut without_token = base_pairs();
    set(
        &mut without_token,
        SANDBOX_BASE_URL_ENV,
        "http://127.0.0.1:8081",
    );
    let outcome = run(&without_token, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(outcome.report.checks[0].source, SANDBOX_TOKEN_ENV);
    assert!(outcome.report.checks[0]
        .detail
        .contains(SANDBOX_BASE_URL_ENV));

    let mut without_url = base_pairs();
    set(&mut without_url, SANDBOX_TOKEN_ENV, SANDBOX_TOKEN_CANARY);
    let outcome = run(&without_url, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(outcome.report.checks[0].source, SANDBOX_TOKEN_ENV);
    assert!(outcome.report.checks[0]
        .detail
        .contains(SANDBOX_BASE_URL_ENV));
    assert_no_canary(&full_text(&outcome));
}

#[tokio::test]
async fn vault_key_errors_name_the_selector_and_never_the_value() {
    let mut missing = base_pairs();
    set(&mut missing, VAULTS_ENABLED, "true");
    let outcome = run(&missing, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(outcome.report.checks[0].source, VAULT_KEY_ENV);

    let mut invalid = base_pairs();
    set(&mut invalid, VAULTS_ENABLED, "true");
    set(&mut invalid, VAULT_KEY, VAULT_KEY_CANARY);
    let outcome = run(&invalid, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(outcome.report.checks[0].source, VAULT_KEY_ENV);
    assert_no_canary(&full_text(&outcome));
}

#[tokio::test]
async fn vault_tls_is_checked_from_the_same_pem_rules_as_serve() {
    let mut pairs = base_pairs();
    set(&mut pairs, VAULTS_ENABLED, "true");
    let key = URL_SAFE_NO_PAD.encode([7_u8; 32]);
    set(&mut pairs, VAULT_KEY, key.as_str());
    set(&mut pairs, SANDBOX_BASE_URL_ENV, "http://127.0.0.1:8081");
    set(&mut pairs, SANDBOX_TOKEN_ENV, SANDBOX_TOKEN_CANARY);
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    let tls = outcome.report.check("config.vault_tls").expect("tls check");
    assert_eq!(tls.status, CheckStatus::Invalid);
    assert_eq!(tls.source, VAULT_TLS_CERT);
    assert!(!full_text(&outcome).contains(&key));
    assert_no_canary(&full_text(&outcome));
}

#[cfg(feature = "rivet")]
#[tokio::test]
async fn mini_never_parses_or_probes_the_engine() {
    let mut pairs = base_pairs();
    set(&mut pairs, RIVET_ENDPOINT_ENV, "http://10.1.2.3:6420");
    set(&mut pairs, "PERI_SWARM_RIVET_ENGINE_SPAWN", "always");
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        status(&outcome.report, "config.rivet_endpoint"),
        CheckStatus::Skipped
    );
}

#[cfg(feature = "rivet")]
#[tokio::test]
async fn cluster_engine_contracts_point_at_the_offending_variable() {
    let cluster = CheckOptions {
        mode: CheckMode::Cluster,
        probe: false,
        compare: None,
    };

    let mut spawn = base_pairs();
    set(&mut spawn, RIVET_ENDPOINT_ENV, "http://10.1.2.3:6420");
    set(&mut spawn, "PERI_SWARM_RIVET_ENGINE_SPAWN", "always");
    let outcome = run(&spawn, cluster.clone()).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.report.checks[0].source,
        "PERI_SWARM_RIVET_ENGINE_SPAWN"
    );

    let mut token = base_pairs();
    set(&mut token, RIVET_ENDPOINT_ENV, "http://10.1.2.3:6420");
    set(&mut token, "PERI_SWARM_RIVET_ENGINE_SPAWN", "never");
    let outcome = run(&token, cluster.clone()).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.report.checks[0].source,
        "PERI_SWARM_RIVET_TOKEN_ENV"
    );

    let mut userinfo = base_pairs();
    set(
        &mut userinfo,
        RIVET_ENDPOINT_ENV,
        format!("http://user:{DB_PASSWORD_CANARY}@10.1.2.3:6420"),
    );
    set(&mut userinfo, "PERI_SWARM_RIVET_ENGINE_SPAWN", "never");
    let outcome = run(&userinfo, cluster).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(outcome.report.checks[0].source, RIVET_ENDPOINT_ENV);
    assert_no_canary(&full_text(&outcome));
}

#[cfg(not(feature = "rivet"))]
#[tokio::test]
async fn cluster_without_the_rivet_feature_is_a_build_error() {
    let outcome = run(
        &base_pairs(),
        CheckOptions {
            mode: CheckMode::Cluster,
            probe: false,
            compare: None,
        },
    )
    .await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        status(&outcome.report, "build.rivet_feature"),
        CheckStatus::Invalid
    );
    assert!(outcome.report.checks[0].detail.contains("`rivet` feature"));
}

#[cfg(feature = "telemetry")]
#[tokio::test]
async fn an_invalid_otlp_endpoint_is_invalid_without_rendering_it() {
    let mut pairs = base_pairs();
    set(&mut pairs, OTEL_ENDPOINT, "ftp://collector:4318");
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    let check = outcome
        .report
        .check("config.telemetry_endpoint")
        .expect("telemetry check");
    assert_eq!(check.status, CheckStatus::Invalid);
    assert_eq!(check.source, OTEL_ENDPOINT);
    assert!(!full_text(&outcome).contains("ftp://collector"));
}

#[cfg(not(feature = "telemetry"))]
#[tokio::test]
async fn requesting_otlp_without_the_feature_names_the_build_check() {
    let mut pairs = base_pairs();
    set(&mut pairs, OTEL_ENDPOINT, "http://collector:4318");
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    let check = outcome
        .report
        .check("build.telemetry_feature")
        .expect("build check");
    assert_eq!(check.status, CheckStatus::Invalid);
    assert_eq!(check.source, OTEL_ENDPOINT);
    assert!(check.detail.contains("`telemetry` feature"));
}

#[tokio::test]
async fn json_keys_have_a_fixed_order_and_no_canary() {
    let outcome = run(&base_pairs(), mini(false)).await;
    let json = render_json(&outcome.report);
    let keys = [
        "\"report_version\"",
        "\"contract\"",
        "\"build\"",
        "\"capabilities\"",
        "\"checks\"",
        "\"unverified\"",
    ];
    let mut last = 0;
    for key in keys {
        let position = json.find(key).expect("top-level key present");
        assert!(position > last, "key {key} is out of order");
        last = position;
    }
    let entry = [
        "\"id\"",
        "\"status\"",
        "\"required\"",
        "\"source\"",
        "\"detail\"",
    ];
    let mut last = 0;
    for key in entry {
        let position = json.find(key).expect("check key present");
        assert!(position > last, "check key {key} is out of order");
        last = position;
    }
    assert_no_canary(&json);
}

#[tokio::test]
async fn comparing_a_lost_capability_is_a_regression() {
    let baseline_outcome = {
        let mut pairs = base_pairs();
        set(&mut pairs, SANDBOX_BASE_URL_ENV, "http://127.0.0.1:8081");
        set(&mut pairs, SANDBOX_TOKEN_ENV, SANDBOX_TOKEN_CANARY);
        run(&pairs, mini(false)).await
    };
    let current_outcome = run(&base_pairs(), mini(false)).await;
    let comparison = compare(&baseline_outcome.report, &current_outcome.report);
    let entry = comparison
        .entries
        .iter()
        .find(|entry| entry.kind == ComparisonKind::Capability && entry.subject == "sandbox")
        .expect("sandbox capability difference");
    assert!(entry.regression);
    assert_eq!(comparison.regressions(), 1);
}

#[tokio::test]
async fn mode_and_feature_changes_are_changed_not_regressions() {
    let baseline = run(&base_pairs(), mini(false)).await.report;
    let mut current = baseline.clone();
    current.build.requested_mode = CheckMode::Cluster;
    current.build.features.telemetry = !current.build.features.telemetry;
    let comparison = compare(&baseline, &current);
    assert_eq!(comparison.regressions(), 0);
    assert!(comparison.entries.iter().any(|entry| {
        entry.kind == ComparisonKind::Mode && entry.current == "cluster" && !entry.regression
    }));
    assert!(comparison.entries.iter().any(|entry| {
        entry.kind == ComparisonKind::Feature && entry.subject == "telemetry" && !entry.regression
    }));
}

#[cfg(feature = "rivet")]
#[tokio::test]
async fn comparing_cluster_with_mini_keeps_capability_loss_as_changed() {
    let cluster = run(
        &base_pairs(),
        CheckOptions {
            mode: CheckMode::Cluster,
            probe: false,
            compare: None,
        },
    )
    .await
    .report;
    let mini = run(&base_pairs(), mini(false)).await.report;
    assert!(cluster.capabilities.engine);
    assert!(!mini.capabilities.engine);
    let comparison = compare(&cluster, &mini);
    assert_eq!(comparison.regressions(), 0);
    assert!(comparison.entries.iter().any(|entry| {
        entry.kind == ComparisonKind::Capability && entry.subject == "engine" && !entry.regression
    }));
}

#[tokio::test]
async fn a_baseline_version_mismatch_is_a_clear_error() {
    let outcome = run(&base_pairs(), mini(false)).await;
    let mut report = outcome.report;
    report.report_version = REPORT_VERSION + 1;
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("baseline.json");
    std::fs::write(&path, render_json(&report)).expect("write baseline");
    let error = load_baseline(&path).expect_err("version mismatch");
    let text = error.to_string();
    assert!(text.contains("report_version 2"));
    assert!(text.contains("report_version 1"));
}

#[tokio::test]
async fn a_baseline_regression_sets_exit_one_without_hiding_the_report() {
    let mut with_sandbox = base_pairs();
    set(
        &mut with_sandbox,
        SANDBOX_BASE_URL_ENV,
        "http://127.0.0.1:8081",
    );
    set(&mut with_sandbox, SANDBOX_TOKEN_ENV, SANDBOX_TOKEN_CANARY);
    let baseline = run(&with_sandbox, mini(false)).await.report;
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("baseline.json");
    std::fs::write(&path, render_json(&baseline)).expect("write baseline");

    let outcome = run(
        &base_pairs(),
        CheckOptions {
            mode: CheckMode::Mini,
            probe: false,
            compare: Some(PathBuf::from(&path)),
        },
    )
    .await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome
            .comparison
            .as_ref()
            .expect("comparison")
            .regressions(),
        1
    );
    assert!(outcome.comparison_error.is_none());
    assert_eq!(status(&outcome.report, "config.api_key"), CheckStatus::Ok);
    assert_no_canary(&full_text(&outcome));
}

fn unreachable_store_pairs() -> Vec<(String, String)> {
    let mut pairs = base_pairs();
    set(
        &mut pairs,
        SESSION_STORE_ENV,
        format!("postgres://user:{DB_PASSWORD_CANARY}@127.0.0.1:1/peri_session"),
    );
    set(
        &mut pairs,
        STATE_STORE_ENV,
        format!("postgres://user:{DB_PASSWORD_CANARY}@127.0.0.1:1/peri_state"),
    );
    pairs
}

#[tokio::test]
async fn probe_uses_only_the_sandbox_health_endpoint() {
    let app = Router::new().route("/healthz", get(|| async { "ok" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stub");
    let address = listener.local_addr().expect("stub addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut pairs = unreachable_store_pairs();
    set(
        &mut pairs,
        SANDBOX_BASE_URL_ENV,
        format!("http://{address}"),
    );
    set(&mut pairs, SANDBOX_TOKEN_ENV, SANDBOX_TOKEN_CANARY);
    let outcome = run(&pairs, mini(true)).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(status(&outcome.report, "probe.sandbox"), CheckStatus::Ok);
    assert_eq!(
        status(&outcome.report, "probe.state_store"),
        CheckStatus::Failed
    );
    assert_eq!(
        status(&outcome.report, "probe.session_store"),
        CheckStatus::Failed
    );
    assert_eq!(status(&outcome.report, "probe.vault"), CheckStatus::Skipped);
    assert!(outcome.report.unverified.is_empty());
    assert_no_canary(&full_text(&outcome));
}

#[tokio::test]
async fn an_invalid_settings_document_is_reported_without_its_values() {
    let mut pairs = base_pairs();
    set(
        &mut pairs,
        SETTINGS_JSON_ENV,
        format!("{{\"config\": {{\"profiles\": {{\"sonnet\": \"{SETTINGS_PATH_ENV}\"}}}}}}"),
    );
    let outcome = run(&pairs, mini(false)).await;
    assert_eq!(outcome.exit_code, 1);
    let check = outcome
        .report
        .check("config.model_settings")
        .expect("model check");
    assert_eq!(check.status, CheckStatus::Invalid);
    assert_eq!(check.source, SETTINGS_JSON_ENV);
    assert_eq!(
        check.detail,
        "the settings document is not a valid typed settings document"
    );
    assert!(!full_text(&outcome).contains(SETTINGS_PATH_ENV));
}

#[tokio::test]
async fn short_deployment_key_fails_before_probes_and_is_redacted() {
    let mut pairs = base_pairs();
    set(&mut pairs, API_KEY_ENV, "too-short-key");
    let outcome = run(&pairs, mini(true)).await;
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(outcome.report.checks.len(), 1);
    assert_eq!(outcome.report.checks[0].source, API_KEY_ENV);
    assert!(!full_text(&outcome).contains("too-short-key"));
}
