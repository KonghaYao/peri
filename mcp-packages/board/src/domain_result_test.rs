use super::{Domain, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct Board {
    app: Domain,
    dir: TempDir,
}

fn scope(session: &str, mut request: Value) -> Value {
    request["_session"] = json!(session);
    request["_employees"] = json!(["alice", "bob"]);
    request
}

impl Board {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let app = Domain::open(dir.path()).await.unwrap();
        Self { app, dir }
    }

    async fn reopen(self) -> Self {
        let Self { app, dir } = self;
        app.shutdown().await.unwrap();
        drop(app);
        let app = Domain::open(dir.path()).await.unwrap();
        Self { app, dir }
    }

    async fn request(&self, name: &str, args: Value) -> Result<Value> {
        self.app
            .call(name, &scope("primary", args), "coordinator")
            .await
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        self.request(name, args).await.unwrap()
    }

    async fn create(&self) -> Value {
        let tasks = self
            .ok(
                "BoardPlan",
                json!({"requestId":"r1","tasks":[{"key":"work","text":"deliver"}]}),
            )
            .await["tasks"]
            .take();
        tasks[0].clone()
    }

    async fn claim(&self, task: &Value) -> Value {
        let mut req = json!({"taskId":task["id"],"claimId":format!("claim-{}",task["id"])});
        let lease = self.ok("BoardClaim", req.clone()).await;
        req["epoch"] = lease["epoch"].clone();
        req
    }

    async fn settle(&self, ticket: &Value, status: &str, result: &str) -> Value {
        let mut request = ticket.clone();
        request["runId"] = json!("run-1");
        request["status"] = json!(status);
        request["result"] = json!(result);
        self.ok("BoardResult", request).await
    }

    async fn complete(&self, ticket: &Value, result: &str) -> Value {
        self.settle(ticket, "completed", result).await
    }

    async fn thread(&self, ticket: &Value) -> Value {
        self.ok(
            "BoardStatus",
            json!({"view":"thread","taskId":ticket["taskId"]}),
        )
        .await
    }

    fn results_dir(&self) -> PathBuf {
        self.dir.path().join("results")
    }
}

fn saved_path(record: &str) -> PathBuf {
    let marker = record.split_once('\n').map_or(record, |(marker, _)| marker);
    let location = marker
        .split_once("full result saved to ")
        .expect("marker must include the file location")
        .1
        .strip_suffix(']')
        .expect("marker must close");
    PathBuf::from(location)
}

#[tokio::test]
async fn utf16_boundary_distinguishes_1000_from_1001_units() {
    let cases = [
        ("a".repeat(1000), false),
        ("a".repeat(1001), true),
        ("界".repeat(1000), false),
        ("界".repeat(1001), true),
        (format!("{}ab", "😀".repeat(499)), false),
        (format!("{}a", "😀".repeat(500)), true),
    ];
    for (content, over_limit) in cases {
        let units = content.encode_utf16().count();
        assert_eq!(over_limit, units > 1000);
        let b = Board::new().await;
        let task = b.create().await;
        let ticket = b.claim(&task).await;
        b.complete(&ticket, &content).await;
        let thread = b.thread(&ticket).await;
        let record = thread["tasks"][0]["result"].as_str().unwrap();
        assert_eq!(thread["messages"][0]["text"], record);
        if over_limit {
            assert!(record.contains("[truncated:"), "{record}");
            assert!(record.contains("full result saved to "), "{record}");
            assert!(record.encode_utf16().count() <= 1000);
            assert_eq!(record.chars().filter(|c| *c == '\n').count(), 1);
            assert_eq!(
                std::fs::read_to_string(saved_path(record)).unwrap(),
                content
            );
        } else {
            assert_eq!(record, content);
            assert!(!b.results_dir().exists());
        }
    }
}

#[tokio::test]
async fn oversized_result_is_persisted_verbatim_and_recorded_with_path_and_prefix() {
    let content = format!("prefix-界-😀-{}", "x".repeat(1100));
    let units = content.encode_utf16().count();
    assert!(units > 1000);
    let b = Board::new().await;
    let task = b.create().await;
    let task_id = task["id"].as_str().unwrap().to_owned();
    let ticket = b.claim(&task).await;
    let epoch = ticket["epoch"].as_u64().unwrap();
    let claim_id = ticket["claimId"].as_str().unwrap();
    b.complete(&ticket, &content).await;

    let thread = b.thread(&ticket).await;
    assert_eq!(thread["tasks"][0]["state"], "completed");
    let record = thread["tasks"][0]["result"].as_str().unwrap();
    assert_eq!(thread["messages"][0]["text"], record);
    assert!(record.encode_utf16().count() <= 1000);
    assert!(
        record.contains(&format!("{units} UTF-16 units")),
        "{record}"
    );
    let (marker, prefix) = record
        .split_once('\n')
        .expect("record must contain marker and prefix");
    assert!(marker.starts_with("[truncated: "), "{marker}");
    assert!(!prefix.is_empty());
    assert!(content.trim().starts_with(prefix));
    assert!(
        prefix.encode_utf16().count() > 400,
        "prefix too short: {prefix}"
    );

    let path = saved_path(record);
    assert!(path.is_absolute(), "{path:?}");
    assert_eq!(path.parent().unwrap(), b.results_dir());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    let name = path.file_name().unwrap().to_string_lossy();
    let claim_key = super::key(&["primary", claim_id]);
    assert!(name.contains(&task_id), "{name}");
    assert!(name.contains(&format!("epoch-{epoch}")), "{name}");
    assert!(name.contains(&claim_key), "{name}");
}

#[test]
fn long_absolute_path_falls_back_to_board_relative_location() {
    let board_dir = std::env::temp_dir()
        .join("a".repeat(220))
        .join("b".repeat(220));
    let name = "task-1-epoch-1-claim.txt";
    let path = board_dir.join("results").join(name);
    assert!(path.is_absolute(), "{path:?}");
    assert!(
        path.to_string_lossy().encode_utf16().count() > super::results::MAX_PATH_UTF16,
        "{path:?}"
    );
    let location = super::results::display_path(&path, &board_dir, super::results::MAX_PATH_UTF16);
    let relative = Path::new(&location);
    assert!(!relative.is_absolute(), "{location}");
    assert_eq!(relative, Path::new("results").join(name));
}

#[test]
fn long_absolute_path_outside_board_falls_back_to_file_name() {
    let board_dir = std::env::temp_dir().join("a".repeat(220)).join("board");
    let path = std::env::temp_dir()
        .join("b".repeat(220))
        .join("c".repeat(220))
        .join("task-9-epoch-2-claim.txt");
    assert!(
        path.to_string_lossy().encode_utf16().count() > super::results::MAX_PATH_UTF16,
        "{path:?}"
    );
    let location = super::results::display_path(&path, &board_dir, super::results::MAX_PATH_UTF16);
    assert_eq!(location, "task-9-epoch-2-claim.txt");
}

#[tokio::test]
async fn record_uses_board_relative_location_when_absolute_path_exceeds_limit() {
    let dir = tempfile::tempdir().unwrap();
    let files = super::journal::ProjectFiles::open(dir.path())
        .await
        .unwrap();
    let content = format!("long-path {}", "q".repeat(1100));
    let units = content.encode_utf16().count();
    let record =
        super::results::record_with_path_limit(&files, "7", "claim-key", 2, &content, 1).await;
    assert!(record.encode_utf16().count() <= 1000, "{record}");
    assert!(
        record.contains(&format!("{units} UTF-16 units")),
        "{record}"
    );
    let location = saved_path(&record);
    assert!(!location.is_absolute(), "{location:?}");
    assert_eq!(location.parent(), Some(Path::new("results")));
    assert_eq!(
        location.file_name().unwrap(),
        "task-7-epoch-2-claim-key.txt"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(&location)).unwrap(),
        content
    );
}

#[tokio::test]
async fn persistence_failure_degrades_to_explicit_marker_with_prefix() {
    let b = Board::new().await;
    let task = b.create().await;
    let ticket = b.claim(&task).await;
    std::fs::write(b.results_dir(), b"not a directory").unwrap();
    let content = format!("summary-prefix {}", "y".repeat(1100));
    let units = content.encode_utf16().count();
    b.complete(&ticket, &content).await;

    let thread = b.thread(&ticket).await;
    assert_eq!(thread["tasks"][0]["state"], "completed");
    let record = thread["tasks"][0]["result"].as_str().unwrap();
    assert_eq!(thread["messages"][0]["text"], record);
    assert!(record.contains("[truncated:"), "{record}");
    assert!(record.contains("persistence failed"), "{record}");
    assert!(
        record.contains(&format!("{units} UTF-16 units")),
        "{record}"
    );
    assert!(record.contains("summary-prefix"), "{record}");
    assert!(!record.contains("full result saved to"), "{record}");
    assert!(record.encode_utf16().count() <= 1000);
}

#[tokio::test]
async fn replay_and_crash_recovery_keep_one_file_and_the_same_record() {
    let b = Board::new().await;
    let task = b.create().await;
    let ticket = b.claim(&task).await;
    let content = format!("replay-exact {}", "z".repeat(1200));
    let before = b.app.files.read().await.unwrap();
    let first = b.complete(&ticket, &content).await;
    let thread = b.thread(&ticket).await;
    let record = thread["tasks"][0]["result"].as_str().unwrap().to_owned();
    let path = saved_path(&record);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);

    assert_eq!(b.complete(&ticket, &content).await, first);
    let thread = b.thread(&ticket).await;
    assert_eq!(thread["messages"].as_array().unwrap().len(), 1);
    assert_eq!(thread["tasks"][0]["result"], record);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);

    let after = b.app.files.read().await.unwrap();
    let mut crashed = before;
    crashed.claims.values_mut().next().unwrap().settlement =
        after.claims.values().next().unwrap().settlement.clone();
    b.app.files.write(&crashed).await.unwrap();
    let b = b.reopen().await;
    assert_eq!(b.complete(&ticket, &content).await, first);
    let thread = b.thread(&ticket).await;
    assert_eq!(thread["messages"].as_array().unwrap().len(), 1);
    assert_eq!(thread["tasks"][0]["result"], record);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    let files: Vec<_> = std::fs::read_dir(b.results_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files, vec![path]);
}
