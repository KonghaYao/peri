//! Steer terminal and rollback tests.
//!
//! Child module of `reader_test.rs`; shares its fixtures and imports.

use super::*;

#[tokio::test]
async fn a_failed_steer_handoff_closes_the_turn_with_the_prompt_terminal() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // The steer owns the turn, so the cancelled prompt attempt's terminal does
    // not close it yet.
    let epoch = log.note_steer();
    assert_eq!(epoch, 1);
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "cancelled", "requestId": "req-1" }),
    )
    .await;
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert!(
        !drain(&mut events)
            .iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))),
        "a steered attempt's terminal is not the turn's"
    );

    // The handoff failed: the kept terminal closes the turn instead of leaving
    // it open until the prompt's terminal timeout.
    log.abandon_steer(epoch).await;
    assert!(log.active_turn().is_none(), "the turn must not stay open");
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { stop_reason, .. })
                if stop_reason == "cancelled"
        )),
        "the reply's own stop reason closes the turn: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

#[tokio::test(start_paused = true)]
async fn a_steer_admitted_while_settling_keeps_the_turn_open() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
                .await;
        })
    };
    // Paused time advances only after ready tasks yield, so `finish_turn` is
    // already waiting inside `settle`.
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(log.note_steer(), 1);
    finishing.await.expect("finish_turn");

    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert_eq!(log.steer_generation(), 1);
    assert!(log.steer_pending());
    assert!(!drain(&mut events)
        .iter()
        .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))));
}

#[tokio::test(start_paused = true)]
async fn a_terminal_kept_by_a_steer_guard_closes_the_turn_when_the_handoff_fails() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
                .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(log.note_steer(), 1);
    tokio::time::sleep(Duration::from_millis(20)).await;
    finishing.await.expect("finish_turn");

    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert_eq!(log.steer_generation(), 1);
    assert!(log.steer_pending());
    assert!(!drain(&mut events)
        .iter()
        .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))));

    log.abandon_steer(1).await;
    assert!(
        log.active_turn().is_none(),
        "the turn must close after the handoff fails"
    );
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { stop_reason, .. })
                if stop_reason == "end_turn"
        )),
        "the completion must carry the kept stop reason: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

#[tokio::test(start_paused = true)]
async fn a_failed_timeout_close_kept_by_a_steer_guard_closes_when_the_handoff_fails() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.finish_turn(
                "req-1",
                TurnOutcome::Failed {
                    code: -32603,
                    message: "agent turn reported no terminal".to_owned(),
                },
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(log.note_steer(), 1);
    tokio::time::sleep(Duration::from_millis(20)).await;
    finishing.await.expect("finish_turn");

    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert_eq!(log.steer_generation(), 1);
    assert!(log.steer_pending());
    assert!(!drain(&mut events)
        .iter()
        .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Failed { .. }))));

    log.abandon_steer(1).await;
    assert!(
        log.active_turn().is_none(),
        "the turn must close after the handoff fails"
    );
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Failed { error, .. })
                if error.code == -32603 && error.message == "agent turn reported no terminal"
        )),
        "the failure must carry the kept code and message: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    // Replaying Failed sets the session to Failed and emits session.failed as usual.
    assert_eq!(row.state, SessionState::Failed);
}

#[tokio::test(start_paused = true)]
async fn a_terminal_decided_on_an_older_epoch_is_not_used_to_close() {
    let Fixture {
        log, mut events, ..
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);

    log.finish_turn_observed(
        "req-1",
        TurnOutcome::Completed("end_turn".into()),
        Some(0),
        None,
    )
    .await;

    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert!(!drain(&mut events)
        .iter()
        .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))));

    log.abandon_steer(1).await;
    assert!(
        log.active_turn().is_none(),
        "the turn must close after the handoff fails"
    );
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { stop_reason, .. })
                if stop_reason == "end_turn"
        )),
        "the completion must carry the stop reason kept for the older epoch: {seen:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_steer_rolled_back_while_settling_lets_the_timeout_close_the_turn() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);

    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.finish_turn(
                "req-1",
                TurnOutcome::Failed {
                    code: -32603,
                    message: "agent turn reported no terminal".to_owned(),
                },
            )
            .await;
        })
    };
    // Under the paused clock, `finish_turn` has its snapshot and is settling.
    tokio::time::sleep(Duration::from_millis(1)).await;
    log.abandon_steer(1).await;
    assert_eq!(log.steer_generation(), 1);
    assert!(!log.steer_pending());
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    finishing.await.expect("finish_turn");

    assert!(
        log.active_turn().is_none(),
        "the timeout closer must still close the turn after a rollback"
    );
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Failed { error, .. })
                if error.code == -32603 && error.message == "agent turn reported no terminal"
        )),
        "the failure must carry the original code and message: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Failed);
}

#[tokio::test(start_paused = true)]
async fn a_stale_decision_epoch_after_rollback_still_closes_the_turn() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);
    log.abandon_steer(1).await;
    assert_eq!(log.steer_generation(), 1);
    assert!(!log.steer_pending());
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));

    log.finish_turn_observed(
        "req-1",
        TurnOutcome::Completed("end_turn".into()),
        Some(1),
        None,
    )
    .await;

    assert!(
        log.active_turn().is_none(),
        "a prior decision must still close the turn after a rollback"
    );
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { stop_reason, .. })
                if stop_reason == "end_turn"
        )),
        "the completion must carry the previously decided stop reason: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// A rollback must not recycle the generation a closer already observed: the
/// closer yields to the second steer and only that steer's run closes the turn.
#[tokio::test(start_paused = true)]
async fn a_rollback_does_not_reuse_the_generation_a_later_steer_advances() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);
    assert_eq!(log.note_steer(), 1);

    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.finish_turn_observed(
                "req-1",
                TurnOutcome::Completed("cancelled".into()),
                Some(1),
                None,
            )
            .await;
        })
    };
    // Under the paused clock the closer already has its generation snapshot and
    // is settling.
    tokio::time::sleep(Duration::from_millis(1)).await;
    log.abandon_steer(1).await;
    assert!(!log.steer_pending());
    // The rollback keeps generation 1, so the next steer must advance to 2
    // instead of handing out the value the closer observed.
    assert_eq!(log.note_steer(), 2);
    assert_eq!(log.steer_generation(), 2);
    assert!(log.steer_pending());
    // The second steer is adopted by its queued run. The claim removes 2 from
    // the unresolved set, so only the changed continuation identity can defer
    // the closer that is already settling.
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
    finishing.await.expect("finish_turn");

    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the stale closer must not close a turn the second steer took over"
    );
    assert!(
        !drain(&mut events)
            .iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))),
        "the yielding closer must not publish a terminal"
    );

    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "end_turn", "requestId": "req-2" }),
    )
    .await;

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
        "the continuation terminal closes the turn, not the retained one"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// A later failed steer must not release a turn an earlier successful steer
/// still owns: only the earlier queued run may terminate it.
#[tokio::test(start_paused = true)]
async fn a_failed_steer_does_not_release_an_earlier_steers_turn() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // Steer A was handed off; the host cancelled the prompt attempt, whose
    // terminal is not the turn's.
    assert_eq!(log.note_steer(), 1);
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "cancelled", "requestId": "req-1" }),
    )
    .await;
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));

    // Steer B fails before A's queued run started. Rolling B back must not
    // replay the retained terminal: steer A still owns the turn.
    assert_eq!(log.note_steer(), 2);
    log.abandon_steer(2).await;
    assert!(log.steer_pending(), "steer A still owns the turn");
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert!(
        !drain(&mut events)
            .iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))),
        "the retained prompt terminal must not close A's turn"
    );

    // A's queued run is adopted and closes the turn with its own terminal.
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
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "end_turn", "requestId": "req-2" }),
    )
    .await;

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
        "the earlier steer's run is the only terminal"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// Two failed steers rolled back out of order: the first rollback leaves the
/// turn owned by the other steer, and only the last one replays the terminal.
#[tokio::test]
async fn out_of_order_steer_rollbacks_release_the_turn_only_at_the_last_one() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    assert_eq!(log.note_steer(), 1);
    assert_eq!(log.note_steer(), 2);
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "cancelled", "requestId": "req-1" }),
    )
    .await;
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));

    // The later steer rolls back first: steer 1 still owns the turn.
    log.abandon_steer(2).await;
    assert!(log.steer_pending(), "steer 1 is still outstanding");
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));
    assert!(
        !drain(&mut events)
            .iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))),
        "one rollback must not replay the retained terminal"
    );

    // The last outstanding steer rolls back: now the retained terminal closes
    // the turn instead of leaving it open until the prompt timeout.
    log.abandon_steer(1).await;
    assert!(log.active_turn().is_none());
    assert!(!log.steer_pending());
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { stop_reason, .. })
                if stop_reason == "cancelled"
        )),
        "the reply's own stop reason closes the turn: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// A rollback admitted during `settle` leaves no steer owning the turn, so the
/// closer must finish its job instead of deferring to the safety net.
#[tokio::test(start_paused = true)]
async fn a_rollback_during_settle_does_not_defer_the_close() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.finish_turn_observed(
                "req-1",
                TurnOutcome::Completed("end_turn".into()),
                Some(0),
                None,
            )
            .await;
        })
    };
    // Under the paused clock the closer already has its snapshot and is
    // settling.
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(log.note_steer(), 1);
    log.abandon_steer(1).await;
    finishing.await.expect("finish_turn");

    assert!(
        log.active_turn().is_none(),
        "a rolled-back steer must not defer the close"
    );
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            StreamEvent::Turn(TurnEvent::Completed { stop_reason, .. })
                if stop_reason == "end_turn"
        )),
        "the closer must publish its terminal: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// The pre-settle guard only yields to a change that still owns the turn: a
/// lone rollback leaves a stale generation behind, and the closer must finish
/// its job instead of deferring to the safety net.
#[tokio::test(start_paused = true)]
async fn a_stale_generation_without_an_owner_does_not_defer_the_close() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    assert_eq!(log.note_steer(), 1);
    log.abandon_steer(1).await;
    assert!(!log.steer_pending(), "the rollback leaves no owner");
    assert_eq!(log.active_turn().as_deref(), Some("req-1"));

    // The expected value is stale, but no steer owns the turn any more.
    log.finish_turn_observed(
        "req-1",
        TurnOutcome::Completed("end_turn".into()),
        Some(0),
        None,
    )
    .await;

    assert!(
        log.active_turn().is_none(),
        "a stale generation without an owner must not defer the close"
    );
    let seen = drain(&mut events);
    let terminals = seen
        .iter()
        .filter(|event| {
            matches!(
                event,
                StreamEvent::Turn(TurnEvent::Completed { .. } | TurnEvent::Failed { .. })
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(terminals.len(), 1, "exactly one terminal: {seen:?}");
    assert!(
        matches!(
            terminals[0],
            StreamEvent::Turn(TurnEvent::Completed { stop_reason, .. }) if stop_reason == "end_turn"
        ),
        "the closer must publish its own terminal: {seen:?}"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}

/// The generation keeps counting across turns, so a late rollback from a closed
/// turn cannot release the next turn's first steer.
#[tokio::test]
async fn a_late_rollback_does_not_release_the_next_turns_steer() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    assert_eq!(log.note_steer(), 1);
    log.finish_turn("req-1", TurnOutcome::Completed("end_turn".into()))
        .await;
    assert!(log.active_turn().is_none());
    drain(&mut events);

    log.begin_turn("req-2", "turn_2").await.expect("turn");
    let generation = log.note_steer();
    assert!(
        generation > 1,
        "the generation must not be reused across turns: {generation}"
    );
    assert!(log.steer_pending());

    log.abandon_steer(1).await;
    assert!(
        log.steer_pending(),
        "a stale rollback must not release the new turn's steer"
    );
    assert_eq!(log.active_turn().as_deref(), Some("req-2"));
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Running);
}

/// Finding A: a continuation terminal already inside `settle` must still close
/// the turn when a steer is noted and rolled back meanwhile.
#[tokio::test(start_paused = true)]
async fn a_rolled_back_steer_does_not_strand_the_continuation_terminal() {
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

    // The continuation terminal reaches `settle`; a second steer is admitted
    // and rolled back while it waits.
    let finishing = {
        let log = Arc::clone(&log);
        tokio::spawn(async move {
            log.ingest(
                "peri/agent_event_done",
                &json!({ "sessionId": "agent-1", "stopReason": "end_turn", "requestId": "req-2" }),
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(log.note_steer(), 2);
    log.abandon_steer(2).await;
    finishing.await.expect("continuation terminal");

    assert_eq!(
        log.active_turn(),
        None,
        "the continuation terminal must close the turn instead of waiting for the safety net"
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

/// Finding B: rolling back a newer steer must not hand the older run the
/// ownership a still-outstanding steer holds.
#[tokio::test]
async fn a_failed_newer_steer_does_not_hand_the_turn_to_the_older_run() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // Steer A's prompt attempt is cancelled, then its queued run continues the
    // turn.
    assert_eq!(log.note_steer(), 1);
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "cancelled", "requestId": "req-1" }),
    )
    .await;
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;

    // B fails while C is still waiting to start.
    assert_eq!(log.note_steer(), 2);
    assert_eq!(log.note_steer(), 3);
    log.abandon_steer(2).await;

    // A's terminal must not close the turn C still owns.
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "end_turn", "requestId": "req-2" }),
    )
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
        "the older run's terminal must not close C's turn"
    );

    // C's queued run takes over and closes the turn.
    log.ingest("peri/agent_event", &queued_run_started("req-3"))
        .await;
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "end_turn", "requestId": "req-3" }),
    )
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

/// The other half of Finding B: with no newer steer outstanding, the adopted
/// run still closes the turn after a rollback.
#[tokio::test]
async fn a_rolled_back_steer_still_lets_the_adopted_run_close_the_turn() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    assert_eq!(log.note_steer(), 1);
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "cancelled", "requestId": "req-1" }),
    )
    .await;
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;

    assert_eq!(log.note_steer(), 2);
    log.abandon_steer(2).await;
    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the adopted run owns the turn"
    );

    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "end_turn", "requestId": "req-2" }),
    )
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

/// A rollback must not replay the prompt attempt's `cancelled` terminal while a
/// live run owns the turn.
#[tokio::test]
async fn a_rolled_back_steer_does_not_replay_the_prompts_terminal_for_a_live_run() {
    let Fixture {
        log,
        store,
        mut events,
    } = fixture().await;
    log.begin_turn("req-1", "turn_1").await.expect("turn");
    drain(&mut events);

    // The steered prompt attempt's terminal is retained; a queued run owns the
    // turn from then on.
    assert_eq!(log.note_steer(), 1);
    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "cancelled", "requestId": "req-1" }),
    )
    .await;
    log.ingest("peri/agent_event", &queued_run_started("req-2"))
        .await;

    // A later steer is rolled back, then the first one too: the set is empty,
    // but the retained prompt terminal still must not close the turn.
    assert_eq!(log.note_steer(), 2);
    log.abandon_steer(2).await;
    log.abandon_steer(1).await;
    assert_eq!(
        log.active_turn().as_deref(),
        Some("req-1"),
        "the live run still owns the turn"
    );
    assert!(
        !drain(&mut events)
            .iter()
            .any(|event| matches!(event, StreamEvent::Turn(TurnEvent::Completed { .. }))),
        "the prompt's cancelled terminal must not be replayed"
    );

    log.ingest(
        "peri/agent_event_done",
        &json!({ "sessionId": "agent-1", "stopReason": "end_turn", "requestId": "req-2" }),
    )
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
        "the run's own terminal is the only one"
    );
    let row = store
        .swarm_get_session("agent-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.state, SessionState::Idle);
}
