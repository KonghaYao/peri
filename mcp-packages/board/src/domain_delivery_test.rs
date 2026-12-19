//! Failure and issue delivery reminders over the embedded Board.
use super::DeliveryBoard;
use serde_json::json;

#[tokio::test]
async fn oversized_failure_delivery_points_to_the_stored_result_without_embedding_it() {
    let mut b = DeliveryBoard::new().await;
    let tasks = b
        .board
        .create(json!([{"key":"a","text":"work","labels":{"kind":"research"}}]))
        .await;
    let ticket = b.board.claim(&tasks[0]).await;
    let id = ticket["taskId"].as_str().unwrap();
    let epoch = ticket["epoch"].as_u64().unwrap();
    let big = format!("failure detail line\n{}", "界".repeat(30_000));
    assert!(big.len() > 64 * 1024);
    b.settle(&ticket, "failed", &big).await;
    let poll = b.poll().await;
    let deliveries = poll["deliveries"].as_array().unwrap();
    assert_eq!(deliveries.len(), 1);
    let text = deliveries[0]["text"].as_str().unwrap();
    assert!(
        text.len() < 1024,
        "delivery text must stay small: {}",
        text.len()
    );
    assert!(text.contains(&format!(
        "BoardStatus view=result taskId={id} epoch={epoch}"
    )));
    assert!(!text.contains("界"));
    assert_eq!(b.poll().await["deliveries"], poll["deliveries"]);
    let thread = b
        .board
        .ok("BoardStatus", json!({"view":"thread","taskId":id}))
        .await;
    assert_eq!(thread["tasks"][0]["reason"], big);
    assert_eq!(thread["tasks"][0]["result"], "");
    assert_eq!(thread["messages"][0]["text"], big);
    let mut args = json!({"view":"result","taskId":id,"epoch":epoch});
    let mut paged = String::new();
    loop {
        let page = b.board.ok("BoardStatus", args.clone()).await;
        paged.push_str(page["result"].as_str().unwrap());
        let cursor = page["cursor"].as_str().unwrap();
        if cursor.is_empty() {
            break;
        }
        args["cursor"] = json!(cursor);
    }
    assert_eq!(paged, big);
    b.ack(&deliveries[0]).await;
    assert_eq!(b.poll().await["deliveries"], json!([]));
}

#[tokio::test]
async fn short_issue_delivery_keeps_embedding_the_full_reason() {
    let mut b = DeliveryBoard::new().await;
    let tasks = b
        .board
        .create(json!([{"key":"a","text":"work","labels":{"kind":"research"}}]))
        .await;
    let ticket = b.board.claim(&tasks[0]).await;
    b.settle(&ticket, "failed", "boom").await;
    let poll = b.poll().await;
    let deliveries = poll["deliveries"].as_array().unwrap();
    assert_eq!(deliveries.len(), 1);
    let text = deliveries[0]["text"].as_str().unwrap();
    assert!(text.contains("failed · boom."), "{text}");
    assert!(
        text.ends_with("Inspect the thread and resolve before continuing."),
        "{text}"
    );
    assert!(!text.contains("BoardStatus view=result"));
    b.ack(&deliveries[0]).await;
    assert_eq!(b.poll().await["deliveries"], json!([]));
}
