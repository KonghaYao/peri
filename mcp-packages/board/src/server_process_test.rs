use super::*;
use crate::domain::Domain;
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const ROOT_ENV: &str = "PERI_BOARD_PROCESS_ROOT";
const PHASE_ENV: &str = "PERI_BOARD_PROCESS_PHASE";
const CLAIM_ENV: &str = "PERI_BOARD_PROCESS_CLAIM";

fn base_dir() -> PathBuf {
    PathBuf::from(std::env::var_os(ROOT_ENV).expect("process test root"))
}

fn state_dir() -> PathBuf {
    base_dir().join("state")
}

fn workspace_dir() -> PathBuf {
    base_dir().join("workspace")
}

fn storage_dir(base: &Path) -> PathBuf {
    base.join("home").join(".peri")
}

fn write_state(name: &str, value: &Value) {
    fs::write(
        state_dir().join(name),
        serde_json::to_vec(value).expect("serialize state"),
    )
    .expect("write state");
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read state")).expect("parse state")
}

fn read_state(name: &str) -> Value {
    read_json(&state_dir().join(name))
}

fn view(session: &str) -> BoardMcpServer {
    BoardMcpServer::new(BoardInstanceInput::with_storage(
        workspace_dir(),
        session.to_owned(),
        Some(storage_dir(&base_dir())),
    ))
}

fn caller(name: &str) -> Caller {
    if capability_tool("board", name)
        .expect("declared tool")
        .model_visible
    {
        Caller::Coordinator
    } else {
        Caller::Consumer
    }
}

async fn call(server: &BoardMcpServer, name: &str, args: Value) -> Value {
    server
        .invoke(name, args, caller(name))
        .await
        .unwrap_or_else(|error| panic!("{name}: {error}"))
}

async fn try_call(server: &BoardMcpServer, name: &str, args: Value) -> Result<Value, String> {
    server
        .invoke(name, args, caller(name))
        .await
        .map_err(|error| error.to_string())
}

fn task_id(tasks: &Value, key: &str) -> Value {
    tasks
        .as_array()
        .expect("task list")
        .iter()
        .find(|task| task["labels"]["peri.key"] == key)
        .unwrap_or_else(|| panic!("missing task key {key}: {tasks}"))["id"]
        .clone()
}

fn ticket(task: &Value, claim_id: &str, epoch: &Value) -> Value {
    json!({"taskId": task, "claimId": claim_id, "epoch": epoch})
}

async fn seed() {
    let server = view("shared");
    let plan = call(
        &server,
        "BoardPlan",
        json!({
            "requestId":"multi",
            "tasks":[
                {"key":"alpha","text":"first process task"},
                {"key":"beta","text":"second process task"},
                {"key":"gamma","text":"racing task"},
                {"key":"crashed","text":"abrupt exit task"}
            ]
        }),
    )
    .await;
    let mut ids = serde_json::Map::new();
    for key in ["alpha", "beta", "gamma", "crashed"] {
        ids.insert(key.to_owned(), task_id(&plan["tasks"], key));
    }
    write_state("seed.json", &json!(ids));
    assert_eq!(
        call(&server, "BoardStatus", json!({})).await["counts"]["total"],
        4
    );
    call(&server, "BoardClose", json!({})).await;
}

async fn claim_alpha() {
    let seed = read_state("seed.json");
    let task = seed["alpha"].clone();
    let server = view("shared");
    let grant = call(
        &server,
        "BoardClaim",
        json!({"taskId":task, "claimId":"claim-alpha"}),
    )
    .await;
    assert_eq!(grant["epoch"], 1);
    write_state(
        "ticket-alpha.json",
        &ticket(&task, "claim-alpha", &grant["epoch"]),
    );
    assert_eq!(
        call(&server, "BoardStatus", json!({})).await["counts"]["claimed"],
        1
    );
    // Deliberately exit without BoardClose or release: the durable lease is
    // the only claim authority, not a project lease held by this process.
}

async fn witness_and_complete_beta() {
    let seed = read_state("seed.json");
    let alpha_ticket = read_state("ticket-alpha.json");
    let server = view("shared");
    let status = call(&server, "BoardStatus", json!({})).await;
    assert_eq!(status["counts"]["total"], 4);
    assert_eq!(status["counts"]["claimed"], 1);
    let renewed = call(&server, "BoardRenew", alpha_ticket).await;
    assert_eq!(renewed["active"], true);
    let poll = call(&server, "BoardPoll", json!({})).await;
    assert!(!poll["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .any(|task| task["id"] == seed["alpha"]));
    assert!(poll["leases"]
        .as_array()
        .expect("leases")
        .iter()
        .any(|lease| lease["taskId"] == seed["alpha"] && lease["epoch"] == 1));
    let beta = seed["beta"].clone();
    let grant = call(
        &server,
        "BoardClaim",
        json!({"taskId":beta, "claimId":"claim-beta"}),
    )
    .await;
    assert_eq!(grant["epoch"], 1);
    let mut result = ticket(&beta, "claim-beta", &grant["epoch"]);
    result["runId"] = json!("run-beta");
    result["status"] = json!("completed");
    result["result"] = json!("beta done");
    assert_eq!(call(&server, "BoardResult", result).await["accepted"], true);
    call(&server, "BoardClose", json!({})).await;
}

async fn settle_alpha() {
    let ticket = read_state("ticket-alpha.json");
    let server = view("shared");
    let mut result = ticket.clone();
    result["runId"] = json!("run-alpha");
    result["status"] = json!("completed");
    result["result"] = json!("alpha done");
    assert_eq!(call(&server, "BoardResult", result).await["accepted"], true);
    let status = call(&server, "BoardStatus", json!({})).await;
    assert_eq!(status["counts"]["total"], 4);
    assert_eq!(status["counts"]["completed"], 2);
    let thread = call(
        &server,
        "BoardStatus",
        json!({"view":"thread", "taskId":ticket["taskId"]}),
    )
    .await;
    assert_eq!(thread["messages"].as_array().expect("messages").len(), 1);
    assert_eq!(thread["messages"][0]["text"], "alpha done");
    call(&server, "BoardClose", json!({})).await;
}

async fn race_claim() {
    let claim_id = std::env::var(CLAIM_ENV).expect("claim id");
    let seed = read_state("seed.json");
    let task = seed["gamma"].clone();
    let server = view("shared");
    call(&server, "BoardStatus", json!({})).await;
    fs::write(state_dir().join(format!("race-ready-{claim_id}")), b"ready").unwrap();
    let go = state_dir().join("race-go");
    let started = Instant::now();
    while !go.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "race barrier timed out"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let outcome = match try_call(
        &server,
        "BoardClaim",
        json!({"taskId":task, "claimId":claim_id}),
    )
    .await
    {
        Ok(grant) => json!({"ok":true, "epoch":grant["epoch"], "taskId":task, "claimId":claim_id}),
        Err(error) => json!({"ok":false, "error":error, "taskId":task, "claimId":claim_id}),
    };
    write_state(&format!("race-outcome-{claim_id}.json"), &outcome);
}

async fn crash_claim() {
    let seed = read_state("seed.json");
    let task = seed["crashed"].clone();
    let server = view("shared");
    let grant = call(
        &server,
        "BoardClaim",
        json!({"taskId":task, "claimId":"claim-crashed"}),
    )
    .await;
    assert_eq!(grant["epoch"], 1);
    write_state(
        "ticket-crashed.json",
        &ticket(&task, "claim-crashed", &grant["epoch"]),
    );
    // Simulate a crashed host process: committed claim, no close or release.
    std::process::exit(0);
}

async fn after_crash() {
    let server = view("shared");
    let before = call(&server, "BoardStatus", json!({})).await;
    assert_eq!(before["counts"]["total"], 4);
    assert_eq!(before["counts"]["completed"], 2);
    assert_eq!(before["counts"]["claimed"], 2);
    let plan = call(
        &server,
        "BoardPlan",
        json!({
            "requestId":"delta",
            "tasks":[{"key":"delta","text":"delta after crash"}]
        }),
    )
    .await;
    let delta = task_id(&plan["tasks"], "delta");
    let grant = call(
        &server,
        "BoardClaim",
        json!({"taskId":delta, "claimId":"claim-delta"}),
    )
    .await;
    assert_eq!(grant["epoch"], 1);
    let mut result = ticket(&delta, "claim-delta", &grant["epoch"]);
    result["runId"] = json!("run-delta");
    result["status"] = json!("completed");
    result["result"] = json!("delta done");
    assert_eq!(call(&server, "BoardResult", result).await["accepted"], true);
    let after = call(&server, "BoardStatus", json!({})).await;
    assert_eq!(after["counts"]["total"], 5);
    assert_eq!(after["counts"]["completed"], 3);
    assert_eq!(after["counts"]["claimed"], 2);
    call(&server, "BoardClose", json!({})).await;
}

async fn watch_cross_process_commit() {
    let server = view("shared");
    let before = call(&server, "BoardStatus", json!({})).await;
    assert_eq!(before["counts"]["total"], 4);
    let project = server.input.project().await.unwrap();
    let mut updates = project.updates.subscribe();
    let baseline = *updates.borrow();
    write_state("watch-ready.json", &json!({"baseline":baseline}));
    tokio::time::timeout(Duration::from_secs(10), updates.changed())
        .await
        .expect("cross-process commit must wake updates")
        .expect("updates sender");
    let after = *updates.borrow();
    assert!(after > baseline);
    let total = call(&server, "BoardStatus", json!({})).await["counts"]["total"].clone();
    assert_eq!(total, 5);
    write_state(
        "watch.json",
        &json!({"baseline":baseline, "after":after, "total":total}),
    );
    call(&server, "BoardClose", json!({})).await;
}

async fn expire_claim() {
    let server = view("shared");
    let plan = call(
        &server,
        "BoardPlan",
        json!({
            "requestId":"expiry",
            "tasks":[{"key":"expiring","text":"work that will lose its lease"}]
        }),
    )
    .await;
    let task = task_id(&plan["tasks"], "expiring");
    let grant = call(
        &server,
        "BoardClaim",
        json!({"taskId":task, "claimId":"stale-claim"}),
    )
    .await;
    assert_eq!(grant["epoch"], 1);
    write_state(
        "ticket-expiry.json",
        &ticket(&task, "stale-claim", &grant["epoch"]),
    );
}

async fn expire_reconcile() {
    let old = read_state("ticket-expiry.json");
    let server = view("shared");
    let poll = call(&server, "BoardPoll", json!({})).await;
    assert_eq!(poll["tasks"], json!([]));
    assert_eq!(poll["leases"], json!([]));
    assert_eq!(
        call(&server, "BoardStatus", json!({})).await["counts"]["blocked"],
        1
    );
    let renewed = try_call(&server, "BoardRenew", old.clone()).await;
    assert!(renewed.is_err(), "stale epoch renewed: {renewed:?}");
    let mut stale = old.clone();
    stale["runId"] = json!("run-stale");
    stale["status"] = json!("completed");
    stale["result"] = json!("stale evidence");
    let settled = try_call(&server, "BoardResult", stale).await;
    assert!(settled.is_err(), "stale epoch settled: {settled:?}");
    let thread = call(
        &server,
        "BoardStatus",
        json!({"view":"thread", "taskId":old["taskId"]}),
    )
    .await;
    assert_eq!(thread["messages"], json!([]));
    call(
        &server,
        "BoardControl",
        json!({"action":"unblock", "taskId":old["taskId"]}),
    )
    .await;
    let second = call(
        &server,
        "BoardClaim",
        json!({"taskId":old["taskId"], "claimId":"reconciled"}),
    )
    .await;
    assert_eq!(second["epoch"], 2);
    let mut fresh = ticket(&old["taskId"], "reconciled", &second["epoch"]);
    fresh["runId"] = json!("run-reconciled");
    fresh["status"] = json!("completed");
    fresh["result"] = json!("replacement done");
    assert_eq!(call(&server, "BoardResult", fresh).await["accepted"], true);
    let thread = call(
        &server,
        "BoardStatus",
        json!({"view":"thread", "taskId":old["taskId"]}),
    )
    .await;
    assert_eq!(thread["messages"].as_array().expect("messages").len(), 1);
    assert_eq!(thread["messages"][0]["text"], "replacement done");
    assert_eq!(
        call(&server, "BoardStatus", json!({})).await["counts"]["completed"],
        1
    );
    call(&server, "BoardClose", json!({})).await;
}

async fn run_child(phase: &str) {
    match phase {
        "seed" => seed().await,
        "claim-alpha" => claim_alpha().await,
        "witness-beta" => witness_and_complete_beta().await,
        "settle-alpha" => settle_alpha().await,
        "race" => race_claim().await,
        "crash" => crash_claim().await,
        "after-crash" => after_crash().await,
        "watch" => watch_cross_process_commit().await,
        "expire-claim" => expire_claim().await,
        "expire-reconcile" => expire_reconcile().await,
        other => panic!("unknown child phase {other}"),
    }
}

fn spawn_child(
    test: &str,
    base: &Path,
    phase: &str,
    extra: &[(&str, &str)],
) -> std::process::Child {
    let mut command = Command::new(std::env::current_exe().expect("current test binary"));
    command.args(["--exact", test, "--nocapture"]);
    command.env(ROOT_ENV, base);
    command.env(PHASE_ENV, phase);
    for (key, value) in extra {
        command.env(key, value);
    }
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn child test process")
}

fn run_child_output(test: &str, base: &Path, phase: &str) -> Output {
    spawn_child(test, base, phase, &[])
        .wait_with_output()
        .expect("wait for child test process")
}

fn assert_phase(output: &Output, phase: &str) {
    assert!(
        output.status.success(),
        "{phase} child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{phase} child did not run the exact test:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn wait_for_files(paths: &[PathBuf]) {
    let started = Instant::now();
    while !paths.iter().all(|path| path.exists()) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "child barriers not ready: {paths:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn assert_v2_database(base: &Path) -> Connection {
    let storage = storage_dir(base);
    let path = storage.join("board.sqlite");
    assert!(
        path.is_file(),
        "missing shared board database {}",
        path.display()
    );
    assert!(!storage.join("board.sqlite.v1.bak").exists());
    let db = Connection::open(&path).expect("open board database");
    let application: i32 = db
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .unwrap();
    assert_eq!(application, 0x5045_5242);
    let version: i32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let columns: Vec<String> = {
        let mut columns = db.prepare("PRAGMA table_info(boards)").unwrap();
        let rows = columns
            .query_map([], |row| row.get(1))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows
    };
    assert_eq!(columns, ["board_id"]);
    let tables: Vec<String> = {
        let mut tables = db
            .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap();
        let rows = tables
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        rows
    };
    assert_eq!(
        tables,
        [
            "board_events",
            "board_state",
            "boards",
            "peri_attempt",
            "peri_delivery",
            "peri_feed",
            "peri_member",
            "peri_plan",
            "peri_result"
        ]
    );
    let integrity: String = db
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let foreign_keys: i64 = db
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(foreign_keys, 0);
    db
}

#[tokio::test]
async fn multi_process_direct_board_acceptance() {
    if let Ok(phase) = std::env::var(PHASE_ENV) {
        run_child(&phase).await;
        return;
    }
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let workspace = base.join("workspace");
    let home = base.join("home");
    let state = base.join("state");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::multi_process_direct_board_acceptance");

    let output = run_child_output(&test, &base, "seed");
    assert_phase(&output, "seed");

    // Process A claims alpha and exits without closing or releasing it.
    let output = run_child_output(&test, &base, "claim-alpha");
    assert_phase(&output, "claim-alpha");

    // Process B sees A's commit, renews A's durable claim and completes beta.
    let output = run_child_output(&test, &base, "witness-beta");
    assert_phase(&output, "witness-beta");

    // Process C uses A's persisted claim credentials to settle alpha.
    let output = run_child_output(&test, &base, "settle-alpha");
    assert_phase(&output, "settle-alpha");

    // Two OS processes race for gamma behind a file barrier. Only one live
    // attempt may exist; the loser gets claim_lost instead of a second lease.
    let ready_a = state.join("race-ready-race-a");
    let ready_b = state.join("race-ready-race-b");
    let race_a = spawn_child(&test, &base, "race", &[(CLAIM_ENV, "race-a")]);
    let race_b = spawn_child(&test, &base, "race", &[(CLAIM_ENV, "race-b")]);
    wait_for_files(&[ready_a, ready_b]);
    fs::write(state.join("race-go"), b"go").unwrap();
    let output_a = race_a.wait_with_output().unwrap();
    let output_b = race_b.wait_with_output().unwrap();
    assert_phase(&output_a, "race-a");
    assert_phase(&output_b, "race-b");
    let outcome_a = read_json(&state.join("race-outcome-race-a.json"));
    let outcome_b = read_json(&state.join("race-outcome-race-b.json"));
    let (winner, loser) = match (
        outcome_a["ok"].as_bool().expect("race outcome a"),
        outcome_b["ok"].as_bool().expect("race outcome b"),
    ) {
        (true, false) => (&outcome_a, &outcome_b),
        (false, true) => (&outcome_b, &outcome_a),
        other => panic!("expected exactly one winner: {other:?}; {outcome_a} {outcome_b}"),
    };
    assert_eq!(winner["epoch"], 1);
    assert!(
        loser["error"]
            .as_str()
            .expect("loser error")
            .contains("claim_lost"),
        "loser must observe a lost claim: {loser}"
    );

    // A hard-exiting process leaves no project lock behind.
    let output = run_child_output(&test, &base, "crash");
    assert!(output.status.success(), "crash child failed");
    let crashed = read_json(&state.join("ticket-crashed.json"));
    assert_eq!(crashed["epoch"], 1);

    // A watching process sees another process's commit through data_version.
    let watch = spawn_child(&test, &base, "watch", &[]);
    wait_for_files(&[state.join("watch-ready.json")]);
    let output = run_child_output(&test, &base, "after-crash");
    assert_phase(&output, "after-crash");
    let output = watch.wait_with_output().unwrap();
    assert_phase(&output, "watch");
    let watched = read_json(&state.join("watch.json"));
    assert!(
        watched["after"].as_u64().unwrap() > watched["baseline"].as_u64().unwrap(),
        "{watched}"
    );
    assert_eq!(watched["total"], 5);

    let db = assert_v2_database(&base);
    let rows: Vec<(String, Option<String>)> = db
        .prepare("SELECT task_id, outcome FROM peri_attempt ORDER BY task_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let seed = read_json(&state.join("seed.json"));
    let mut attempts = std::collections::BTreeMap::new();
    for (task, outcome) in rows {
        attempts.insert(task, outcome);
    }
    assert_eq!(
        attempts
            .get(seed["alpha"].as_str().unwrap())
            .map(Option::as_deref),
        Some(Some("completed"))
    );
    assert_eq!(
        attempts
            .get(seed["beta"].as_str().unwrap())
            .map(Option::as_deref),
        Some(Some("completed"))
    );
    assert_eq!(
        attempts
            .get(seed["gamma"].as_str().unwrap())
            .map(Option::as_deref),
        Some(None)
    );
    assert_eq!(attempts.len(), 5);
}

#[tokio::test]
#[ignore = "waits for the shortest real rs-board lease (30 seconds)"]
async fn multi_process_lease_expiry_requires_reconciliation() {
    if let Ok(phase) = std::env::var(PHASE_ENV) {
        run_child(&phase).await;
        return;
    }
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    fs::create_dir_all(base.join("workspace")).unwrap();
    fs::create_dir_all(base.join("home")).unwrap();
    fs::create_dir_all(base.join("state")).unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::multi_process_direct_board_acceptance");

    let output = run_child_output(&test, &base, "expire-claim");
    assert_phase(&output, "expire-claim");
    let db_path = storage_dir(&base).join("board.sqlite");
    let (board_id, actor, proof): (String, String, Vec<u8>) = {
        let db = Connection::open(&db_path).unwrap();
        let board_id = db
            .query_row("SELECT board_id FROM boards", [], |row| row.get(0))
            .unwrap();
        let (actor, proof) = db
            .query_row(
                "SELECT actor, proof FROM peri_attempt WHERE ended_ms IS NULL",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        (board_id, actor, proof)
    };
    let proof: rs_board::ClaimProof = serde_json::from_slice(&proof).unwrap();
    let domain = Domain::bind(&db_path, &board_id).await.unwrap();
    let held = domain
        .client(&actor)
        .resume_claim(proof, Duration::from_secs(30))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(31)).await;
    drop(held);
    domain.shutdown().await.unwrap();

    let output = run_child_output(&test, &base, "expire-reconcile");
    assert_phase(&output, "expire-reconcile");
    let db = assert_v2_database(&base);
    let outcomes: Vec<(i64, Option<String>)> = db
        .prepare("SELECT epoch, outcome FROM peri_attempt ORDER BY epoch")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        outcomes,
        [
            (1, Some("canceled".to_owned())),
            (2, Some("completed".to_owned()))
        ]
    );
}
