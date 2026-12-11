//! item 分页、追加与并发冲突。

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn items_page_by_item_and_advance_the_cursor() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .swarm_upsert_session(session("logical-1", "/workspace/a"))
        .await
        .expect("seed");

    // Two streamed messages: item `a` has two frames, item `b` one.
    for (seq, item_id, text) in [(1, "a", "a0"), (2, "b", "b0"), (3, "a", "a1")] {
        store
            .swarm_append_item(item("logical-1", seq, item_id, text))
            .await
            .expect("append");
    }
    assert_eq!(
        store.swarm_last_seq("logical-1").await.expect("last seq"),
        3
    );

    let after: Vec<u64> = store
        .swarm_items_after("logical-1", 1, 10)
        .await
        .expect("after")
        .iter()
        .map(|row| row.seq)
        .collect();
    assert_eq!(after, vec![2, 3]);

    let before: Vec<u64> = store
        .swarm_items_before("logical-1", Some(3), 10)
        .await
        .expect("before")
        .iter()
        .map(|row| row.seq)
        .collect();
    assert_eq!(before, vec![2, 1]);
    let tail: Vec<u64> = store
        .swarm_items_before("logical-1", None, 2)
        .await
        .expect("tail")
        .iter()
        .map(|row| row.seq)
        .collect();
    assert_eq!(tail, vec![3, 2]);

    // A cursor is an item boundary: `after=1` selects whole items `b` and `a`
    // (the latter at its greatest seq), and reports the page cursor.
    let page = store
        .swarm_item_page("logical-1", ItemOrder::Asc, Some(1), 10)
        .await
        .expect("ascending page");
    assert_eq!(
        page.items.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![2, 3]
    );
    assert!(!page.has_more);
    assert_eq!(page.next_cursor, None);
    assert_eq!(
        page.rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "every row of a selected item belongs to the page, including seq 1 of item `a`"
    );

    // One item per page, newest item first: the page holds both frames of the
    // streamed message that started at seq 1, plus its terminal at seq 3.
    let first = store
        .swarm_item_page("logical-1", ItemOrder::Desc, None, 1)
        .await
        .expect("first item only");
    assert_eq!(
        first
            .items
            .iter()
            .map(|row| row.item_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a"],
        "an item is returned whole: both of its frames are in `rows`"
    );
    assert_eq!(
        first.rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![3, 1]
    );
    assert!(first.has_more);
    assert_eq!(
        first.next_cursor,
        Some(3),
        "the cursor names the last item's greatest seq, not a row inside it"
    );

    // The next descending page (before the cursor) is the remaining item.
    let rest = store
        .swarm_item_page("logical-1", ItemOrder::Desc, first.next_cursor, 1)
        .await
        .expect("remaining item");
    assert_eq!(
        rest.items
            .iter()
            .map(|row| row.item_id.as_str())
            .collect::<Vec<_>>(),
        vec!["b"]
    );
    assert_eq!(
        rest.rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![2]
    );
    assert!(!rest.has_more);

    let descending = store
        .swarm_item_page("logical-1", ItemOrder::Desc, None, 10)
        .await
        .expect("descending page");
    assert_eq!(
        descending
            .items
            .iter()
            .map(|row| row.item_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );

    // `get_item` prefers the greatest seq of a repeated id.
    let greatest = store
        .swarm_get_item("logical-1", "a")
        .await
        .expect("get item")
        .expect("item");
    assert_eq!(greatest.seq, 3);

    // A repeated (logical_id, seq) is a conflict, not a renumbering.
    let conflict = store
        .swarm_append_item(item("logical-1", 3, "a", "duplicate"))
        .await
        .expect_err("duplicate seq");
    assert!(matches!(conflict, StoreError::Conflict(_)), "{conflict:?}");

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn append_items_is_one_write_unit() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .swarm_upsert_session(session("logical-1", "/workspace/a"))
        .await
        .expect("seed");

    // A conflicting row in the middle leaves none of the run persisted.
    let run = vec![
        item("logical-1", 1, "a", "a0"),
        item("logical-1", 2, "b", "b0"),
        item("logical-1", 2, "c", "c0"),
    ];
    let conflict = store
        .swarm_append_items(&run, None)
        .await
        .expect_err("duplicate seq inside the run");
    assert!(matches!(conflict, StoreError::Conflict(_)), "{conflict:?}");
    assert_eq!(
        fixture.count("swarm_items").await,
        0,
        "a failed run leaves no row behind"
    );

    // The progress update is part of the same unit: a missing session rolls the
    // items back too.
    let missing = store
        .swarm_append_items(
            &[item("logical-1", 1, "a", "a0")],
            Some(SwarmSessionUpdate {
                logical_id: "logical-absent".to_owned(),
                state: SessionState::Running,
                last_item_seq: 1,
                last_activity_at: now(),
            }),
        )
        .await
        .expect_err("the session does not exist");
    assert!(matches!(missing, StoreError::NotFound(_)), "{missing:?}");
    assert_eq!(fixture.count("swarm_items").await, 0);

    // A successful run commits items and the cursor together.
    store
        .swarm_append_items(
            &[item("logical-1", 1, "a", "a0")],
            Some(SwarmSessionUpdate {
                logical_id: "logical-1".to_owned(),
                state: SessionState::Running,
                last_item_seq: 1,
                last_activity_at: now(),
            }),
        )
        .await
        .expect("append run");
    let session_row = store
        .swarm_get_session("logical-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(session_row.state, SessionState::Running);
    assert_eq!(session_row.last_item_seq, 1);
    assert_eq!(fixture.count("swarm_items").await, 1);

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn concurrent_appends_leave_one_row_and_a_conflict() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = Arc::new(fixture.store().await);
    store
        .swarm_upsert_session(session("logical-1", "/workspace/a"))
        .await
        .expect("seed");

    let first = {
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            store
                .swarm_append_item(item("logical-1", 1, "a", "a0"))
                .await
        })
    };
    let second = {
        let store = Arc::clone(&store);
        tokio::spawn(async move {
            store
                .swarm_append_item(item("logical-1", 1, "b", "b0"))
                .await
        })
    };
    let outcomes = [first.await.expect("join"), second.await.expect("join")];
    assert_eq!(
        outcomes.iter().filter(|outcome| outcome.is_ok()).count(),
        1,
        "the primary key arbitrates the race: {outcomes:?}"
    );
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, Err(StoreError::Conflict(_)))),
        "the loser sees a conflict so it can reload MAX(seq): {outcomes:?}"
    );
    assert_eq!(fixture.count("swarm_items").await, 1);

    store.close().await.expect("close");
    fixture.close().await;
}
