use super::*;

#[tokio::test(start_paused = true)]
async fn periodic_rescan_claims_without_a_change_signal() {
    let f = Fixture::new(json!("done"));
    *f.wire.page.lock() = json!({
        "active":false,"tasks":[],"deliveries":[],"leases":[]
    });
    let consumer = f.start().await.unwrap();
    // Let the initial dirty poll settle on the empty snapshot.
    eventually(|| f.wire.arguments("BoardPoll").len() >= 2).await;
    let polls_before = f.wire.arguments("BoardPoll").len();
    *f.wire.page.lock() = json!({
        "active":true,
        "tasks":[{"id":"8","kind":"implementation","actor":"contractor/8/1"}],
        "deliveries":[],
        "leases":[]
    });
    f.wire.grants.lock().insert(
        "8".into(),
        json!({
            "taskId":"8","epoch":5,"actor":"contractor/8/1","employment":"contractor",
            "kind":"implementation","prompt":"work","leaseSeconds":120
        }),
    );
    // No board://changes notification arrives. Only the RESCAN fallback can
    // discover the external commit and claim the queued task.
    tokio::time::advance(Duration::from_secs(5)).await;
    eventually(|| {
        f.wire
            .arguments("BoardClaim")
            .iter()
            .any(|args| args["taskId"] == "8")
    })
    .await;
    assert!(f.wire.arguments("BoardPoll").len() > polls_before);
    eventually(|| f.model.params.lock().len() == 1).await;
    consumer.stop().await;
}
