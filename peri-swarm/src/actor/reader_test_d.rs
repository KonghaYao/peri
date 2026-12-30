//! Completion flush and usage tests.
//!
//! Child module of `reader_test.rs`; shares its fixtures and imports.

use super::*;

/// F1: a completion flush whose first store group fails keeps the group that
/// did commit. The committed row is broadcast before the failure is reported,
/// and the turn ends failed instead of "completed without that text".
#[tokio::test]
async fn a_partially_failed_completion_flush_broadcasts_the_committed_row() {
    let memory = Arc::new(MemorySwarmStore::new());
    memory
        .swarm_upsert_session(session_row())
        .await
        .expect("session row");
    let store: Arc<dyn SwarmStore> = memory.clone();
    let (channel, mut events) = broadcast::channel(64);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    // The oversized stream owns the first store group (the batch splitter
    // isolates a >8 KiB payload); the small stream follows in its own group.
    let big = "x".repeat(9_000);
    log.ingest("session/update", &chunk_for("msg-big", &big))
        .await;
    log.ingest("session/update", &chunk_for("msg-small", "tail"))
        .await;
    drain(&mut events);

    // Reject the first group and its one redelivery. The second group still commits.
    memory.fail_next_appends(2);
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    let written = items(&seen);
    assert_eq!(
        written.len(),
        1,
        "the committed group is broadcast; the failed one is not: {seen:?}"
    );
    assert_eq!(written[0].payload["messageId"], json!("msg-small"));
    assert_eq!(written[0].payload["text"], json!("tail"));
    assert_eq!(written[0].payload["complete"], json!(true));
    let committed_position = seen
        .iter()
        .position(|event| matches!(event, StreamEvent::Item(_)))
        .expect("the committed row is broadcast");
    let terminal_position = seen
        .iter()
        .position(|event| matches!(event, StreamEvent::Turn(TurnEvent::Failed { .. })))
        .expect("the failed terminal follows");
    assert!(
        committed_position < terminal_position,
        "the committed group must be broadcast before the turn failure: {seen:?}"
    );
    assert!(
        matches!(
            seen.iter()
                .find(|event| matches!(event, StreamEvent::Turn(_))),
            Some(StreamEvent::Turn(TurnEvent::Failed { .. }))
        ),
        "a flush error fails the turn instead of completing it: {seen:?}"
    );
    assert!(
        !official_types(&seen).contains(&"agent.session.turn.completed"),
        "no successful terminal may follow a failed flush: {seen:?}"
    );

    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(
        rows.len(),
        1,
        "only the committed group is durable: {rows:?}"
    );
    assert_eq!(rows[0].payload["messageId"], json!("msg-small"));
    assert_eq!(store.swarm_last_seq("agent-1").await.expect("seq"), 1);
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Failed);
}

/// F1: a flush that persists nothing must not end as a normal
/// `turn.completed` ("successful but no text"). The visible failure is the
/// turn terminal and the session state.
#[tokio::test]
async fn a_completion_flush_that_persists_nothing_fails_the_turn() {
    let memory = Arc::new(MemorySwarmStore::new());
    memory
        .swarm_upsert_session(session_row())
        .await
        .expect("session row");
    let store: Arc<dyn SwarmStore> = memory.clone();
    let (channel, mut events) = broadcast::channel(64);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest("session/update", &chunk("hello")).await;
    drain(&mut events);

    // Exercise a persistent outage through the retry, not a transient rejection.
    memory.fail_next_appends(2);
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;

    let seen = drain(&mut events);
    assert!(
        items(&seen).is_empty(),
        "the rejected merged row is not broadcast: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Failed { .. }))),
        "the turn terminal reports the failure: {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))),
        "a turn whose whole output was lost is not completed: {seen:?}"
    );
    let types = official_types(&seen);
    assert!(
        !types.contains(&"agent.session.turn.completed"),
        "no official completion either: {types:?}"
    );
    assert!(
        types.contains(&"agent.session.turn.failed"),
        "the official terminal is a failure: {types:?}"
    );
    assert_eq!(store.swarm_last_seq("agent-1").await.expect("seq"), 0);
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Failed);
}

/// A cancelled turn keeps its cancelled terminal even when its completion row
/// cannot be persisted: the user's cancel is the outcome, the lost text is
/// logged, and the session still returns to idle. Before the fix the flush
/// failure rewrote `Completed("cancelled")` into `Failed`, so the cancel
/// vanished from the live frames, `turns.retrieve` and the session state.
#[tokio::test]
async fn a_cancelled_turn_stays_cancelled_when_its_completion_flush_fails() {
    let memory = Arc::new(MemorySwarmStore::new());
    memory
        .swarm_upsert_session(session_row())
        .await
        .expect("session row");
    let store: Arc<dyn SwarmStore> = memory.clone();
    let (channel, mut events) = broadcast::channel(64);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest("session/update", &chunk("hello")).await;
    drain(&mut events);

    memory.fail_next_appends(2);
    log.finish_turn("req-1", TurnOutcome::Completed("cancelled".into()))
        .await;

    let seen = drain(&mut events);
    assert!(
        items(&seen).is_empty(),
        "the lost completion row is not broadcast: {seen:?}"
    );
    let terminals: Vec<_> = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "cancelled")],
        "the cancel terminal survives a lost completion row: {seen:?}"
    );
    let types = official_types(&seen);
    assert!(
        !types.contains(&"agent.session.turn.completed"),
        "a cancelled turn must not signal success: {types:?}"
    );
    assert!(
        !types.contains(&"agent.session.turn.failed"),
        "a cancel must not be rewritten as a failure: {types:?}"
    );
    assert!(
        !types.contains(&"agent.session.failed"),
        "the session is not failed by a lost completion row: {types:?}"
    );
    let official = seen
        .iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnCancelled { turn, .. }) => Some(turn),
            _ => None,
        })
        .expect("turn.cancelled");
    assert_eq!(official.status, "cancelled");

    let turn = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("turn row")
        .expect("row");
    assert_eq!(
        turn.status,
        TurnStatus::Cancelled,
        "turns.retrieve keeps reporting the cancel"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// F3: a delta staged before its stream's terminal is not broadcast after the
/// merged row; the merged row itself still goes out.
#[tokio::test]
async fn a_staged_delta_is_dropped_when_its_stream_closed_before_the_flush() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // Stage the chunk without flushing it, then let the terminal close the
    // stream: this is the interleaving the broadcast-time check must catch.
    let mut staged = StagedItems::default();
    for event in crate::actor::projection::project("session/update", &chunk("hi")) {
        if let crate::actor::projection::Projected::Item(item) = event {
            log.stage_item(item, &mut staged);
        }
    }
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let terminal = drain(&mut events);
    assert_eq!(items(&terminal).len(), 1, "the merged row is written");
    assert_eq!(items(&terminal)[0].payload["text"], json!("hi"));

    log.flush_staged(&mut staged).await;
    let after = drain(&mut events);
    assert!(
        deltas(&after).is_empty(),
        "a delta must not follow its stream's complete row: {after:?}"
    );
    let rows = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1, "the dropped delta wrote nothing: {rows:?}");
}

/// One `usage_update` as `peri-acp` emits it when `token_stats` is negotiated.
fn usage_update(
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
    used: u64,
    size: u64,
) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": {
            "sessionUpdate": "usage_update",
            "used": used,
            "size": size,
            "_meta": {
                "inputTokens": input,
                "outputTokens": output,
                "cacheReadTokens": cache_read,
                "cacheCreationTokens": cache_creation,
                "requestId": "req-usage",
                "model": "claude-test",
            },
        },
    })
}

/// The call receipt `peri-acp` sends for a call whose provider reported no
/// usage once `peri.usageCoverage` was negotiated.
fn usage_receipt(request_id: &str) -> serde_json::Value {
    json!({
        "sessionId": "agent-1",
        "update": {
            "sessionUpdate": "usage_update",
            "used": 0,
            "size": 200_000,
            "_meta": {
                "tokensReported": false,
                "model": "claude-test",
                "requestId": request_id,
            },
        },
    })
}

/// The turn accumulator is persisted by every observation and by the terminal;
/// no write in between may erase it.
#[tokio::test]
async fn usage_updates_accumulate_into_the_open_turn_and_survive_the_terminal() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    let opening = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(opening.usage, None, "opening a turn observes no usage");

    log.ingest(
        "session/update",
        &usage_update(1_000, 10, 600, 100, 950, 200_000),
    )
    .await;
    let observed = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    let first = observed
        .usage
        .clone()
        .expect("the observation persisted itself");
    assert_eq!(first["input_tokens"], json!(300), "cache leaves input");
    assert_eq!(first["output_tokens"], json!(10));
    assert_eq!(first["cache_read_tokens"], json!(600));
    assert_eq!(first["cache_creation_tokens"], json!(100));
    assert_eq!(first["total_tokens"], json!(1_010));
    assert_eq!(first["context_used"], json!(950));
    assert_eq!(first["context_size"], json!(200_000));
    assert_eq!(first["model"], json!("claude-test"));
    assert_eq!(first["request_id"], json!("req-usage"));
    assert_eq!(first["request_ids"], json!(["req-usage"]));
    assert_eq!(first["calls"], json!(1));
    assert_eq!(first["model_calls"], json!(1));
    assert_eq!(first["coverage"], json!("complete"));

    log.ingest(
        "session/update",
        &usage_update(200, 5, 0, 0, 1_200, 200_000),
    )
    .await;
    let observed = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    let second = observed.usage.expect("second observation");
    assert_eq!(second["input_tokens"], json!(500), "counters add up");
    assert_eq!(second["output_tokens"], json!(15));
    assert_eq!(second["total_tokens"], json!(1_215));
    assert_eq!(
        second["context_used"],
        json!(1_200),
        "context keeps the latest"
    );
    assert_eq!(second["calls"], json!(2));
    assert_eq!(second["model_calls"], json!(2));
    assert_eq!(second["request_ids"], json!(["req-usage", "req-usage"]));

    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let closed = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(closed.status, TurnStatus::Completed);
    assert_eq!(
        closed.usage,
        Some(second.clone()),
        "the terminal write keeps the accumulated usage"
    );
    let frame_usage = drain(&mut events)
        .into_iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnCompleted { usage, .. }) => Some(usage),
            _ => None,
        })
        .expect("turn.completed");
    assert_eq!(
        frame_usage,
        Some(second),
        "the live frame and turns.retrieve agree"
    );
}

/// A receipt-only call must already be visible in `usage_json` after its frame,
/// and the terminal write must not change it into a token count or drop it.
#[tokio::test]
async fn a_call_receipt_is_persisted_frame_by_frame_without_token_counts() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");

    log.ingest("session/update", &usage_receipt("req-receipt-1"))
        .await;
    let observed = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    let first = observed
        .usage
        .clone()
        .expect("a call receipt is a usage fact");
    assert_eq!(first["model_calls"], json!(1));
    assert_eq!(first["coverage"], json!("none"));
    assert_eq!(first["model"], json!("claude-test"));
    assert_eq!(first["request_id"], json!("req-receipt-1"));
    for key in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_creation_tokens",
        "total_tokens",
        "calls",
        "context_used",
        "context_size",
    ] {
        assert!(
            first.get(key).is_none(),
            "`{key}` must stay absent instead of zero: {first}"
        );
    }

    log.ingest("session/update", &usage_receipt("req-receipt-2"))
        .await;
    let observed = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    let second = observed.usage.clone().expect("two receipts");
    assert_eq!(second["model_calls"], json!(2));
    assert_eq!(
        second["request_ids"],
        json!(["req-receipt-1", "req-receipt-2"])
    );

    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let closed = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        closed.usage,
        Some(second.clone()),
        "the terminal keeps the receipt-only accumulation"
    );
    let frame_usage = drain(&mut events)
        .into_iter()
        .find_map(|event| match event {
            StreamEvent::Official(OfficialEvent::TurnCompleted { usage, .. }) => Some(usage),
            _ => None,
        })
        .expect("turn.completed");
    assert_eq!(
        frame_usage,
        Some(second),
        "the live frame and turns.retrieve agree"
    );
}

/// A usage frame that arrives after the terminal belongs to no turn: it must
/// neither extend the closed turn nor leak into the next one.
#[tokio::test]
async fn usage_after_the_terminal_is_not_attributed_to_the_next_turn() {
    let Fixture { log, store, .. } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    log.ingest("session/update", &usage_update(100, 1, 0, 0, 10, 1_000))
        .await;
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    let closed = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    let closed_usage = closed.usage.expect("usage");

    log.ingest(
        "session/update",
        &usage_update(9_999, 999, 0, 0, 999, 1_000),
    )
    .await;
    let still_closed = store
        .swarm_get_turn("agent-1", "turn_1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        still_closed.usage,
        Some(closed_usage),
        "a late usage frame does not change the closed row"
    );

    log.begin_turn("req-2", "turn_2")
        .await
        .expect("second turn");
    let next = store
        .swarm_get_turn("agent-1", "turn_2")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(
        next.usage, None,
        "the next turn starts with a clear accumulator"
    );
}

#[tokio::test]
async fn the_live_session_snapshot_uses_the_persisted_agent_and_tools() {
    let memory = Arc::new(MemorySwarmStore::new());
    let mut row = session_row();
    row.agent_id = "agent_saved".to_owned();
    row.agent.name = Some("Saved".to_owned());
    row.model = Some("saved-model".to_owned());
    row.instructions = Some("saved instructions".to_owned());
    row.mcp_tools = vec![McpToolSpec::new(
        "saved-mcp",
        "https://mcp.example.test/mcp",
    )];
    memory.swarm_upsert_session(row).await.expect("session row");
    let store: Arc<dyn SwarmStore> = memory.clone();
    let (channel, _events) = broadcast::channel(64);
    let log = Arc::new(ItemLog::new(
        "agent-1",
        Arc::clone(&store),
        channel,
        Arc::new(AtomicU64::new(0)),
    ));

    let session = log
        .official_session(crate::domain::SessionStatus::Idle, None)
        .await
        .expect("persisted snapshot");
    assert_eq!(session.agent.id, "agent_saved");
    assert_eq!(session.agent.name.as_deref(), Some("Saved"));
    assert_eq!(session.agent.model, "saved-model");
    assert_eq!(
        session.agent.instructions.as_deref(),
        Some("saved instructions")
    );
    assert_eq!(session.agent.tools.len(), 1);
    assert_eq!(session.agent.tools[0].server_label, "saved-mcp");

    // An unreadable row yields no snapshot: the caller keeps the turn terminal
    // and does not fabricate a `root` session.
    memory
        .swarm_delete_session("agent-1")
        .await
        .expect("delete");
    assert!(log
        .official_session(crate::domain::SessionStatus::Idle, None)
        .await
        .is_none());
}
