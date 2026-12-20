use super::*;
use std::path::Path;
use std::time::Duration;

async fn fixture(dir: &Path) -> Result<(Domain, Factory, Value)> {
    let board = Domain::open(dir).await?;
    let mut factory = Factory::open(&board).await?;
    factory
        .members(&board, &json!({"action":"add", "profile":"alice"}))
        .await?;
    let plan = board
        .call(
            "BoardPlan",
            &json!({"_session":"session","_employees":["alice"], "channel":"work/docs",
        "requestId":"docs", "tasks":[{"key":"write","text":"document the library"}]}),
            COORDINATOR,
        )
        .await?;
    let request = json!({"_session":"session","taskId":plan["tasks"][0]["id"],"requestId":"question","text":"Check the introduction?"});
    Ok((board, factory, request))
}

async fn deliveries(factory: &mut Factory, board: &Domain) -> Result<Vec<Value>> {
    let mut page = json!({"deliveries":[]});
    factory.poll(board, "session", &mut page).await?;
    Ok(serde_json::from_value(page["deliveries"].take())?)
}

async fn watcher_queue(board: &Domain) -> Result<Vec<Value>> {
    board
        .transact(|_, tx| {
            let body: Vec<u8> = tx.db.query_row(
                "SELECT body FROM board_state WHERE board_id=?1",
                [tx.board_id],
                |row| row.get(0),
            )?;
            let state: Value = serde_json::from_slice(&body)?;
            Ok(state["extra"]["watch"]["queue"]
                .as_array()
                .cloned()
                .unwrap_or_default())
        })
        .await
}

#[tokio::test]
async fn watcher_inbox_and_project_events_share_one_durable_delivery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut factory, request) = fixture(temp.path()).await?;
    let mut watch = json!({"action":"watch","profile":"alice","channel":"work/docs --all"});
    assert!(factory.members(&board, &watch).await.is_err());
    watch["channel"] = json!("work/docs");
    factory.members(&board, &watch).await?;
    factory.post(&board, &request, HUMAN, false).await?;
    let found = deliveries(&mut factory, &board).await?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["actor"], "alice");
    assert!(factory.receipts.feeds.inboxes["alice"] > 0);
    assert_eq!(
        board.principal().get("/watchers/matches").await?["matches"],
        json!([])
    );
    let mut factory = Factory::open(&board).await?;
    assert_eq!(found, deliveries(&mut factory, &board).await?);
    let ack = json!({"id":found[0]["id"],"reply":"@alice The introduction is accurate."});
    factory.ack(&board, "session", &ack).await?;
    board
        .transact(|_, tx| {
            tx.db.execute(
                "UPDATE peri_feed SET event_cursor='0' WHERE board_id=?1",
                [tx.board_id],
            )?;
            tx.db.execute(
                "UPDATE peri_member SET inbox_cursor=0 WHERE board_id=?1",
                [tx.board_id],
            )?;
            Ok(())
        })
        .await?;
    assert!(deliveries(&mut factory, &board).await?.is_empty());
    assert_ne!(factory.receipts.cursor, "0");
    assert!(factory.receipts.feeds.inboxes["alice"] > 0);
    let mut report = request;
    report["requestId"] = json!("evidence");
    report["text"] = json!("@alice PASS");
    factory.post(&board, &report, COORDINATOR, true).await?;
    assert!(deliveries(&mut factory, &board).await?.is_empty());
    factory
        .members(&board, &json!({"action":"unwatch","profile":"alice"}))
        .await?;
    report["requestId"] = json!("other");
    report["text"] = json!("Please inspect again");
    factory.post(&board, &report, COORDINATOR, false).await?;
    assert!(deliveries(&mut factory, &board).await?.is_empty());
    board.shutdown().await
}

#[tokio::test]
async fn single_reminder_deduplicates_and_never_revives_removed_profiles() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut factory, mut request) = fixture(temp.path()).await?;
    request["delaySeconds"] = json!(1);
    assert!(factory
        .post(&board, &request, COORDINATOR, false)
        .await
        .is_err());
    request["text"] = json!("@alice Check the introduction?");
    assert!(factory.post(&board, &request, HUMAN, false).await.is_err());
    let receipt = factory.post(&board, &request, COORDINATOR, false).await?;
    assert!(receipt["scheduleId"].is_string());
    assert_eq!(
        receipt["scheduleId"],
        factory.post(&board, &request, COORDINATOR, false).await?["scheduleId"]
    );
    factory
        .members(&board, &json!({"action":"remove","profile":"alice"}))
        .await?;
    factory
        .members(&board, &json!({"action":"add","profile":"alice"}))
        .await?;
    request["requestId"] = json!("current");
    factory.post(&board, &request, COORDINATOR, false).await?;
    let mut current = Vec::new();
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        current = deliveries(&mut factory, &board).await?;
        if !current.is_empty() {
            break;
        }
    }
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["actor"], "alice");
    let history = board.client(COORDINATOR).get("/schedules?all=1").await?;
    assert_eq!(history["schedules"].as_array().unwrap().len(), 2);
    assert_eq!(history["schedules"][0]["sent"], 1);
    assert_eq!(history["schedules"][1]["sent"], 1);
    board.shutdown().await
}

#[tokio::test]
async fn watcher_or_inbox_alone_recovers_a_missing_project_notification() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut factory, mut request) = fixture(temp.path()).await?;
    factory
        .members(
            &board,
            &json!({"action":"watch","profile":"alice","channel":"work/docs"}),
        )
        .await?;
    let mut factory = Factory::open(&board).await?;

    // Pull only native watcher matches, withholding both other feeds.
    let first = factory.post(&board, &request, HUMAN, false).await?;
    let first_id = format!("message:{}:alice", field(&first, "id")?);
    factory.take_matches(&board).await?;
    assert!(Factory::open(&board).await?.is_pending(&first_id));
    factory
        .ack(&board, "session", &json!({"id":first_id,"reply":"Done."}))
        .await?;

    // Pull the actor's private inbox directly. A delayed watcher match and
    // replayed project events must not duplicate this delivery.
    request["requestId"] = json!("second");
    request["text"] = json!("Has this been confirmed?");
    let second = factory.post(&board, &request, HUMAN, false).await?;
    let second_id = format!("message:{}:alice", field(&second, "id")?);
    factory.take_inboxes(&board, true).await?;
    assert!(factory.receipts.pending.contains_key(&second_id));
    assert_eq!(deliveries(&mut factory, &board).await?.len(), 1);
    factory
        .ack(
            &board,
            "session",
            &json!({"id":second_id,"reply":"Confirmed."}),
        )
        .await?;
    assert!(deliveries(&mut factory, &board).await?.is_empty());
    board.shutdown().await
}

#[test]
fn only_addressed_profiles_receive_mentions() {
    let text = "mail@alice.org `@alice` @bob. @[local:user:peri+ada] @[local:user:other+alice]";
    assert_eq!(
        Factory::mentions(text).collect::<Vec<_>>(),
        ["bob", "ada", "local:user:other+alice"]
    );
}

#[tokio::test]
async fn failed_ack_rolls_back_native_reply_and_is_retryable_after_reopen() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut factory, mut request) = fixture(temp.path()).await?;
    request["text"] = json!("@alice Review the introduction");
    let task = field(&request, "taskId")?;
    factory.post(&board, &request, HUMAN, false).await?;
    let found = deliveries(&mut factory, &board).await?;
    assert_eq!(found.len(), 1);
    let ack = json!({"id":found[0]["id"], "reply":"Looks good."});
    assert!(factory.ack(&board, "other", &ack).await.is_err());
    board
        .transact(|_, tx| {
            tx.db.execute_batch(
                "CREATE TEMP TRIGGER reject_ack BEFORE UPDATE OF state ON peri_delivery
                 WHEN NEW.state='acked' BEGIN SELECT RAISE(ABORT,'reject ack'); END;",
            )?;
            Ok(())
        })
        .await?;
    let error = factory.ack(&board, "session", &ack).await.unwrap_err();
    assert!(error.to_string().contains("reject ack"), "{error}");
    factory.refresh_if_needed(&board).await?;
    assert_eq!(deliveries(&mut factory, &board).await?, found);
    let thread = board.client(COORDINATOR).thread(task).await?;
    assert_eq!(thread.replies.len(), 1);
    board.shutdown().await?;

    let board = Domain::open(temp.path()).await?;
    let mut factory = Factory::open(&board).await?;
    assert_eq!(deliveries(&mut factory, &board).await?, found);
    factory.ack(&board, "session", &ack).await?;
    let mut reopened = Factory::open(&board).await?;
    reopened.ack(&board, "session", &ack).await?;
    assert!(deliveries(&mut reopened, &board).await?.is_empty());
    let thread = board.client(COORDINATOR).thread(task).await?;
    assert_eq!(thread.replies.len(), 2);
    let answer = thread.replies.last().unwrap();
    assert_eq!(answer.text, "Looks good.");
    assert_eq!(answer.by.profile.as_deref(), Some("alice"));
    board.shutdown().await
}

#[tokio::test]
async fn watch_change_and_scan_queue_survive_reopen_within_their_board() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut factory, _) = fixture(temp.path()).await?;
    factory
        .members(&board, &json!({"action":"add","profile":"bob"}))
        .await?;
    factory
        .members(
            &board,
            &json!({"action":"watch","profile":"alice","channel":"work/docs"}),
        )
        .await?;
    let mut next = factory.receipts.clone();
    next.feeds
        .scan
        .extend(["alice".to_owned(), "bob".to_owned()]);
    factory.save(&board, next).await?;
    let mut next = factory.receipts.clone();
    next.feeds.scan.rotate_left(1);
    next.feeds.watch("alice", Some("work/other"))?;
    factory.save(&board, next).await?;
    let other = Domain::bind(&temp.path().join("board.sqlite"), "other").await?;
    let other_factory = Factory::open(&other).await?;
    assert!(other_factory.receipts.employees.is_empty());
    assert!(other_factory.receipts.feeds.watches.is_empty());
    other.shutdown().await?;
    board.shutdown().await?;

    let board = Domain::open(temp.path()).await?;
    let reopened = Factory::open(&board).await?;
    let feeds = &reopened.receipts.feeds;
    assert_eq!(feeds.watches["alice"].channel, "work/other");
    assert_eq!(feeds.scan, ["bob", "alice"]);
    let follows = board.client("alice").get("/me/inbox/follows").await?;
    assert_eq!(follows["follows"].as_array().unwrap().len(), 1);
    assert_eq!(follows["follows"][0]["channel"], "work/other");
    board.shutdown().await
}

#[tokio::test]
async fn registration_failure_leaves_neither_native_follow_nor_private_watch() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut factory, _) = fixture(temp.path()).await?;
    let watch = json!({"action":"watch","profile":"alice","channel":"work/docs"});
    let generation = factory.receipts.feeds.generation;
    let registry = board.principal().get("/watchers").await?;
    let follows = board.client("alice").get("/me/inbox/follows").await?;
    // Fail only after the SDK accepted both the registration and follow.
    board
        .transact(|_, tx| {
            tx.db.execute_batch(
                "CREATE TEMP TRIGGER reject_watch BEFORE UPDATE OF watch_channel ON peri_member
             WHEN NEW.watch_channel IS NOT NULL BEGIN SELECT RAISE(ABORT,'reject watch'); END;",
            )?;
            Ok(())
        })
        .await?;
    let error = factory.members(&board, &watch).await.unwrap_err();
    assert!(error.to_string().contains("reject watch"), "{error}");
    assert!(factory.receipts.feeds.watches.is_empty());
    assert_eq!(factory.receipts.feeds.generation, generation);
    board.shutdown().await?;

    let board = Domain::open(temp.path()).await?;
    let mut factory = Factory::open(&board).await?;
    assert!(factory.receipts.feeds.watches.is_empty());
    assert_eq!(factory.receipts.feeds.generation, generation);
    assert_eq!(board.principal().get("/watchers").await?, registry);
    assert_eq!(
        board.client("alice").get("/me/inbox/follows").await?,
        follows
    );
    factory.members(&board, &watch).await?;
    assert_eq!(factory.receipts.feeds.generation, generation + 1);
    factory
        .members(&board, &json!({"action":"remove","profile":"alice"}))
        .await?;
    assert_eq!(
        board.client("alice").get("/me/inbox/follows").await?,
        follows
    );
    assert!(Factory::open(&board).await?.receipts.employees.is_empty());
    board.shutdown().await
}

#[tokio::test]
async fn independent_factories_merge_receipts_without_loss_or_duplication() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut left, mut request) = fixture(temp.path()).await?;
    let mut right = Factory::open(&board).await?;
    left.members(&board, &json!({"action":"add","profile":"bob"}))
        .await?;
    left.members(
        &board,
        &json!({"action":"watch","profile":"alice","channel":"work/docs"}),
    )
    .await?;
    request["text"] = json!("@alice @bob Check the introduction?");
    left.post(&board, &request, HUMAN, false).await?;
    let mut page = json!({"deliveries":[]});
    left.poll(&board, "session", &mut page).await?;
    let delivered = page["deliveries"].as_array().unwrap().clone();
    assert_eq!(delivered.len(), 2);
    let id_for = |actor: &str| -> String {
        delivered.iter().find(|d| d["actor"] == actor).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let alice_id = id_for("alice");
    let bob_id = id_for("bob");

    // The second factory had not observed the roster, watch or pending rows.
    let mut right_page = json!({"deliveries":[]});
    right.poll(&board, "session", &mut right_page).await?;
    let same: Vec<_> = right_page["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(same.len(), 2);
    assert!(same.contains(&alice_id) && same.contains(&bob_id));

    // Keep a stale snapshot while another factory also keeps the old pending
    // row in memory, then let the first factory acknowledge it.
    let mut stale_poll = Factory::open(&board).await?;
    assert!(stale_poll.receipts.pending.contains_key(&alice_id));
    let stale = right.receipts.clone();
    left.ack(
        &board,
        "session",
        &json!({"id":alice_id,"reply":"answering alice"}),
    )
    .await?;
    left.members(&board, &json!({"action":"add","profile":"carol"}))
        .await?;
    left.members(&board, &json!({"action":"unwatch","profile":"alice"}))
        .await?;
    let mut stale_page = json!({"deliveries":[]});
    stale_poll.poll(&board, "session", &mut stale_page).await?;
    let stale_ids: Vec<_> = stale_page["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(stale_ids.as_slice(), std::slice::from_ref(&bob_id));
    assert!(!stale_poll.receipts.pending.contains_key(&alice_id));
    assert!(stale_poll
        .receipts
        .confirmed
        .get("session")
        .is_some_and(|acked| acked.contains(&alice_id)));
    let cursor = Factory::open(&board).await?.receipts.cursor.clone();
    right.save(&board, stale).await?;
    assert_eq!(
        right.receipts.employees,
        ["alice", "bob", "carol"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    assert!(!right.receipts.feeds.watches.contains_key("alice"));
    assert!(!right.receipts.pending.contains_key(&alice_id));
    assert!(right.receipts.pending.contains_key(&bob_id));
    assert!(right
        .receipts
        .confirmed
        .get("session")
        .is_some_and(|acked| acked.contains(&alice_id)));
    assert_eq!(right.receipts.cursor, cursor);

    // Both factories can keep writing: the stale ack is accepted without a
    // second reply, and only the still pending delivery remains.
    left.ack(
        &board,
        "session",
        &json!({"id":alice_id,"reply":"duplicate alice response"}),
    )
    .await?;
    assert_eq!(deliveries(&mut left, &board).await?.len(), 1);
    assert_eq!(deliveries(&mut right, &board).await?.len(), 1);
    right
        .ack(
            &board,
            "session",
            &json!({"id":bob_id,"reply":"answering bob"}),
        )
        .await?;
    let mut late = Factory::open(&board).await?;
    late.ack(
        &board,
        "session",
        &json!({"id":bob_id,"reply":"duplicate bob response"}),
    )
    .await?;
    assert!(deliveries(&mut left, &board).await?.is_empty());
    assert!(deliveries(&mut right, &board).await?.is_empty());

    right
        .members(
            &board,
            &json!({"action":"watch","profile":"carol","channel":"work/docs"}),
        )
        .await?;
    left.members(&board, &json!({"action":"add","profile":"dave"}))
        .await?;
    let reopened = Factory::open(&board).await?;
    assert_eq!(
        reopened.receipts.employees,
        ["alice", "bob", "carol", "dave"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    assert_eq!(
        reopened.receipts.feeds.watches["carol"].channel,
        "work/docs"
    );
    assert!(!reopened.receipts.feeds.watches.contains_key("alice"));
    let thread = board
        .client(COORDINATOR)
        .thread(field(&request, "taskId")?)
        .await?;
    assert_eq!(thread.replies.len(), 3);
    assert_eq!(
        thread
            .replies
            .iter()
            .filter(|m| m.text == "answering alice")
            .count(),
        1
    );
    assert_eq!(
        thread
            .replies
            .iter()
            .filter(|m| m.text == "answering bob")
            .count(),
        1
    );
    let states: Vec<(String, i64)> = board
        .transact(|_, tx| {
            let mut stmt = tx.db.prepare(
                "SELECT state,COUNT(*) FROM peri_delivery WHERE board_id=?1
                 GROUP BY state ORDER BY state",
            )?;
            let rows = stmt
                .query_map([tx.board_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await?;
    assert_eq!(states, [("acked".to_owned(), 2)]);
    board.shutdown().await
}

#[tokio::test]
async fn save_merges_concurrent_receipts_and_aborts_conflicting_edits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut writer, _) = fixture(temp.path()).await?;
    let mut stale = Factory::open(&board).await?;
    writer
        .members(&board, &json!({"action":"add","profile":"bob"}))
        .await?;
    writer
        .members(
            &board,
            &json!({"action":"watch","profile":"bob","channel":"work/docs"}),
        )
        .await?;
    let generated = writer.receipts.feeds.generation;
    let mut next = stale.receipts.clone();
    next.feeds.watch("alice", Some("work/docs"))?;
    stale.save(&board, next).await?;
    let merged = Factory::open(&board).await?;
    assert_eq!(
        merged.receipts.employees,
        ["alice", "bob"].into_iter().map(str::to_owned).collect()
    );
    assert_eq!(merged.receipts.feeds.watches["bob"].channel, "work/docs");
    assert_eq!(merged.receipts.feeds.watches["alice"].channel, "work/docs");
    assert_eq!(merged.receipts.feeds.generation, generated + 1);
    assert_eq!(merged.receipts.feeds.watches["alice"].since, generated + 1);
    assert_eq!(
        board.client("alice").get("/me/inbox/follows").await?["follows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        board.client("bob").get("/me/inbox/follows").await?["follows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // A conflicting watch edit from the stale baseline must abort instead of
    // overwriting the writer's newer subscription.
    let mut stale_watch = Factory::open(&board).await?;
    writer
        .members(
            &board,
            &json!({"action":"watch","profile":"alice","channel":"work/other"}),
        )
        .await?;
    let mut conflict = stale_watch.receipts.clone();
    conflict.feeds.watch("alice", Some("work/changed"))?;
    let error = stale_watch.save(&board, conflict).await.unwrap_err();
    assert!(
        error.to_string().contains("changed concurrently"),
        "{error}"
    );
    let refreshed = Factory::open(&board).await?;
    assert_eq!(
        refreshed.receipts.feeds.watches["alice"].channel,
        "work/other"
    );
    assert_eq!(
        refreshed.receipts.feeds.generation,
        writer.receipts.feeds.generation
    );
    stale_watch.refresh_if_needed(&board).await?;
    assert_eq!(
        stale_watch.receipts.feeds.watches["alice"].channel,
        "work/other"
    );
    board.shutdown().await
}

#[tokio::test]
async fn reminder_serializes_by_label_and_reconciles_history() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, _factory, mut request) = fixture(temp.path()).await?;
    request["delaySeconds"] = json!(1);
    request["text"] = json!("@alice Check the introduction?");

    // The stale factory holds alice in memory while another factory removes
    // her; validation must use the fresh transaction-local roster.
    let mut stale = Factory::open(&board).await?;
    let mut other = Factory::open(&board).await?;
    other
        .members(&board, &json!({"action":"remove","profile":"alice"}))
        .await?;
    let error = stale
        .post(&board, &request, COORDINATOR, false)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("name a current @employee in the reminder"),
        "{error}"
    );
    other
        .members(&board, &json!({"action":"add","profile":"bob"}))
        .await?;
    request["text"] = json!("@bob Check the fresh roster");
    let mut first = Factory::open(&board).await?;
    let mut second = Factory::open(&board).await?;
    let (one, two) = tokio::join!(
        first.post(&board, &request, COORDINATOR, false),
        second.post(&board, &request, COORDINATOR, false),
    );
    let one = one?;
    let two = two?;
    let schedule_id = field(&one, "scheduleId")?.to_owned();
    assert_eq!(schedule_id, field(&two, "scheduleId")?);
    assert_eq!(one["taskId"], request["taskId"]);
    assert_eq!(one["state"], two["state"]);
    let task_id = field(&request, "taskId")?.to_owned();
    let history = board
        .client(COORDINATOR)
        .get(&format!("/schedules?all=1&re={task_id}"))
        .await?;
    let schedules = history["schedules"].as_array().unwrap();
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0]["id"], schedule_id);
    let at = one["at"].clone();

    request["text"] = json!("@bob Different reminder");
    let error = first
        .post(&board, &request, COORDINATOR, false)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requestId already used for another reminder"),
        "{error}"
    );
    request["text"] = json!("@bob Check the fresh roster");
    request["delaySeconds"] = json!(2);
    let error = first
        .post(&board, &request, COORDINATOR, false)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requestId already used for another reminder"),
        "{error}"
    );
    request["delaySeconds"] = json!(1);

    let mut fired = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let history = board
            .client(COORDINATOR)
            .get(&format!("/schedules?all=1&re={task_id}"))
            .await?;
        if let Some(schedule) = history["schedules"].as_array().and_then(|s| s.first()) {
            if schedule["sent"] == 1 {
                fired = true;
                break;
            }
        }
    }
    assert!(fired, "reminder did not fire");
    let replay = first.post(&board, &request, COORDINATOR, false).await?;
    assert_eq!(field(&replay, "scheduleId")?, schedule_id);
    assert_eq!(replay["at"], at);
    let history = board
        .client(COORDINATOR)
        .get(&format!("/schedules?all=1&re={task_id}"))
        .await?;
    let schedules = history["schedules"].as_array().unwrap();
    assert_eq!(schedules.len(), 1);
    assert_eq!(replay["state"], schedules[0]["state"]);
    assert_eq!(schedules[0]["sent"], 1);

    for (field_name, value) in [
        ("text", json!("")),
        ("taskId", json!("")),
        ("_session", json!("")),
    ] {
        let mut invalid_request = request.clone();
        invalid_request["requestId"] = json!("invalid");
        invalid_request[field_name] = value;
        assert!(first
            .post(&board, &invalid_request, COORDINATOR, false)
            .await
            .is_err());
    }
    for delay in [json!(0), json!(604801), json!("1")] {
        let mut invalid_request = request.clone();
        invalid_request["requestId"] = json!("invalid-delay");
        invalid_request["delaySeconds"] = delay;
        assert!(first
            .post(&board, &invalid_request, COORDINATOR, false)
            .await
            .is_err());
    }
    board.shutdown().await
}

#[tokio::test]
async fn failed_catch_up_rolls_back_cursors_pending_and_lease() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut factory, request) = fixture(temp.path()).await?;
    factory
        .members(
            &board,
            &json!({"action":"watch","profile":"alice","channel":"work/docs"}),
        )
        .await?;
    let before = Factory::open(&board).await?;
    factory.post(&board, &request, HUMAN, false).await?;
    let mut queued = Vec::new();
    for _ in 0..50 {
        queued = watcher_queue(&board).await?;
        if !queued.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(queued.len(), 1);
    assert!(queued[0]["lease"].is_null());
    board
        .transact(|_, tx| {
            tx.db.execute_batch(
                "CREATE TEMP TRIGGER reject_feed BEFORE UPDATE OF event_cursor ON peri_feed
                 BEGIN SELECT RAISE(ABORT,'reject feed'); END;",
            )?;
            Ok(())
        })
        .await?;
    let mut page = json!({"deliveries":[]});
    let error = factory
        .poll(&board, "session", &mut page)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("reject feed"), "{error}");
    let queued = watcher_queue(&board).await?;
    assert_eq!(queued.len(), 1);
    assert!(queued[0]["lease"].is_null());
    factory.refresh_if_needed(&board).await?;
    assert_eq!(factory.receipts.cursor, before.receipts.cursor);
    assert!(factory.receipts.pending.is_empty());
    assert_eq!(
        factory.receipts.feeds.inboxes,
        before.receipts.feeds.inboxes
    );
    board
        .transact(|_, tx| {
            tx.db.execute_batch("DROP TRIGGER reject_feed")?;
            Ok(())
        })
        .await?;
    let found = deliveries(&mut factory, &board).await?;
    assert_eq!(found.len(), 1);
    assert!(watcher_queue(&board).await?.is_empty());
    assert_eq!(
        board.principal().get("/watchers/matches").await?["matches"],
        json!([])
    );
    let reopened = Factory::open(&board).await?;
    assert!(reopened
        .receipts
        .pending
        .values()
        .any(|p| p.actor == "alice"));
    board.shutdown().await
}

#[tokio::test]
async fn failed_reminder_commit_rolls_back_schedule_and_retry_creates_once() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (board, mut factory, mut request) = fixture(temp.path()).await?;
    request["delaySeconds"] = json!(1);
    request["text"] = json!("@alice Check the introduction?");
    board
        .transact(|_, tx| {
            tx.db.execute_batch(
                "CREATE TEMP TRIGGER reject_schedule BEFORE UPDATE ON board_state
                 BEGIN SELECT RAISE(ABORT,'reject schedule'); END;",
            )?;
            Ok(())
        })
        .await?;
    let error = factory
        .post(&board, &request, COORDINATOR, false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("reject schedule"), "{error}");
    assert_eq!(
        board.client(COORDINATOR).get("/schedules?all=1").await?["schedules"],
        json!([])
    );
    board
        .transact(|_, tx| {
            tx.db.execute_batch("DROP TRIGGER reject_schedule")?;
            Ok(())
        })
        .await?;
    let receipt = factory.post(&board, &request, COORDINATOR, false).await?;
    assert!(field(&receipt, "scheduleId")?.starts_with('s'));
    let history = board.client(COORDINATOR).get("/schedules?all=1").await?;
    assert_eq!(history["schedules"].as_array().unwrap().len(), 1);
    board.shutdown().await
}
