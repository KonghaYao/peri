//! Turn page and close-open-turns tests.
//!
//! Child module of `memory_test.rs`; shares its fixtures.

use super::*;
use crate::store::{TurnClaim, TurnReservation};

#[tokio::test]
async fn turn_page_is_ordered_and_after_is_exclusive_in_both_orders() {
    let store = MemorySwarmStore::new();
    store
        .swarm_upsert_session(session_row("agent-t", "/tmp"))
        .await
        .expect("session");
    store
        .swarm_upsert_turn(turn_row("agent-t", "turn-b", 10, TurnStatus::Completed))
        .await
        .expect("first");
    store
        .swarm_upsert_turn(turn_row("agent-t", "turn-a", 10, TurnStatus::Completed))
        .await
        .expect("tie-break");
    store
        .swarm_upsert_turn(turn_row("agent-t", "turn-c", 11, TurnStatus::Failed))
        .await
        .expect("last");

    let asc = store
        .swarm_turn_page(
            "agent-t",
            &TurnsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("page");
    assert_eq!(
        asc.iter()
            .map(|row| row.turn_id.as_str())
            .collect::<Vec<_>>(),
        ["turn-a", "turn-b", "turn-c"],
        "same-second turns use the turn id as tie-break"
    );

    let desc = store
        .swarm_turn_page(
            "agent-t",
            &TurnsWindow {
                order: ItemOrder::Desc,
                after: None,
                limit: 1,
            },
        )
        .await
        .expect("page");
    assert_eq!(
        desc.iter()
            .map(|row| row.turn_id.as_str())
            .collect::<Vec<_>>(),
        ["turn-c", "turn-b"],
        "the store returns limit + 1 rows for has_more"
    );

    let after = store
        .swarm_turn_page(
            "agent-t",
            &TurnsWindow {
                order: ItemOrder::Desc,
                after: Some("turn-b".to_owned()),
                limit: 2,
            },
        )
        .await
        .expect("page");
    assert_eq!(
        after
            .iter()
            .map(|row| row.turn_id.as_str())
            .collect::<Vec<_>>(),
        ["turn-a"]
    );

    // A terminal write keeps the opening `created_at`.
    let mut completed = turn_row("agent-t", "turn-b", 999, TurnStatus::Completed);
    completed.completed_at = Some(12);
    store.swarm_upsert_turn(completed).await.expect("update");
    let row = store
        .swarm_get_turn("agent-t", "turn-b")
        .await
        .expect("get")
        .expect("turn");
    assert_eq!(row.created_at, 10);
    assert_eq!(row.completed_at, Some(12));
}

#[tokio::test]
async fn close_open_turns_only_touches_non_terminal_rows() {
    let store = MemorySwarmStore::new();
    store
        .swarm_upsert_session(session_row("agent-c", "/tmp"))
        .await
        .expect("session");
    store
        .swarm_upsert_turn(turn_row("agent-c", "open", 10, TurnStatus::InProgress))
        .await
        .expect("open");
    store
        .swarm_upsert_turn(turn_row("agent-c", "done", 11, TurnStatus::Completed))
        .await
        .expect("done");

    let closed = store
        .swarm_close_open_turns(
            "agent-c",
            TurnStatus::Failed,
            12,
            Some(json!({ "code": "internal_error", "message": "interrupted" })),
        )
        .await
        .expect("close");
    assert_eq!(closed, 1);

    let open = store
        .swarm_get_turn("agent-c", "open")
        .await
        .expect("get")
        .expect("turn");
    assert_eq!(open.status, TurnStatus::Failed);
    assert_eq!(open.completed_at, Some(12));
    assert_eq!(open.error.expect("error")["code"], json!("internal_error"));

    let done = store
        .swarm_get_turn("agent-c", "done")
        .await
        .expect("get")
        .expect("turn");
    assert_eq!(done.status, TurnStatus::Completed);
    assert_eq!(done.completed_at, Some(11));
}

#[tokio::test]
async fn turn_reservation_is_insert_only_and_claim_is_a_single_winner() {
    let store = MemorySwarmStore::new();
    store
        .swarm_upsert_session(session_row("agent-r", "/tmp"))
        .await
        .expect("session");

    let reservation = turn_row("agent-r", "turn-1", 10, TurnStatus::Queued);
    assert_eq!(
        store
            .swarm_reserve_turn(reservation.clone())
            .await
            .expect("reserve"),
        TurnReservation::Inserted
    );
    // A replay must not overwrite the row the first acceptance owns.
    let mut replay = turn_row("agent-r", "turn-1", 99, TurnStatus::Queued);
    replay.started_at = Some(99);
    assert_eq!(
        store.swarm_reserve_turn(replay).await.expect("replay"),
        TurnReservation::Existing(TurnStatus::Queued)
    );
    let stored = store
        .swarm_get_turn("agent-r", "turn-1")
        .await
        .expect("get")
        .expect("turn");
    assert_eq!(stored.created_at, 10);

    assert_eq!(
        store
            .swarm_claim_turn("agent-r", "turn-1", 11)
            .await
            .expect("claim"),
        TurnClaim::Claimed
    );
    let stored = store
        .swarm_get_turn("agent-r", "turn-1")
        .await
        .expect("get")
        .expect("turn");
    assert_eq!(stored.status, TurnStatus::InProgress);
    assert_eq!(stored.started_at, Some(11));

    // Exactly one runner wins the CAS.
    assert_eq!(
        store
            .swarm_claim_turn("agent-r", "turn-1", 12)
            .await
            .expect("second claim"),
        TurnClaim::AlreadyRunning
    );
    assert_eq!(
        store
            .swarm_claim_turn("agent-r", "missing", 12)
            .await
            .expect("missing"),
        TurnClaim::Missing
    );

    store
        .swarm_upsert_turn(turn_row("agent-r", "turn-1", 10, TurnStatus::Completed))
        .await
        .expect("terminal");
    assert_eq!(
        store
            .swarm_claim_turn("agent-r", "turn-1", 13)
            .await
            .expect("terminal claim"),
        TurnClaim::Finished(TurnStatus::Completed)
    );
}

#[tokio::test]
async fn a_reservation_never_replaces_a_terminal_row() {
    let store = MemorySwarmStore::new();
    store
        .swarm_upsert_turn(turn_row("agent-t", "turn-1", 10, TurnStatus::Completed))
        .await
        .expect("terminal");
    assert_eq!(
        store
            .swarm_reserve_turn(turn_row("agent-t", "turn-1", 20, TurnStatus::Queued))
            .await
            .expect("reserve"),
        TurnReservation::Existing(TurnStatus::Completed)
    );
    assert_eq!(
        store
            .swarm_get_turn("agent-t", "turn-1")
            .await
            .expect("get")
            .expect("turn")
            .status,
        TurnStatus::Completed
    );
}

#[tokio::test]
async fn store_waiting_transition_contracts_preserve_fields() {
    use crate::store::TurnTransition;

    let store = MemorySwarmStore::new();
    store
        .swarm_upsert_session(session_row("agent-w", "/tmp"))
        .await
        .expect("session");
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: "agent-w".to_owned(),
            turn_id: "turn-active".to_owned(),
            status: TurnStatus::InProgress,
            created_at: 10,
            started_at: Some(11),
            completed_at: None,
            error: None,
            usage: Some(json!({ "input_tokens": 7 })),
            subagent_id: None,
        })
        .await
        .expect("in_progress");
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: "agent-w".to_owned(),
            turn_id: "turn-queued".to_owned(),
            status: TurnStatus::Queued,
            created_at: 20,
            started_at: None,
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await
        .expect("queued");
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: "agent-w".to_owned(),
            turn_id: "turn-waiting".to_owned(),
            status: TurnStatus::Waiting,
            created_at: 30,
            started_at: Some(31),
            completed_at: None,
            error: None,
            usage: Some(json!({ "input_tokens": 9 })),
            subagent_id: None,
        })
        .await
        .expect("waiting");

    assert_eq!(
        store
            .swarm_transition_turns("agent-w", Some("turn-active"), TurnTransition::Wait)
            .await
            .unwrap(),
        1
    );
    let row = store
        .swarm_get_turn("agent-w", "turn-active")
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
            .swarm_transition_turns("agent-w", Some("turn-active"), TurnTransition::Resume)
            .await
            .unwrap(),
        1
    );
    let row = store
        .swarm_get_turn("agent-w", "turn-active")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, TurnStatus::InProgress);
    assert_eq!(row.started_at, Some(11));
    assert_eq!(row.usage.unwrap()["input_tokens"], 7);
    assert_eq!(row.completed_at, None);

    // waiting 行不被 FailQueued 或 Wait 触碰；queued 只有显式转换才失败。
    assert_eq!(
        store
            .swarm_transition_turns(
                "agent-w",
                None,
                TurnTransition::FailQueued {
                    completed_at: 40,
                    error: json!({ "code": "internal_error", "message": "queued lost" }),
                }
            )
            .await
            .unwrap(),
        1
    );
    let queued = store
        .swarm_get_turn("agent-w", "turn-queued")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queued.status, TurnStatus::Failed);
    assert_eq!(queued.completed_at, Some(40));
    assert_eq!(queued.error.unwrap()["message"], "queued lost");
    let waiting = store
        .swarm_get_turn("agent-w", "turn-waiting")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waiting.status, TurnStatus::Waiting);
    assert_eq!(waiting.started_at, Some(31));
    assert_eq!(waiting.usage.unwrap()["input_tokens"], 9);
    assert_eq!(waiting.completed_at, None);

    // 终态不可重开，open turn 读取只返回 open 根行。
    assert_eq!(
        store
            .swarm_transition_turns("agent-w", Some("turn-queued"), TurnTransition::Wait)
            .await
            .unwrap(),
        0
    );
    let open = store.swarm_open_turn("agent-w").await.unwrap().unwrap();
    assert_eq!(open.status, TurnStatus::Waiting);
    assert!(open.turn_id == "turn-active" || open.turn_id == "turn-waiting");
}
