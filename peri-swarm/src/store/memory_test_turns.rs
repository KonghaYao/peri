//! Turn page and close-open-turns tests.
//!
//! Child module of `memory_test.rs`; shares its fixtures.

use super::*;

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
