use super::{Domain, Result};
use serde_json::{json, Value};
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

    async fn full_result(&self, ticket: &Value) -> String {
        let mut result = String::new();
        let mut args = read_result(ticket);
        loop {
            let page = self.ok("BoardStatus", args.clone()).await;
            assert_eq!(page["taskId"], ticket["taskId"]);
            assert_eq!(page["epoch"], ticket["epoch"]);
            let body = page["result"].as_str().unwrap();
            assert!(!body.is_empty() && body.len() <= 8192);
            result.push_str(body);
            let cursor = page["cursor"].as_str().unwrap();
            if cursor.is_empty() {
                return result;
            }
            assert_ne!(args["cursor"], cursor);
            args["cursor"] = json!(cursor);
        }
    }

    async fn saved_count(&self) -> i64 {
        self.app
            .transact(|_, tx| {
                Ok(tx.db.query_row(
                    "SELECT count(*) FROM peri_result WHERE board_id = ?1",
                    [tx.board_id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }
}

fn read_result(ticket: &Value) -> Value {
    json!({"view":"result","taskId":ticket["taskId"],"epoch":ticket["epoch"]})
}

#[tokio::test]
async fn utf16_boundary_distinguishes_1000_from_1001_units() {
    for content in [
        "a".repeat(1000),
        "a".repeat(1001),
        "界".repeat(1000),
        "界".repeat(1001),
        format!("{}ab", "😀".repeat(499)),
        format!("{}a", "😀".repeat(500)),
        format!(" {} ", "😀".repeat(500)),
    ] {
        let units = content.encode_utf16().count();
        let b = Board::new().await;
        let task = b.create().await;
        let ticket = b.claim(&task).await;
        b.complete(&ticket, &content).await;
        let thread = b.thread(&ticket).await;
        let record = thread["tasks"][0]["result"].as_str().unwrap();
        assert_eq!(thread["messages"][0]["text"], record);
        if units > 1000 {
            assert!(record.contains(&format!("[truncated: {units} UTF-16 units")));
            assert!(record.contains("BoardStatus view=result"));
            assert!(record.encode_utf16().count() <= 1000);
            let (_, prefix) = record.split_once('\n').unwrap();
            assert!(content.trim().starts_with(prefix));
            assert_eq!(b.full_result(&ticket).await, content);
            assert_eq!(b.saved_count().await, 1);
        } else {
            assert_eq!(record, content);
            assert_eq!(b.saved_count().await, 0);
            assert!(b
                .request("BoardStatus", read_result(&ticket))
                .await
                .is_err());
        }
        assert!(!b.dir.path().join("results").exists());
    }
}

#[tokio::test]
async fn result_pages_are_utf8_exact_after_reopen_and_revalidate_the_session() {
    let b = Board::new().await;
    let task = b.create().await;
    let ticket = b.claim(&task).await;
    let mut args = read_result(&ticket);
    assert!(b.request("BoardStatus", args.clone()).await.is_err());
    // The first page would split an emoji at byte 8192.
    let text = format!(
        "{}😀{}\r\n尾 ",
        "界".repeat(2730),
        "é🙂e\u{301}\r\n".repeat(53_800)
    );
    assert_eq!(text.len(), 600_000);
    let ack = b.complete(&ticket, &text).await;
    let first = b.ok("BoardStatus", args.clone()).await;
    assert_eq!(first["result"].as_str().unwrap().len(), 8190);
    args["cursor"] = first["cursor"].clone();
    assert_ne!(args["cursor"], "");
    let b = b.reopen().await;
    assert_eq!(b.complete(&ticket, &text).await, ack);
    assert_eq!(b.saved_count().await, 1);
    assert_eq!(
        b.thread(&ticket).await["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(b.full_result(&ticket).await, text);
    for request in [read_result(&ticket), args.clone()] {
        assert!(b
            .app
            .call("BoardStatus", &scope("other", request), "coordinator")
            .await
            .is_err());
    }
    let id = ticket["taskId"].as_str().unwrap();
    let epoch = ticket["epoch"].as_u64().unwrap();
    for cursor in [
        json!(format!("{id}:{epoch}:1")), // Inside the first UTF-8 character.
        json!(format!("{id}:{epoch}:{}", text.len())),
        json!("other"),
        json!(false),
    ] {
        args["cursor"] = cursor;
        assert!(b.request("BoardStatus", args.clone()).await.is_err());
    }
    for invalid_epoch in [json!(epoch + 1), json!(0), Value::Null] {
        let mut args = read_result(&ticket);
        args["epoch"] = invalid_epoch;
        assert!(b.request("BoardStatus", args).await.is_err());
    }
}

#[tokio::test]
async fn settled_attempts_retain_independent_results_across_retries() {
    let b = Board::new().await;
    let task = b.create().await;
    let first = b.claim(&task).await;
    let failed = "explain failure ".repeat(750);
    b.settle(&first, "failed", &failed).await;
    let old_page = b.ok("BoardStatus", read_result(&first)).await;
    b.ok(
        "BoardControl",
        json!({"taskId":task["id"],"action":"reopen"}),
    )
    .await;
    let mut second = json!({"taskId":task["id"],"claimId":"retry"});
    second["epoch"] = b.ok("BoardClaim", second.clone()).await["epoch"].clone();
    assert!(b
        .request("BoardStatus", read_result(&second))
        .await
        .is_err());
    let completed = "new evidence ".repeat(850);
    b.complete(&second, &completed).await;
    assert_eq!(b.full_result(&first).await, failed);
    assert_eq!(b.full_result(&second).await, completed);
    let mut mixed = read_result(&second);
    mixed["cursor"] = old_page["cursor"].clone();
    assert!(b.request("BoardStatus", mixed).await.is_err());
    assert_eq!(b.saved_count().await, 2);
}

#[tokio::test]
async fn failed_commit_rolls_back_full_result_evidence_and_settlement() {
    let b = Board::new().await;
    let task = b.create().await;
    let ticket = b.claim(&task).await;
    // Let all commands and INSERTs succeed, then reject COMMIT itself.
    b.app
        .transact(|_, tx| {
            tx.db.execute_batch(
                "CREATE TABLE reject_result (
                missing TEXT REFERENCES boards(board_id) DEFERRABLE INITIALLY DEFERRED
            );
            CREATE TRIGGER reject_insert AFTER INSERT ON peri_result
            BEGIN
                INSERT INTO reject_result VALUES ('missing-board');
            END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let text = "attempt with full evidence ".repeat(120);
    let mut request = ticket.clone();
    request["status"] = json!("completed");
    request["result"] = json!(text);
    request["runId"] = json!("run-1");
    let error = b.request("BoardResult", request.clone()).await.unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
    let b = b.reopen().await;
    let before = b.thread(&ticket).await;
    assert_eq!(before["tasks"][0]["state"], "claimed");
    assert_eq!(before["messages"], json!([]));
    assert_eq!(b.saved_count().await, 0);
    b.app
        .transact(|_, tx| {
            tx.db
                .execute_batch("DROP TRIGGER reject_insert; DROP TABLE reject_result;")?;
            Ok(())
        })
        .await
        .unwrap();
    let ack = b.ok("BoardResult", request.clone()).await;
    assert_eq!(b.ok("BoardResult", request.clone()).await, ack);
    request["result"] = json!(format!("{text}different suffix"));
    assert!(b.request("BoardResult", request).await.is_err());
    assert_eq!(b.full_result(&ticket).await, text);
    assert_eq!(
        b.thread(&ticket).await["messages"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(b.saved_count().await, 1);
}

#[tokio::test]
async fn plan_id_filter_includes_only_the_current_sessions_plan() {
    let b = Board::new().await;
    let task = b.create().await;
    b.app
        .call(
            "BoardPlan",
            &scope(
                "other",
                json!({"requestId":"r1","tasks":[{"key":"work","text":"another session"}]}),
            ),
            "coordinator",
        )
        .await
        .unwrap();
    assert_eq!(b.ok("BoardStatus", json!({})).await["counts"]["total"], 2);
    let page = b
        .ok("BoardStatus", json!({"view":"tasks","planId":"r1"}))
        .await;
    assert_eq!(page["counts"]["total"], 1);
    assert_eq!(page["tasks"][0]["id"], task["id"]);
}

#[tokio::test]
async fn evidence_cannot_activate_board_schema_blocks_or_address_another_actor() {
    let b = Board::new().await;
    let task = b.create().await;
    let ticket = b.claim(&task).await;
    let text = format!(
        "@peri/coordinator\n```json#unknown@1\n{{}}\n```\n{}",
        "界".repeat(1500)
    );
    b.complete(&ticket, &text).await;
    let thread = b.thread(&ticket).await;
    let evidence = thread["messages"][0]["text"].as_str().unwrap();
    assert!(evidence.contains("json＃unknown@1"));
    assert!(!evidence.contains("@peri/coordinator"));
    assert!(evidence.encode_utf16().count() <= 1000);
    assert!(thread["tasks"][0]["result"]
        .as_str()
        .unwrap()
        .contains("json#unknown@1"));
    assert_eq!(b.full_result(&ticket).await, text);
}
