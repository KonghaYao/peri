//! 会话选择参数的进程级校验：非法组合必须在启动会话/模型之前以参数错误退出。
//!
//! 只覆盖已确认的最小拒绝集：无值 `-r`、`-p -r`、`-c -r`。其余会话参数保持现状。

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const SESSION_ID: &str = "550e8400-e29b-41d4-a716-446655440000";

fn run_peri(home: &Path, cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_peri"))
        .current_dir(cwd)
        .env("HOME", home)
        .env_remove("PERI_CONFIG_FILE")
        .env_remove("PERI_META_TEST_INTERNAL_ERROR")
        .args(args)
        .output()
        .expect("run peri: isolated fixture workspace must remain accessible")
}

fn assert_argument_error(output: &Output, fragments: &[&str]) {
    assert_eq!(
        output.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    for fragment in fragments {
        assert!(
            stderr.contains(fragment),
            "missing {fragment:?} in stderr: {stderr}"
        );
    }
}

fn assert_no_session_database(home: &Path) {
    assert!(
        !home.join(".peri/threads/threads.db").exists(),
        "参数校验必须在建立会话库之前失败"
    );
}

#[test]
fn resume_without_value_exits_with_argument_error() {
    let home = TempDir::new().expect("resume without value exits with argument error: fixture parameters must construct a valid value");
    let cwd = TempDir::new().expect("resume without value exits with argument error: fixture parameters must construct a valid value");
    let output = run_peri(home.path(), cwd.path(), &["-r"]);
    assert_argument_error(&output, &["--resume", "session ID"]);
    assert_no_session_database(home.path());
}

#[test]
fn print_mode_rejects_resume_before_startup() {
    let home = TempDir::new().expect(
        "print mode rejects resume before startup: fixture parameters must construct a valid value",
    );
    let cwd = TempDir::new().expect(
        "print mode rejects resume before startup: fixture parameters must construct a valid value",
    );
    let output = run_peri(home.path(), cwd.path(), &["-p", "-r", SESSION_ID]);
    assert_argument_error(&output, &["print", "--resume"]);
    assert_no_session_database(home.path());
}

#[test]
fn continue_and_resume_conflict_exits_with_argument_error() {
    let home = TempDir::new().expect("continue and resume conflict exits with argument error: fixture parameters must construct a valid value");
    let cwd = TempDir::new().expect("continue and resume conflict exits with argument error: fixture parameters must construct a valid value");
    let output = run_peri(home.path(), cwd.path(), &["-c", "-r", SESSION_ID]);
    assert_argument_error(&output, &["--continue", "--resume"]);
    assert_no_session_database(home.path());
}

#[test]
fn session_export_rejects_invalid_id_before_opening_either_store() {
    let home = TempDir::new().expect("isolated export home");
    let output = run_peri(
        home.path(),
        home.path(),
        &["--db-path", "missing.db", "session", "export", "latest"],
    );
    assert_argument_error(&output, &["UUID"]);
    assert!(!home.path().join("missing.db").exists());
    assert_no_session_database(home.path());
}

#[test]
fn session_export_never_injects_workspace_settings_into_the_locator() {
    let home = TempDir::new().expect("isolated export home");
    let settings_dir = home.path().join(".peri");
    std::fs::create_dir(&settings_dir).expect("create isolated settings directory");
    std::fs::write(
        settings_dir.join("settings.json"),
        r#"{"env":{"PERI_EXPORT_FIXTURE_STORE":"missing-should-not-open.db"}}"#,
    )
    .expect("write isolated settings");
    let output = Command::new(env!("CARGO_BIN_EXE_peri"))
        .current_dir(home.path())
        .env("HOME", home.path())
        .env_remove("PERI_CONFIG_FILE")
        .env_remove("PERI_EXPORT_FIXTURE_STORE")
        .args([
            "--session-store",
            "env:PERI_EXPORT_FIXTURE_STORE",
            "session",
            "export",
            SESSION_ID,
            "-o",
            "case.jsonl",
        ])
        .output()
        .expect("start isolated export");
    assert!(!output.status.success());
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("PERI_EXPORT_FIXTURE_STORE"),
        "{diagnostic}"
    );
    assert!(
        !diagnostic.contains("missing-should-not-open.db"),
        "{diagnostic}"
    );
    assert!(!home.path().join("case.jsonl").exists());
    assert_no_session_database(home.path());
}

#[test]
fn session_export_writes_hidden_child_history_and_refuses_overwrite() {
    use peri_acp_types::messages::BaseMessage;
    use peri_acp_types::store::ThreadStore;
    use peri_acp_types::thread::ThreadMeta;
    use peri_resources::sessions::SqliteThreadStore;

    // Make the database writer's machine identity local to the fixture process.
    const TEST: &str = "session_export_writes_hidden_child_history_and_refuses_overwrite";
    let dir = TempDir::new().expect("isolated export home");
    if std::env::var("PERI_ENV_STYLE_FIXTURE").as_deref() != Ok(TEST) {
        let child = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env("PERI_ENV_STYLE_FIXTURE", TEST)
            .env("PERI_MACHINE_ID", SESSION_ID)
            .env("HOME", dir.path())
            .output()
            .expect("launch session export fixture");
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&child.stderr),
        );
        return;
    }

    let db = dir.path().join("threads.db");
    let child_id = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("session fixture runtime")
        .block_on(async {
            let store = SqliteThreadStore::try_new(&db)
                .await
                .expect("fixture database");
            let mut root = ThreadMeta::new_at(
                dir.path().display().to_string(),
                std::time::SystemTime::UNIX_EPOCH,
            );
            root.id = SESSION_ID.to_owned();
            root.config = Some("private_config_fixture".to_owned());
            store.create_thread(root).await.expect("root");
            let mut child = ThreadMeta::new_at(
                dir.path().display().to_string(),
                std::time::SystemTime::UNIX_EPOCH,
            );
            child.parent_thread_id = Some(SESSION_ID.to_owned());
            child.hidden = true;
            let id = store.create_thread(child).await.expect("hidden child");
            store
                .append_messages(&id, &[BaseMessage::human("child fixture body")])
                .await
                .expect("child history");
            store.close().await;
            id
        });
    let args = [
        "--db-path",
        "threads.db",
        "session",
        "export",
        SESSION_ID,
        "--output",
        "case.jsonl",
    ];
    let result = run_peri(dir.path(), dir.path(), &args);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report = String::from_utf8_lossy(&result.stdout);
    assert!(
        report.contains("case.jsonl") && report.contains("1 个子会话"),
        "{report}"
    );
    assert!(!report.contains("child fixture body"));
    let output = dir.path().join("case.jsonl");
    let original = std::fs::read_to_string(&output).expect("published JSONL");
    assert!(!original.contains("private_config_fixture"));
    let rows: Vec<serde_json::Value> = original
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSONL record"))
        .collect();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["root_id"], SESSION_ID);
    assert_eq!(rows[1]["id"], SESSION_ID);
    assert_eq!(rows[2]["id"], child_id);
    assert_eq!(rows[2]["hidden"], true);
    assert_eq!(rows[3]["thread_id"], child_id);
    assert!(
        rows[3]["content"]
            .as_str()
            .is_some_and(|v| v.contains("child fixture body"))
    );
    assert_eq!(rows[4]["type"], "end");
    assert_eq!(rows[4]["messages"], 1);
    let retry = run_peri(dir.path(), dir.path(), &args);
    assert!(!retry.status.success());
    assert_eq!(
        std::fs::read_to_string(&output).expect("preserved export"),
        original
    );
    assert_no_session_database(dir.path());
}
