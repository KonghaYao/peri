//! turn 预占、关闭与 usage 写入。

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn turn_reservation_is_insert_only_and_claim_is_a_single_winner() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .swarm_upsert_session(session("logical-1", "/workspace/a"))
        .await
        .expect("seed");

    let reservation = turn("logical-1", "turn-1", TurnStatus::Queued, 100);
    assert_eq!(
        store
            .swarm_reserve_turn(reservation.clone())
            .await
            .expect("reserve"),
        TurnReservation::Inserted
    );
    assert_eq!(
        store
            .swarm_reserve_turn(turn("logical-1", "turn-1", TurnStatus::Queued, 999))
            .await
            .expect("replay"),
        TurnReservation::Existing(TurnStatus::Queued)
    );
    assert_eq!(
        store
            .swarm_get_turn("logical-1", "turn-1")
            .await
            .expect("read")
            .expect("row")
            .created_at,
        100,
        "the first reservation owns created_at"
    );

    assert_eq!(
        store
            .swarm_claim_turn("logical-1", "turn-1", 101)
            .await
            .expect("claim"),
        TurnClaim::Claimed
    );
    assert_eq!(
        store
            .swarm_claim_turn("logical-1", "turn-1", 102)
            .await
            .expect("second claim"),
        TurnClaim::AlreadyRunning
    );
    assert_eq!(
        store
            .swarm_claim_turn("logical-1", "missing", 102)
            .await
            .expect("missing"),
        TurnClaim::Missing
    );
    store
        .swarm_upsert_turn(turn("logical-1", "turn-1", TurnStatus::Completed, 100))
        .await
        .expect("terminal");
    assert_eq!(
        store
            .swarm_claim_turn("logical-1", "turn-1", 103)
            .await
            .expect("terminal claim"),
        TurnClaim::Finished(TurnStatus::Completed)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn turns_keep_created_at_and_close_open_rows() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .swarm_upsert_session(session("logical-1", "/workspace/a"))
        .await
        .expect("seed");

    store
        .swarm_upsert_turn(turn("logical-1", "turn-1", TurnStatus::InProgress, 100))
        .await
        .expect("open turn");
    assert!(store
        .swarm_has_open_turn("logical-1")
        .await
        .expect("open probe"));

    let mut completed = turn("logical-1", "turn-1", TurnStatus::Completed, 999);
    completed.started_at = Some(100);
    completed.completed_at = Some(101);
    completed.error = Some(serde_json::json!({"code": "none"}));
    completed.usage = Some(serde_json::json!({"input_tokens": 3}));
    store
        .swarm_upsert_turn(completed.clone())
        .await
        .expect("terminal write");
    let stored = store
        .swarm_get_turn("logical-1", "turn-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(stored.status, TurnStatus::Completed);
    assert_eq!(
        stored.created_at, 100,
        "the terminal write keeps the opening created_at"
    );
    assert_eq!(stored.started_at, Some(100));
    assert_eq!(stored.completed_at, Some(101));
    assert_eq!(stored.error, completed.error);
    assert_eq!(stored.usage, completed.usage);
    assert!(!store
        .swarm_has_open_turn("logical-1")
        .await
        .expect("open probe"));

    // A later usage-less write keeps the fact, the same rule the memory store
    // implements (`COALESCE(excluded.usage_json, swarm_turns.usage_json)`).
    store
        .swarm_upsert_turn(turn("logical-1", "turn-1", TurnStatus::Cancelled, 100))
        .await
        .expect("usage-less write");
    let stored = store
        .swarm_get_turn("logical-1", "turn-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(stored.status, TurnStatus::Cancelled);
    assert_eq!(
        stored.usage, completed.usage,
        "a usage-less write must not erase the stored usage"
    );

    let page = store
        .swarm_turn_page(
            "logical-1",
            &TurnsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("turn page");
    assert_eq!(page.len(), 1);

    // Crash reconciliation closes every non-terminal row of the session.
    store
        .swarm_upsert_turn(turn("logical-1", "turn-2", TurnStatus::Waiting, 200))
        .await
        .expect("open second turn");
    let closed = store
        .swarm_close_open_turns(
            "logical-1",
            TurnStatus::Failed,
            300,
            Some(serde_json::json!({"code": "host_restarted"})),
        )
        .await
        .expect("close open turns");
    assert_eq!(closed, 1);
    let stored = store
        .swarm_get_turn("logical-1", "turn-2")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(stored.status, TurnStatus::Failed);
    assert_eq!(stored.completed_at, Some(300));
    assert_eq!(
        store
            .swarm_close_open_turns("logical-1", TurnStatus::Failed, 301, None)
            .await
            .expect("no open turns"),
        0
    );

    // Both aggregates read the same persisted rows the terminal wrote.
    let session_rows = store
        .swarm_session_usage_turns("logical-1", 10)
        .await
        .expect("session usage rows");
    assert_eq!(
        session_rows
            .iter()
            .map(|row| row.turn_id.as_str())
            .collect::<Vec<_>>(),
        ["turn-2", "turn-1"],
        "newest first"
    );
    assert_eq!(session_rows[1].usage, completed.usage);
    let window = store
        .swarm_turn_usage_window(100, 200, 10)
        .await
        .expect("usage window");
    assert_eq!(
        window
            .iter()
            .map(|row| row.turn_id.as_str())
            .collect::<Vec<_>>(),
        ["turn-2", "turn-1"],
        "the window is inclusive"
    );
    assert_eq!(window.len(), 2);

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn usage_observations_touch_only_usage_json() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .swarm_upsert_session(session("logical-1", "/workspace/a"))
        .await
        .expect("seed");

    // Before the opening write: the fact creates the row it belongs to.
    store
        .swarm_record_turn_usage(
            "logical-1",
            "turn-early",
            50,
            None,
            &serde_json::json!({"total_tokens": 4}),
        )
        .await
        .expect("early observation");
    let early = store
        .swarm_get_turn("logical-1", "turn-early")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(early.status, TurnStatus::InProgress);
    assert_eq!(early.usage, Some(serde_json::json!({"total_tokens": 4})));

    // An open row is refreshed without touching its status or times.
    store
        .swarm_upsert_turn(turn("logical-1", "turn-open", TurnStatus::InProgress, 60))
        .await
        .expect("open turn");
    store
        .swarm_record_turn_usage(
            "logical-1",
            "turn-open",
            60,
            None,
            &serde_json::json!({"total_tokens": 6}),
        )
        .await
        .expect("refresh");
    let open = store
        .swarm_get_turn("logical-1", "turn-open")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(open.status, TurnStatus::InProgress);
    assert_eq!(open.usage, Some(serde_json::json!({"total_tokens": 6})));

    // A terminal row keeps its status, completion time and final usage.
    let mut terminal = turn("logical-1", "turn-done", TurnStatus::Completed, 70);
    terminal.started_at = Some(71);
    terminal.completed_at = Some(72);
    terminal.usage = Some(serde_json::json!({"total_tokens": 8}));
    store.swarm_upsert_turn(terminal).await.expect("terminal");
    store
        .swarm_record_turn_usage(
            "logical-1",
            "turn-done",
            70,
            Some(71),
            &serde_json::json!({"total_tokens": 99}),
        )
        .await
        .expect("late observation");
    let done = store
        .swarm_get_turn("logical-1", "turn-done")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(done.status, TurnStatus::Completed);
    assert_eq!(done.completed_at, Some(72));
    assert_eq!(
        done.usage,
        Some(serde_json::json!({"total_tokens": 8})),
        "the terminal usage wins over a later observation"
    );

    store.close().await.expect("close");
    fixture.close().await;
}
