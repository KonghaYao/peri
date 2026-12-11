//! P5 S4: the `check-config` CLI contract.
//!
//! The tests run the real binary with a cleared environment, so inherited
//! secrets, OTLP settings or provider keys can never change the result. The
//! probe case uses a local axum stub for the sandbox `/healthz`; the real
//! PostgreSQL case is `#[ignore]`d and fails (rather than skipping green) when
//! the two DSNs are not exported.

use std::path::Path;
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::routing::get;
use axum::Router;
use serde_json::Value;
use tokio::process::Command;

use peri_swarm::bootstrap::{MACHINE_ID_ENV, SESSION_STORE_ENV, STATE_STORE_ENV};
use peri_swarm::config::{
    API_KEY_ENV, SANDBOX_BASE_URL_ENV, SANDBOX_TOKEN_ENV, WORKSPACE_ROOT_ENV,
};

const API_CANARY: &str = "canary-api-key-7c1f";
const DB_PASSWORD_CANARY: &str = "canary-db-password-93d2";
const SANDBOX_TOKEN_CANARY: &str = "canary-sandbox-token-41a7";
const MACHINE_ID: &str = "0192f0c4-0000-7000-8000-00000000bb02";

fn binary(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_peri-swarm"));
    command.env_clear().current_dir(home).kill_on_drop(true);
    // Windows 缺少 SystemRoot/WINDIR 时 Winsock 初始化失败（10106）；测试只清凭据。
    #[cfg(windows)]
    for name in ["SYSTEMROOT", "WINDIR", "SYSTEMDRIVE"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

fn base_env(command: &mut Command, home: &Path, session: &str, state: &str) {
    command.envs([
        (API_KEY_ENV, API_CANARY),
        (SESSION_STORE_ENV, session),
        (STATE_STORE_ENV, state),
        (MACHINE_ID_ENV, MACHINE_ID),
        (WORKSPACE_ROOT_ENV, home.to_str().expect("UTF-8 workspace")),
    ]);
}

fn unreachable(session_or_state: &str) -> String {
    format!("postgres://user:{DB_PASSWORD_CANARY}@127.0.0.1:1/{session_or_state}")
}

async fn outcome(command: &mut Command) -> Output {
    tokio::time::timeout(Duration::from_secs(45), command.output())
        .await
        .expect("child did not exit within the budget")
        .expect("run the test binary")
}

fn text(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn assert_no_secret(stdout: &str, stderr: &str) {
    for canary in [API_CANARY, DB_PASSWORD_CANARY, SANDBOX_TOKEN_CANARY] {
        assert!(!stdout.contains(canary), "stdout leaked {canary}");
        assert!(!stderr.contains(canary), "stderr leaked {canary}");
    }
}

fn check_status(report: &Value, id: &str) -> String {
    report["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .find(|check| check["id"] == id)
        .unwrap_or_else(|| panic!("missing check {id}"))["status"]
        .as_str()
        .expect("status string")
        .to_owned()
}

#[tokio::test]
async fn cli_check_config_reports_unreachable_databases_without_probing() {
    let home = tempfile::tempdir().expect("temp dir");
    let mut command = binary(home.path());
    base_env(
        &mut command,
        home.path(),
        &unreachable("peri_session"),
        &unreachable("peri_state"),
    );
    let output = outcome(command.arg("check-config").args(["--mini", "--json"])).await;
    assert_eq!(output.status.code(), Some(0));
    let (stdout, stderr) = text(&output);
    let report: Value = serde_json::from_str(&stdout).expect("JSON report");
    assert_eq!(report["report_version"], 1);
    assert_eq!(report["build"]["requested_mode"], "mini");
    assert_eq!(report["build"]["features"]["rivet"], true);
    assert!(report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .all(|check| !check["id"].as_str().expect("id").starts_with("probe.")));
    assert_no_secret(&stdout, &stderr);
}

#[tokio::test]
async fn cli_check_config_prints_a_minimal_report_when_parsing_fails() {
    let home = tempfile::tempdir().expect("temp dir");
    let mut command = binary(home.path());
    command
        .env(SESSION_STORE_ENV, unreachable("peri_session"))
        .env(STATE_STORE_ENV, unreachable("peri_state"))
        .env(MACHINE_ID_ENV, MACHINE_ID)
        .env(
            WORKSPACE_ROOT_ENV,
            home.path().to_str().expect("UTF-8 workspace"),
        );
    let output = outcome(command.arg("check-config").args(["--mini", "--json"])).await;
    assert_eq!(output.status.code(), Some(1));
    let (stdout, stderr) = text(&output);
    let report: Value = serde_json::from_str(&stdout).expect("JSON report");
    let checks = report["checks"].as_array().expect("checks");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["id"], "config.parse");
    assert_eq!(checks[0]["status"], "invalid");
    assert_eq!(checks[0]["source"], API_KEY_ENV);
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert_no_secret(&stdout, &stderr);
}

#[derive(Default)]
struct HealthStub {
    paths: Mutex<Vec<String>>,
    authorization: Mutex<Vec<Option<String>>>,
}

async fn health(State(stub): State<Arc<HealthStub>>, uri: Uri, headers: HeaderMap) -> &'static str {
    stub.paths
        .lock()
        .expect("paths")
        .push(uri.path().to_owned());
    stub.authorization.lock().expect("auth").push(
        headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    );
    "ok"
}

async fn assert_stub_reachable(address: std::net::SocketAddr, label: &str) {
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::TcpStream::connect(address),
    )
    .await
    .unwrap_or_else(|_| panic!("{label}: parent TCP connect timed out"))
    .unwrap_or_else(|error| panic!("{label}: parent TCP connect failed: {error}"));
}

#[tokio::test]
async fn cli_check_config_probe_uses_only_the_sandbox_healthz() {
    let stub = Arc::new(HealthStub::default());
    let app = Router::new()
        .route("/healthz", get(health))
        .with_state(Arc::clone(&stub));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stub");
    let address = listener.local_addr().expect("stub address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    assert_stub_reachable(address, "before child").await;

    let home = tempfile::tempdir().expect("temp dir");
    let mut command = binary(home.path());
    base_env(
        &mut command,
        home.path(),
        &unreachable("peri_session"),
        &unreachable("peri_state"),
    );
    command.env(SANDBOX_BASE_URL_ENV, format!("http://{address}"));
    command.env(SANDBOX_TOKEN_ENV, SANDBOX_TOKEN_CANARY);
    let output = outcome(
        command
            .arg("check-config")
            .args(["--mini", "--probe", "--json"]),
    )
    .await;
    assert_stub_reachable(address, "after child").await;
    assert_eq!(output.status.code(), Some(1));
    let (stdout, stderr) = text(&output);
    let report: Value = serde_json::from_str(&stdout).expect("JSON report");
    let paths = stub.paths.lock().expect("paths").clone();
    let authorization = stub.authorization.lock().expect("auth").clone();
    assert_eq!(
        check_status(&report, "probe.sandbox"),
        "ok",
        "report={report}\nstderr={stderr}\npaths={paths:?}\nauthorization={authorization:?}"
    );
    assert_eq!(check_status(&report, "probe.state_store"), "failed");
    assert_eq!(check_status(&report, "probe.session_store"), "failed");
    assert_eq!(check_status(&report, "probe.rivet"), "skipped");
    assert_eq!(check_status(&report, "probe.telemetry"), "skipped");
    assert_eq!(check_status(&report, "probe.vault"), "skipped");
    assert_eq!(*stub.paths.lock().expect("paths"), vec!["/healthz"]);
    assert_eq!(*stub.authorization.lock().expect("auth"), vec![None]);
    assert_no_secret(&stdout, &stderr);
}

#[tokio::test]
async fn cli_check_config_compare_regresses_when_a_capability_disappears() {
    let home = tempfile::tempdir().expect("temp dir");
    let mut baseline_command = binary(home.path());
    base_env(
        &mut baseline_command,
        home.path(),
        &unreachable("peri_session"),
        &unreachable("peri_state"),
    );
    baseline_command
        .env(SANDBOX_BASE_URL_ENV, "http://127.0.0.1:8081")
        .env(SANDBOX_TOKEN_ENV, SANDBOX_TOKEN_CANARY);
    let baseline = outcome(
        baseline_command
            .arg("check-config")
            .args(["--mini", "--json"]),
    )
    .await;
    assert_eq!(baseline.status.code(), Some(0));
    let (baseline_text, _) = text(&baseline);
    assert_no_secret(&baseline_text, "");
    let baseline_path = home.path().join("baseline.json");
    std::fs::write(&baseline_path, &baseline_text).expect("write baseline");

    let mut current_command = binary(home.path());
    base_env(
        &mut current_command,
        home.path(),
        &unreachable("peri_session"),
        &unreachable("peri_state"),
    );
    let current = outcome(
        current_command
            .arg("check-config")
            .args(["--mini", "--compare"])
            .arg(&baseline_path),
    )
    .await;
    assert_eq!(current.status.code(), Some(1));
    let (stdout, stderr) = text(&current);
    assert!(stdout.contains("comparison kind=capability subject=sandbox"));
    assert!(stdout.contains("result=regression"));
    assert!(stdout.contains("comparison summary"));
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert_no_secret(&stdout, &stderr);
}

#[tokio::test]
#[ignore = "requires two PostgreSQL databases with the current swarm state schema"]
async fn cli_check_config_probe_accepts_real_databases() {
    let (session, state) = crate::state_store_support::required_env_strict();
    let home = tempfile::tempdir().expect("temp dir");
    let mut command = binary(home.path());
    base_env(&mut command, home.path(), &session, &state);
    let output = outcome(
        command
            .arg("check-config")
            .args(["--mini", "--probe", "--json"]),
    )
    .await;
    let (stdout, stderr) = text(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("JSON report");
    assert_eq!(check_status(&report, "probe.state_store"), "ok");
    assert_eq!(check_status(&report, "probe.session_store"), "ok");
    assert_no_secret(&stdout, &stderr);
}
