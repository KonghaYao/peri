use super::*;
use std::path::Path;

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
    factory.receipts.cursor = "0".into();
    factory.receipts.feeds.inboxes.insert("alice".into(), 0);
    assert!(deliveries(&mut factory, &board).await?.is_empty());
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
    factory
        .take_matches(&board, factory.receipts.clone(), false)
        .await?;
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
    let mut next = factory.receipts.clone();
    Factory::take_inboxes(&board, &mut next, true).await?;
    assert!(next.pending.contains_key(&second_id));
    factory.save(&board, next).await?;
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
