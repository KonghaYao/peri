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

/// Independent connections race the same immutable input key, its disposition
/// and finally the actual turn claim. The winning value may vary on each run.
async fn receipt_race(first: &dyn SwarmStore, second: &dyn SwarmStore) {
    use crate::domain::InputState;
    use crate::store::InputPut;

    first
        .swarm_upsert_session(session("race", "/workspace"))
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        first.swarm_put_input(input("race", "key", "left")),
        second.swarm_put_input(input("race", "key", "right")),
    );
    let existing = match (a.unwrap(), b.unwrap()) {
        (InputPut::Inserted, InputPut::Existing(row)) => {
            assert_eq!(row.fingerprint, "left");
            row
        }
        (InputPut::Existing(row), InputPut::Inserted) => {
            assert_eq!(row.fingerprint, "right");
            row
        }
        pair => panic!("expected one winning receipt, got {pair:?}"),
    };
    let (ack, fail) = tokio::join!(
        first.swarm_set_input_state("race", "key", InputState::HandedOff),
        second.swarm_set_input_state("race", "key", InputState::Failed)
    );
    let ack = ack.unwrap();
    assert_ne!(ack, fail.unwrap(), "one settlement wins");
    let expected = if ack {
        InputState::HandedOff
    } else {
        InputState::Failed
    };
    assert!(first
        .swarm_set_input_state("race", "key", expected)
        .await
        .unwrap());
    assert!(!second
        .swarm_set_input_state("race", "key", InputState::Accepted)
        .await
        .unwrap());
    let current = second
        .swarm_get_input("race", "key")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.state, expected);
    assert_eq!(current.fingerprint, existing.fingerprint);
    assert_eq!(current.created_at, existing.created_at);
}

async fn turn_race(first: &dyn SwarmStore, second: &dyn SwarmStore) {
    first
        .swarm_upsert_session(session("race", "/workspace"))
        .await
        .unwrap();
    first
        .swarm_reserve_turn(turn("race", "t", TurnStatus::Queued, 10))
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        first.swarm_claim_turn("race", "t", 11),
        second.swarm_claim_turn("race", "t", 12),
    );
    assert!(matches!(
        (a.unwrap(), b.unwrap()),
        (TurnClaim::Claimed, TurnClaim::AlreadyRunning)
            | (TurnClaim::AlreadyRunning, TurnClaim::Claimed)
    ));
    assert!(matches!(
        first
            .swarm_upsert_turn(turn("race", "t", TurnStatus::Queued, 13))
            .await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        first
            .swarm_close_open_turns("race", TurnStatus::Queued, 13, None)
            .await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        second
            .swarm_close_open_turns("race", TurnStatus::Failed, 14, None)
            .await
            .unwrap(),
        1
    );
    for late in [
        TurnStatus::Queued,
        TurnStatus::InProgress,
        TurnStatus::Waiting,
    ] {
        assert!(matches!(
            first.swarm_upsert_turn(turn("race", "t", late, 15)).await,
            Err(StoreError::Conflict(_))
        ));
    }
    assert!(!second.swarm_has_open_turn("race").await.unwrap());
    assert_eq!(
        first.swarm_claim_turn("race", "t", 16).await.unwrap(),
        TurnClaim::Finished(TurnStatus::Failed)
    );
}

#[tokio::test]
async fn memory_receipt_race_is_monotonic() {
    let store = crate::store::MemorySwarmStore::new();
    receipt_race(&store, &store).await;
}

#[tokio::test]
async fn memory_turn_race_cannot_reopen_a_terminal_row() {
    let store = crate::store::MemorySwarmStore::new();
    turn_race(&store, &store).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn postgres_two_pools_receipt_race_is_monotonic() {
    let fixture = TestSchema::create_required().await;
    let a = fixture.store().await;
    let b = fixture.store().await;
    receipt_race(&a, &b).await;
    a.close().await.unwrap();
    b.close().await.unwrap();
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn postgres_two_pools_turn_race_cannot_reopen_a_terminal_row() {
    let fixture = TestSchema::create_required().await;
    let a = fixture.store().await;
    let b = fixture.store().await;
    turn_race(&a, &b).await;
    a.close().await.unwrap();
    b.close().await.unwrap();
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn store_waiting_transition_contracts_preserve_fields() {
    use crate::domain::TurnStatus;
    use crate::store::TurnTransition;
    use serde_json::json;

    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .swarm_upsert_session(session("logical-w", "/workspace/a"))
        .await
        .expect("session");
    let mut active = turn("logical-w", "turn-active", TurnStatus::InProgress, 10);
    active.started_at = Some(11);
    active.usage = Some(json!({ "input_tokens": 7 }));
    store.swarm_upsert_turn(active).await.expect("in_progress");
    let mut waiting = turn("logical-w", "turn-waiting", TurnStatus::Waiting, 30);
    waiting.started_at = Some(31);
    waiting.usage = Some(json!({ "input_tokens": 9 }));
    store.swarm_upsert_turn(waiting).await.expect("waiting");
    store
        .swarm_upsert_turn(turn("logical-w", "turn-queued", TurnStatus::Queued, 20))
        .await
        .expect("queued");

    assert_eq!(
        store
            .swarm_transition_turns("logical-w", Some("turn-active"), TurnTransition::Wait)
            .await
            .unwrap(),
        1
    );
    let row = store
        .swarm_get_turn("logical-w", "turn-active")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, TurnStatus::Waiting);
    assert_eq!(row.created_at, 10);
    assert_eq!(row.started_at, Some(11));
    assert_eq!(row.usage.unwrap()["input_tokens"], 7);
    assert_eq!(row.completed_at, None);
    assert_eq!(row.error, None);

    assert_eq!(
        store
            .swarm_transition_turns("logical-w", Some("turn-active"), TurnTransition::Resume)
            .await
            .unwrap(),
        1
    );
    let row = store
        .swarm_get_turn("logical-w", "turn-active")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, TurnStatus::InProgress);
    assert_eq!(row.started_at, Some(11));
    assert_eq!(row.usage.unwrap()["input_tokens"], 7);

    assert_eq!(
        store
            .swarm_transition_turns(
                "logical-w",
                None,
                TurnTransition::FailQueued {
                    completed_at: 40,
                    error: json!({ "code": "internal_error", "message": "queued lost" }),
                },
            )
            .await
            .unwrap(),
        1
    );
    let queued = store
        .swarm_get_turn("logical-w", "turn-queued")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queued.status, TurnStatus::Failed);
    assert_eq!(queued.completed_at, Some(40));
    let waiting = store
        .swarm_get_turn("logical-w", "turn-waiting")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waiting.status, TurnStatus::Waiting);
    assert_eq!(waiting.started_at, Some(31));
    assert_eq!(waiting.usage.unwrap()["input_tokens"], 9);
    assert_eq!(waiting.completed_at, None);

    assert_eq!(
        store
            .swarm_transition_turns("logical-w", Some("turn-queued"), TurnTransition::Wait)
            .await
            .unwrap(),
        0,
        "terminal rows never reopen"
    );
    store.close().await.unwrap();
    fixture.close().await;
}
