//! Cross-process window slot and wake-ownership acceptance. Mutually exclusive
//! ownership must come from OS file locks, never from lock-file metadata.

use super::*;
use crate::input::BoardInstanceInput;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const ROOT_ENV: &str = "PERI_WINDOW_PROCESS_ROOT";
const PHASE_ENV: &str = "PERI_WINDOW_PROCESS_PHASE";
const BOARD_ENV: &str = "PERI_WINDOW_PROCESS_BOARD";
const SESSION_ENV: &str = "PERI_WINDOW_PROCESS_SESSION";
const LABEL_ENV: &str = "PERI_WINDOW_PROCESS_LABEL";
const INSTANCE_ENV: &str = "PERI_WINDOW_PROCESS_INSTANCE";

fn base_dir() -> PathBuf {
    PathBuf::from(std::env::var_os(ROOT_ENV).expect("window test root"))
}

fn state_dir() -> PathBuf {
    base_dir().join("state")
}

fn storage_dir() -> PathBuf {
    base_dir().join("storage")
}

fn board_root() -> PathBuf {
    let board = std::env::var(BOARD_ENV).unwrap_or_else(|_| "workspace".to_owned());
    base_dir().join(board)
}

fn session_id() -> String {
    std::env::var(SESSION_ENV).unwrap_or_else(|_| "session".to_owned())
}

fn label() -> String {
    std::env::var(LABEL_ENV).unwrap_or_else(|_| "probe".to_owned())
}

fn window_identity() -> WindowIdentity {
    let instance = std::env::var(INSTANCE_ENV).unwrap_or_else(|_| "child-window".to_owned());
    WindowIdentity::new(instance, 1)
}

fn input() -> BoardInstanceInput {
    BoardInstanceInput::with_storage(board_root(), session_id(), Some(storage_dir()))
}

fn write_json(path: &Path, value: &Value) {
    let temp = path.with_extension("tmp");
    fs::write(&temp, serde_json::to_vec(value).expect("serialize")).expect("write temp state");
    fs::rename(&temp, path).expect("publish state");
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("read state")).expect("parse state")
}

fn wait_file(path: &Path) {
    let started = Instant::now();
    while !path.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "barrier timed out: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

async fn wait_file_async(path: &Path) {
    let started = Instant::now();
    while !path.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "barrier timed out: {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn release_path(label: &str) -> PathBuf {
    state_dir().join(format!("{label}.release"))
}

fn ready_path(label: &str) -> PathBuf {
    state_dir().join(format!("{label}.json"))
}

fn release_at(base: &Path, label: &str) -> PathBuf {
    base.join("state").join(format!("{label}.release"))
}

fn ready_at(base: &Path, label: &str) -> PathBuf {
    base.join("state").join(format!("{label}.json"))
}

async fn hold_slot() {
    let input = input();
    let window = WindowInstance::new();
    let first = window.bind(&input).await;
    let second = window.bind(&input).await;
    let same = first == second && first.instance_id == window.instance_id();
    write_json(
        &ready_path(&label()),
        &json!({
            "kind":"slot",
            "instanceId":first.instance_id,
            "slot":first.slot,
            "reused":same,
            "pid":std::process::id(),
        }),
    );
    wait_file_async(&release_path(&label())).await;
    drop(window);
}

async fn hold_wake() {
    let input = input();
    let window = window_identity();
    let wake = BoardWake::prepare(&input, &window).await;
    assert_eq!(wake.role(), WakeRole::Owner, "expected initial owner");
    let path = SessionWakeLock::prepare(&input)
        .await
        .expect("lock")
        .path()
        .to_path_buf();
    write_json(
        &ready_path(&label()),
        &json!({
            "kind":"wake",
            "role":"owner",
            "path":path.to_string_lossy(),
            "instanceId":window.instance_id,
            "pid":std::process::id(),
        }),
    );
    wait_file_async(&release_path(&label())).await;
    wake.release();
    assert_eq!(wake.role(), WakeRole::Observer);
}

async fn observer_takeover() {
    let input = input();
    let window = window_identity();
    let wake = BoardWake::prepare(&input, &window).await;
    assert_eq!(wake.role(), WakeRole::Observer, "expected initial observer");
    write_json(
        &ready_path(&label()),
        &json!({
            "kind":"observer",
            "role":"observer",
            "instanceId":window.instance_id,
            "pid":std::process::id(),
        }),
    );
    let started = Instant::now();
    loop {
        if wake.try_upgrade() == WakeRole::Owner {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "observer never upgraded"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let path = SessionWakeLock::prepare(&input)
        .await
        .expect("lock")
        .path()
        .to_path_buf();
    write_json(
        &state_dir().join(format!("{}.upgraded.json", label())),
        &json!({
            "role":"owner",
            "path":path.to_string_lossy(),
            "elapsedMs":u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }),
    );
    wait_file_async(&release_path(&label())).await;
    wake.release();
}

async fn probe_role() {
    let input = input();
    let window = window_identity();
    let wake = BoardWake::prepare(&input, &window).await;
    let path = SessionWakeLock::prepare(&input)
        .await
        .map(|lock| lock.path().to_string_lossy().into_owned())
        .unwrap_or_default();
    write_json(
        &ready_path(&label()),
        &json!({
            "kind":"probe",
            "role":format!("{:?}", wake.role()),
            "path":path,
            "degraded":wake.is_degraded(),
        }),
    );
}

async fn crash_owner() {
    let input = input();
    let window = window_identity();
    let wake = BoardWake::prepare(&input, &window).await;
    assert_eq!(wake.role(), WakeRole::Owner, "expected crash owner");
    let path = SessionWakeLock::prepare(&input)
        .await
        .expect("lock")
        .path()
        .to_path_buf();
    write_json(
        &ready_path(&label()),
        &json!({
            "kind":"crash-owner",
            "role":"owner",
            "path":path.to_string_lossy(),
            "pid":std::process::id(),
        }),
    );
    // Simulate an abrupt host crash: no release, no destructor, kernel closes
    // the lock file descriptor when the process exits.
    std::process::exit(0);
}

async fn run_child(phase: &str) {
    match phase {
        "slot-hold" => hold_slot().await,
        "wake-hold" => hold_wake().await,
        "wake-observer" => observer_takeover().await,
        "wake-probe" => probe_role().await,
        "wake-crash" => crash_owner().await,
        other => panic!("unknown window child phase {other}"),
    }
}

fn spawn_child(test: &str, base: &Path, phase: &str, extra: &[(&str, &str)]) -> Child {
    let mut command = Command::new(std::env::current_exe().expect("current test binary"));
    command.args(["--exact", test, "--nocapture"]);
    command.env(ROOT_ENV, base);
    command.env(PHASE_ENV, phase);
    command.env("HOME", base.join("home"));
    command.env_remove("PERI_HOME");
    for (key, value) in extra {
        command.env(key, value);
    }
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn child test process")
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

fn wait_output(child: Child) -> Output {
    child.wait_with_output().expect("wait child")
}

fn board_windows_dirs(base: &Path) -> Vec<PathBuf> {
    let root = base.join("storage").join("board-windows");
    let mut dirs: Vec<PathBuf> = fs::read_dir(root)
        .expect("board-windows dir")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn slot_metadata(board_dir: &Path, slot: u16) -> Value {
    read_json(&board_dir.join(format!("slot-{slot}.lock")))
}

#[tokio::test]
async fn multi_process_window_locks_are_exclusive_and_released() {
    if let Ok(phase) = std::env::var(PHASE_ENV) {
        run_child(&phase).await;
        return;
    }
    let temp = TempDir::new().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    for dir in ["workspace", "other", "home", "state"] {
        fs::create_dir_all(base.join(dir)).unwrap();
    }
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::multi_process_window_locks_are_exclusive_and_released");

    let spawn_slot = |label: &str, board: &str| {
        spawn_child(
            &test,
            &base,
            "slot-hold",
            &[
                (LABEL_ENV, label),
                (BOARD_ENV, board),
                (INSTANCE_ENV, &format!("instance-{label}")),
            ],
        )
    };

    // Three processes on the same Board receive slots 1, 2, 3 and matching
    // exclusive slot locks. Each process reuses its own window binding.
    let a = spawn_slot("slot-a", "workspace");
    wait_file(&ready_at(&base, "slot-a"));
    let ready_a = read_json(&ready_at(&base, "slot-a"));
    assert_eq!(ready_a["slot"], 1);
    let mut b = spawn_slot("slot-b", "workspace");
    wait_file(&ready_at(&base, "slot-b"));
    let ready_b = read_json(&ready_at(&base, "slot-b"));
    assert_eq!(ready_b["slot"], 2);
    let c = spawn_slot("slot-c", "workspace");
    wait_file(&ready_at(&base, "slot-c"));
    let ready_c = read_json(&ready_at(&base, "slot-c"));
    assert_eq!(ready_c["slot"], 3);
    for ready in [&ready_a, &ready_b, &ready_c] {
        assert_eq!(ready["reused"], true);
    }
    let mut instance_ids = vec![
        ready_a["instanceId"].as_str().unwrap().to_owned(),
        ready_b["instanceId"].as_str().unwrap().to_owned(),
        ready_c["instanceId"].as_str().unwrap().to_owned(),
    ];
    instance_ids.sort();
    instance_ids.dedup();
    assert_eq!(instance_ids.len(), 3);

    let dirs = board_windows_dirs(&base);
    assert_eq!(dirs.len(), 1);
    let board_dir = &dirs[0];
    assert_eq!(board_dir.file_name().unwrap().to_string_lossy().len(), 64);
    for slot in 1..=3u16 {
        let meta = slot_metadata(board_dir, slot);
        assert_eq!(meta["kind"], "window-slot");
        assert_eq!(meta["slot"], slot);
        let matching = [&ready_a, &ready_b, &ready_c]
            .into_iter()
            .find(|ready| ready["slot"] == slot)
            .expect("matching slot");
        assert_eq!(meta["instanceId"], matching["instanceId"]);
        assert_eq!(meta["pid"], matching["pid"]);
    }

    // A killed process releases its slot via the OS; the lowest free slot is
    // reused by the next window.
    let b_pid = ready_b["pid"].as_u64().unwrap();
    b.kill().expect("kill slot-b");
    let status = b.wait().expect("wait killed slot-b");
    assert!(!status.success());
    let d = spawn_slot("slot-d", "workspace");
    wait_file(&ready_at(&base, "slot-d"));
    let ready_d = read_json(&ready_at(&base, "slot-d"));
    assert_eq!(ready_d["slot"], 2);
    assert_ne!(ready_d["pid"], b_pid);

    // A cleanly exiting process releases its slot too (slot 3 becomes free).
    fs::write(release_at(&base, "slot-c"), b"release").unwrap();
    let output = wait_output(c);
    assert_phase(&output, "slot-c");
    let e = spawn_slot("slot-e", "workspace");
    wait_file(&ready_at(&base, "slot-e"));
    let ready_e = read_json(&ready_at(&base, "slot-e"));
    assert_eq!(ready_e["slot"], 3);

    for label in ["slot-a", "slot-d", "slot-e"] {
        fs::write(release_at(&base, label), b"release").unwrap();
    }
    assert_phase(&wait_output(a), "slot-a");
    assert_phase(&wait_output(d), "slot-d");
    assert_phase(&wait_output(e), "slot-e");
    for slot in 1..=3u16 {
        assert!(
            board_dir.join(format!("slot-{slot}.lock")).is_file(),
            "lock files stay as diagnostics"
        );
    }

    // Another Board in the same private data directory has its own namespace
    // and starts again at slot 1.
    let other = spawn_slot("slot-other", "other");
    wait_file(&ready_at(&base, "slot-other"));
    let ready_other = read_json(&ready_at(&base, "slot-other"));
    assert_eq!(ready_other["slot"], 1);
    assert_eq!(board_windows_dirs(&base).len(), 2);
    fs::write(release_at(&base, "slot-other"), b"release").unwrap();
    assert_phase(&wait_output(other), "slot-other");
}

#[tokio::test]
async fn multi_process_wake_ownership_survives_crash_and_releases() {
    if let Ok(phase) = std::env::var(PHASE_ENV) {
        run_child(&phase).await;
        return;
    }
    let temp = TempDir::new().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    for dir in ["workspace", "home", "state"] {
        fs::create_dir_all(base.join(dir)).unwrap();
    }
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::multi_process_wake_ownership_survives_crash_and_releases");

    let spawn = |phase: &str, label: &str, session: &str| {
        let instance = format!("window-{label}");
        spawn_child(
            &test,
            &base,
            phase,
            &[
                (LABEL_ENV, label),
                (SESSION_ENV, session),
                (INSTANCE_ENV, &instance),
            ],
        )
    };

    // Process A owns (board, session); process B only observes while A lives.
    let owner = spawn("wake-hold", "owner", "shared");
    wait_file(&ready_at(&base, "owner"));
    let owner_ready = read_json(&ready_at(&base, "owner"));
    assert_eq!(owner_ready["role"], "owner");
    let lock_path = PathBuf::from(owner_ready["path"].as_str().unwrap());
    assert!(lock_path.is_file());
    let observer = spawn("wake-observer", "observer", "shared");
    wait_file(&ready_at(&base, "observer"));
    let observer_ready = read_json(&ready_at(&base, "observer"));
    let lock_meta = read_json(&lock_path);
    assert_eq!(lock_meta["kind"], "wake");
    assert_eq!(lock_meta["instanceId"], "window-owner");
    assert_eq!(lock_meta["pid"], owner_ready["pid"]);
    assert_eq!(observer_ready["role"], "observer");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !base.join("state").join("observer.upgraded.json").exists(),
        "observer must not take over while the owner holds the OS lock"
    );

    // Different sessions under the same Board own independent wake locks.
    let beta = spawn("wake-hold", "beta", "beta");
    wait_file(&ready_at(&base, "beta"));
    assert_eq!(read_json(&ready_at(&base, "beta"))["role"], "owner");
    fs::write(release_at(&base, "beta"), b"release").unwrap();
    assert_phase(&wait_output(beta), "beta");

    // A same-session probe sees an observer while the owner is alive.
    let probe = spawn("wake-probe", "probe", "shared");
    assert_phase(&wait_output(probe), "probe");
    assert_eq!(read_json(&ready_at(&base, "probe"))["role"], "Observer");

    // Normal owner release lets the surviving observer upgrade promptly; the
    // lock file remains and its diagnostic metadata names the new owner.
    fs::write(release_at(&base, "owner"), b"release").unwrap();
    assert_phase(&wait_output(owner), "owner");
    let upgraded_path = base.join("state").join("observer.upgraded.json");
    wait_file(&upgraded_path);
    let upgraded = read_json(&upgraded_path);
    assert_eq!(upgraded["role"], "owner");
    assert_eq!(upgraded["path"], owner_ready["path"]);
    assert!(
        upgraded["elapsedMs"].as_u64().unwrap() < 2000,
        "takeover must be prompt: {upgraded}"
    );
    let lock_meta = read_json(&lock_path);
    assert_eq!(lock_meta["instanceId"], "window-observer");
    let probe = spawn("wake-probe", "probe2", "shared");
    assert_phase(&wait_output(probe), "probe2");
    assert_eq!(read_json(&ready_at(&base, "probe2"))["role"], "Observer");

    fs::write(release_at(&base, "observer"), b"release").unwrap();
    assert_phase(&wait_output(observer), "observer");
    let probe = spawn("wake-probe", "probe3", "shared");
    assert_phase(&wait_output(probe), "probe3");
    assert_eq!(read_json(&ready_at(&base, "probe3"))["role"], "Owner");

    // An abrupt crash without release must release the OS lock; a surviving
    // process can immediately acquire the same (board, session) ownership.
    let mut crashed = spawn("wake-crash", "crash", "crash-session");
    wait_file(&ready_at(&base, "crash"));
    let crash_ready = read_json(&ready_at(&base, "crash"));
    assert_eq!(crash_ready["role"], "owner");
    let crash_status = crashed.wait().expect("wait crashed owner");
    assert!(crash_status.success());
    let crash_lock = PathBuf::from(crash_ready["path"].as_str().unwrap());
    assert!(crash_lock.is_file(), "lock file must survive a crash");
    let successor = spawn("wake-probe", "successor", "crash-session");
    assert_phase(&wait_output(successor), "successor");
    assert_eq!(read_json(&ready_at(&base, "successor"))["role"], "Owner");

    // A session id that looks like a traversal attempt stays encoded inside
    // the private board-wake directory.
    let escaped = spawn("wake-probe", "escaped", "../../outside");
    assert_phase(&wait_output(escaped), "escaped");
    let escaped_ready = read_json(&ready_at(&base, "escaped"));
    assert_eq!(escaped_ready["role"], "Owner");
    let escaped_lock = PathBuf::from(escaped_ready["path"].as_str().unwrap());
    assert!(
        escaped_lock.starts_with(base.join("storage").join("board-wake")),
        "unsafe lock path: {}",
        escaped_lock.display()
    );
    assert!(!base.join("outside.lock").exists());
    assert!(!base.join("outside").exists());
}
