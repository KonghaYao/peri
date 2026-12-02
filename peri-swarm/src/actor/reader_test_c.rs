//! Continuation terminal and grace-close tests.
//!
//! Child module of `reader_test.rs`; shares its fixtures and imports.

use super::*;

#[tokio::test(start_paused = true)]
async fn a_deferred_lost_terminal_close_is_retried() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    let retry_window = Duration::from_secs(5);
    let closing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.close_lost_turn(
                "req-1",
                TurnOutcome::Failed {
                    code: -32603,
                    message: "agent turn reported no terminal".to_owned(),
                },
                retry_window,
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(log.note_steer(), 1);
    tokio::time::sleep(retry_window + Duration::from_secs(1)).await;
    closing.await.expect("close_lost_turn");

    assert!(
        log.active_turn().is_none(),
        "the retry must close a turn whose continuation never reported"
    );
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Failed { error, .. })
                if error.code == -32603 && error.message == "agent turn reported no terminal"
        )),
        "the failure must keep the original code and message: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Failed);
}

#[tokio::test(start_paused = true)]
async fn a_retry_does_not_close_after_the_continuation_terminal() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    let closing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.close_lost_turn(
                "req-1",
                TurnOutcome::Failed {
                    code: -32603,
                    message: "agent turn reported no terminal".to_owned(),
                },
                Duration::from_secs(5),
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(log.note_steer(), 1);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert!(!closing.is_finished());

    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    closing.await.expect("close_lost_turn");

    assert!(log.active_turn().is_none());
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")]
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// The safety net must give a steered continuation its grace: a terminal that
/// arrives first closes the turn and no forced terminal is published.
#[tokio::test(start_paused = true)]
async fn a_grace_close_waits_for_the_continuation_terminal() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);
    log.ingest(
        "peri/agent_event",
        &json!({
            "event_json": json!({
                "type": "user_input_run_started",
                "value": { "request_id": "req-2" },
            })
            .to_string(),
        }),
    )
    .await;

    let grace = Duration::from_secs(5);
    let closing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.close_lost_turn_after_grace(
                "req-1",
                TurnOutcome::Failed {
                    code: -32603,
                    message: "agent turn reported no terminal".to_owned(),
                },
                grace,
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert!(
        !closing.is_finished(),
        "the safety net must wait out the grace period"
    );

    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "end_turn", "requestId": "req-2" }),
    )
    .await;
    closing.await.expect("close_lost_turn_after_grace");

    assert!(log.active_turn().is_none());
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")],
        "the continuation terminal must be the only one"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// Without any continuation terminal the safety net force-closes the turn once
/// the grace expires.
#[tokio::test(start_paused = true)]
async fn a_grace_close_forces_the_turn_after_the_grace_without_terminal() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);
    log.ingest(
        "peri/agent_event",
        &json!({
            "event_json": json!({
                "type": "user_input_run_started",
                "value": { "request_id": "req-2" },
            })
            .to_string(),
        }),
    )
    .await;

    let grace = Duration::from_secs(5);
    let closing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.close_lost_turn_after_grace(
                "req-1",
                TurnOutcome::Failed {
                    code: -32603,
                    message: "agent turn reported no terminal".to_owned(),
                },
                grace,
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    tokio::time::sleep(grace + Duration::from_secs(1)).await;
    closing.await.expect("close_lost_turn_after_grace");

    assert!(
        log.active_turn().is_none(),
        "the safety net must close a turn whose continuation never reported"
    );
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(terminals.len(), 1, "exactly one terminal: {terminals:?}");
    assert!(
        matches!(
            &terminals[0],
            TurnEvent::Failed { error, .. }
                if error.code == -32603 && error.message == "agent turn reported no terminal"
        ),
        "the forced close keeps the original failure: {terminals:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Failed);
}

/// Blocking finding 1: a `user_input_run_started` that reaches the reader only
/// after a later steer was noted must claim the oldest unresolved steer, not
/// the current counter. Inheriting the counter let the older run's `cancelled`
/// terminal close the newer steer's turn while the host still ran it.
#[tokio::test]
async fn a_late_run_started_claims_the_oldest_steer_not_the_current_counter() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // Steer A was dispatched; its run start is still inside the transport's
    // coalescing window when steer C is noted.
    assert_eq!(log.note_steer(), 1);
    assert_eq!(log.note_steer(), 2);

    // A's run start arrives late and claims steer A (1), not the counter (2).
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;
    // The host cancels A's run for C: that terminal must not close the turn C
    // still owns.
    log.ingest("peri/agent_event_done", &run_terminal("req-2", "cancelled"))
        .await;
    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "steer C still owns the turn"
    );
    assert!(
        !drain(&mut events).iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
        )),
        "the superseded run's terminal must not close C's turn"
    );

    // C's run starts, claims C, and its terminal closes the turn.
    log.ingest("peri/agent_event", &queued_run_started("req-3"))
        .await;
    log.ingest("peri/agent_event_done", &run_terminal("req-3", "end_turn"))
        .await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")],
        "only C's terminal closes the turn"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// Blocking finding 2a: a continuation terminal that reached `settle` before a
/// steer was noted is retained, and the failed handoff replays it instead of
/// leaving the turn to the 300s grace.
#[tokio::test(start_paused = true)]
async fn a_retained_continuation_terminal_closes_the_turn_after_the_rollback() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;

    // The continuation terminal passes the filter and waits in `settle`; a
    // second steer is admitted while it waits, so the closer retains it.
    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.ingest("peri/agent_event_done", &run_terminal("req-2", "end_turn"))
                .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(log.note_steer(), 2);
    finishing.await.expect("continuation terminal");

    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the retained terminal must not close the turn steer 2 owns"
    );
    assert!(!drain(&mut events).iter().any(|event| matches!(
        event,
        StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
    )));

    // The handoff failed: the retained continuation terminal closes the turn
    // instead of waiting for the safety net.
    log.abandon_steer(2).await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")]
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// Blocking finding 2b: a continuation terminal that arrives after a newer
/// steer was noted is kept (not dropped), so the failed handoff can still close
/// the turn with it.
#[tokio::test]
async fn a_superseded_continuation_terminal_is_replayed_after_the_rollback() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    assert_eq!(log.note_steer(), 1);
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;
    // Steer 2 is noted before the adopted run reports: the run is superseded.
    assert_eq!(log.note_steer(), 2);
    log.ingest("peri/agent_event_done", &run_terminal("req-2", "end_turn"))
        .await;

    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the superseded terminal must not close the turn steer 2 owns"
    );
    assert!(!drain(&mut events).iter().any(|event| matches!(
        event,
        StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
    )));

    // The steer 2 handoff failed: the kept continuation terminal closes the
    // turn now.
    log.abandon_steer(2).await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")]
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// Each queued run claims the oldest unclaimed steer, so an older run's
/// terminal is stranded instead of closing the turn a later steer owns.
#[tokio::test]
async fn each_queued_run_claims_the_oldest_unclaimed_steer() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    assert_eq!(log.note_steer(), 1);
    assert_eq!(log.note_steer(), 2);
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;
    log.ingest("peri/agent_event", &queued_run_started("req-3"))
        .await;

    // `req-2` owns steer 1, which steer 2 has superseded: its terminal is
    // stranded while `req-3` owns the turn.
    log.ingest("peri/agent_event_done", &run_terminal("req-2", "end_turn"))
        .await;
    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the older run's terminal must not close steer 2's turn"
    );
    assert!(!drain(&mut events).iter().any(|event| matches!(
        event,
        StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
    )));

    log.ingest("peri/agent_event_done", &run_terminal("req-3", "end_turn"))
        .await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")],
        "only the newest run's terminal closes the turn"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// A continuation's terminal replaces the prompt attempt's retained terminal,
/// so the turn closes with the outcome of the run that owned it instead of the
/// `cancelled` attempt a steer interrupted.
#[tokio::test]
async fn a_continuation_terminal_replaces_the_retained_prompt_terminal() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // The steered prompt attempt's `cancelled` terminal is retained first.
    assert_eq!(log.note_steer(), 1);
    log.ingest("peri/agent_event_done", &run_terminal("req-1", "cancelled"))
        .await;
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));

    // The queued run owns the turn from now on; a newer steer supersedes it.
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;
    assert_eq!(log.note_steer(), 2);
    log.ingest("peri/agent_event_done", &run_terminal("req-2", "end_turn"))
        .await;
    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the newer steer still owns the turn"
    );

    // The newer handoff failed: the run's own terminal closes the turn.
    log.abandon_steer(2).await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")],
        "the cancelled prompt terminal must not close a live run's turn"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

#[tokio::test]
async fn a_failed_group_does_not_discard_the_rest_of_the_run() {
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
    drain(&mut events);

    // The oversized tool row sits alone in its durable group; the store rejects
    // that group, and the small item behind it must still be persisted and
    // broadcast.
    memory.fail_next_appends(1);
    let oversized = "x".repeat(9_000);
    log.ingest_batch(vec![
        (
            "session/update".to_owned(),
            tool_call("call-big", &oversized),
        ),
        ("session/update".to_owned(), tool_call("call-small", "tail")),
    ])
    .await;

    assert_eq!(
        store.swarm_last_seq("agent-1").await.expect("seq"),
        1,
        "the surviving group keeps the run's sequence"
    );
    let stored = store
        .swarm_items_after("agent-1", 0, 10)
        .await
        .expect("rows");
    assert_eq!(
        stored.len(),
        1,
        "only the surviving row is stored: {stored:?}"
    );
    assert_eq!(stored[0].payload["toolCallId"], json!("call-small"));
    assert_eq!(stored[0].payload["input"], json!({ "q": "tail" }));

    let broadcast = items(&drain(&mut events));
    assert_eq!(
        broadcast.len(),
        1,
        "the failed group is not broadcast; the surviving row is"
    );
    assert_eq!(broadcast[0].payload["toolCallId"], json!("call-small"));
}

/// Round 9 finding 1: the newer continuation's terminal replaces the retained
/// terminal of the continuation it superseded, so a failed third handoff
/// replays the outcome of the run that owns the turn instead of leaving it to
/// the 300s safety net.
#[tokio::test]
async fn a_newer_continuation_terminal_replaces_the_superseded_one() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // A continues the turn (generation 1); its terminal arrives after B was
    // noted, so it is retained.
    assert_eq!(log.note_steer(), 1);
    log.ingest("peri/agent_event", &queued_run_started("run-a"))
        .await;
    assert_eq!(log.note_steer(), 2);
    log.ingest("peri/agent_event_done", &run_terminal("run-a", "cancelled"))
        .await;
    // A second terminal of the same run keeps the first outcome.
    log.ingest("peri/agent_event_done", &run_terminal("run-a", "end_turn"))
        .await;
    {
        let state = log.state.lock();
        let retained = state
            .suppressed_terminal
            .as_ref()
            .expect("A's terminal is retained");
        assert_eq!(retained.source.as_deref(), Some("run-a"));
        assert_eq!(
            retained.outcome,
            TurnOutcome::Completed("cancelled".to_owned()),
            "the same run's second terminal must not overwrite the first"
        );
    }

    // B claims generation 2 and C supersedes it: B's terminal replaces A's
    // retained one because B is the current continuation.
    log.ingest("peri/agent_event", &queued_run_started("run-b"))
        .await;
    assert_eq!(log.note_steer(), 3);
    log.ingest("peri/agent_event_done", &run_terminal("run-b", "end_turn"))
        .await;
    {
        let state = log.state.lock();
        let retained = state
            .suppressed_terminal
            .as_ref()
            .expect("B's terminal is retained");
        assert_eq!(retained.source.as_deref(), Some("run-b"));
        assert_eq!(
            retained.outcome,
            TurnOutcome::Completed("end_turn".to_owned())
        );
    }
    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "steer C still owns the turn"
    );
    assert!(!drain(&mut events).iter().any(|event| matches!(
        event,
        StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
    )));

    // C's handoff fails: B's terminal closes the turn instead of waiting for
    // the safety net.
    log.abandon_steer(3).await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")]
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// Round 9 finding 3: a closer that observed a continuation's terminal must not
/// close the turn once another run continued it, even though the unresolved
/// maximum fell back to the caller's snapshot when that run claimed its
/// generation.
#[tokio::test]
async fn a_terminal_from_a_run_the_turn_no_longer_continues_does_not_close() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);
    log.ingest("peri/agent_event", &queued_run_started("req-9"))
        .await;

    // A stale closer: it decided on `req-3`'s terminal with no unresolved
    // steer, but `req-9` owns the turn now.
    log.finish_turn_observed(
        "req-1",
        TurnOutcome::Completed("end_turn".to_owned()),
        Some(0),
        Some("req-3"),
    )
    .await;

    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "a superseded run's terminal must not close the adopted run's turn"
    );
    assert!(
        !drain(&mut events).iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
        )),
        "the stale terminal must not be published"
    );
    assert!(
        log.state.lock().suppressed_terminal.is_some(),
        "the stale terminal is kept, not dropped"
    );

    // The adopted run's own terminal closes the turn: the closer yielded only
    // once.
    log.ingest("peri/agent_event_done", &run_terminal("req-9", "end_turn"))
        .await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")]
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// Round 9 finding 3: the prompt attempt's terminal must not close a turn a
/// continuation owns, even when the caller saw no unresolved steer.
#[tokio::test]
async fn a_prompt_terminal_does_not_close_a_turn_a_continuation_owns() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);
    log.ingest("peri/agent_event", &queued_run_started("req-9"))
        .await;

    log.finish_turn_observed(
        "req-1",
        TurnOutcome::Completed("cancelled".to_owned()),
        Some(0),
        None,
    )
    .await;

    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the prompt attempt's terminal must not close the adopted run's turn"
    );
    assert!(
        !drain(&mut events).iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
        )),
        "the prompt terminal must not be published"
    );
    assert!(
        log.state.lock().suppressed_terminal.is_some(),
        "the prompt terminal is kept as the handoff fallback"
    );

    // The adopted run's own terminal closes the turn: the closer yielded only
    // once.
    log.ingest("peri/agent_event_done", &run_terminal("req-9", "end_turn"))
        .await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")]
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// Round 9 finding 3 regression on the production dispatch path: a prompt
/// terminal ingested through `ingest` waits in `settle` while a steer is noted,
/// rolled back, and a second steer is adopted by its queued run. The closer
/// must keep the prompt terminal instead of closing the turn the adopted run
/// now owns.
#[tokio::test(start_paused = true)]
async fn a_prompt_terminal_in_settle_yields_to_a_run_adopted_meanwhile() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // The prompt attempt's real terminal enters the production dispatch path
    // with no steer pending, so the closer decides on `expected = Some(0)` with
    // `source = None` and starts `settle`.
    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.ingest("peri/agent_event_done", &run_terminal("req-1", "cancelled"))
                .await;
        })
    };
    // Under the paused clock the closer already holds its decision snapshot
    // and is waiting in `settle`, whose window is larger than 1ms.
    tokio::time::sleep(Duration::from_millis(1)).await;

    // A steer is admitted and rolled back, then a second steer is handed off
    // and claimed by its queued run: `max_unresolved()` falls back to 0 while a
    // new continuation owns the turn.
    assert_eq!(log.note_steer(), 1);
    log.abandon_steer(1).await;
    assert_eq!(log.note_steer(), 2);
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;
    finishing.await.expect("finish_turn");

    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the prompt terminal must not close the turn the adopted run owns"
    );
    assert!(
        !drain(&mut events).iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
        )),
        "the prompt terminal must not be published"
    );
    {
        let state = log.state.lock();
        let retained = state
            .suppressed_terminal
            .as_ref()
            .expect("the prompt terminal is kept as the handoff fallback");
        assert_eq!(retained.request_id, "req-1");
        assert_eq!(retained.source, None);
        assert_eq!(
            retained.outcome,
            TurnOutcome::Completed("cancelled".to_owned())
        );
    }

    // The adopted run's own terminal is the turn's: it closes the turn and its
    // `end_turn` — not the retained prompt `cancelled` — is published.
    log.ingest("peri/agent_event_done", &run_terminal("req-2", "end_turn"))
        .await;

    assert_eq!(log.active_turn(), None);
    let terminals: Vec<_> = drain(&mut events)
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Turn(
                terminal @ (TurnEvent::Completed { .. } | TurnEvent::Failed { .. }),
            ) => Some(terminal),
            _ => None,
        })
        .collect();
    assert_eq!(
        terminals,
        [TurnEvent::completed("req-1", "turn_1", "end_turn")],
        "only the adopted run's terminal closes the turn"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}
