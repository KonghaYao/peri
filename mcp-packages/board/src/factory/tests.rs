use super::*;

async fn fixture(dir: &Path) -> Result<(Domain, Factory, Value)> {
    let board = Domain::open(dir).await?;
    let mut factory = Factory::open(dir).await?;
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
    let mut factory = Factory::open(temp.path()).await?;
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
    // Emulate an interruption before follow/registration reached the SDK.
    let mut next = factory.receipts.clone();
    next.feeds.watch("alice", Some("work/docs"))?;
    factory.save(next).await?;
    let mut factory = Factory::open(temp.path()).await?;
    factory.sync_feeds(&board).await?;

    // Pull only native watcher matches, withholding both other feeds.
    let first = factory.post(&board, &request, HUMAN, false).await?;
    let first_id = format!("message:{}:alice", field(&first, "id")?);
    factory
        .take_matches(&board, factory.receipts.clone(), false)
        .await?;
    assert!(Factory::open(temp.path())
        .await?
        .receipts
        .pending
        .contains_key(&first_id));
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
    factory.save(next).await?;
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
