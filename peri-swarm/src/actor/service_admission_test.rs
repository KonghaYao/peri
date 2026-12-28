use super::*;

#[tokio::test]
async fn concurrent_turn_inputs_cannot_both_write_receipts_while_idle() {
    let fixture = fixture(false).await;
    let id = logical_id();
    let mut first = steer_submission("first", "one");
    first.mode = InputMode::Turn;
    let mut second = steer_submission("second", "two");
    second.mode = InputMode::Turn;

    // Two concurrent openers: the admission lets exactly one commit the
    // receipt + item + reservation. The other observes the open turn.
    let (first_result, second_result) = tokio::join!(
        fixture.service.accept_input(&id, first.clone()),
        fixture.service.accept_input(&id, second.clone())
    );
    first_result.expect("first input accepted");
    let error = second_result.expect_err("a pending turn blocks a competing opener");
    assert_eq!(error.code(), ErrorCode::TurnInProgress);
    let pending = crate::domain::turn_id_for_input(&first.input_id);
    assert!(fixture.log.has_open_turn());
    assert_unwritten(&fixture.store, &second.input_id).await;
    assert_written(&fixture.store, &first).await;

    open_turn(&fixture.runtime, "req-1", &pending).await;
    close_first_turn(&fixture.runtime).await;
    let retried = fixture
        .service
        .accept_input(&id, second.clone())
        .await
        .unwrap();
    assert_eq!(retried.disposition, Disposition::Inserted);
    assert_eq!(fixture.handoff.pending(), 2);
    assert_written(&fixture.store, &second).await;
}

/// A failed reservation must not be acknowledged as `202 existing` on the same
/// key. The receipt is the only public fact, so a caller that lost the first
/// 503 would be told "accepted" a second time although no turn exists; the
/// replay must return the same 503 and a new key must run exactly once.
#[tokio::test]
async fn a_failed_reservation_replays_as_503_and_a_new_key_runs_once() {
    let fixture = fixture(false).await;
    let id = logical_id();
    let mut input = steer_submission("reserve-failure", "first attempt");
    input.mode = InputMode::Turn;

    fixture.store.fail_next_turn_reservations(3);
    let error = fixture
        .service
        .accept_input(&id, input.clone())
        .await
        .expect_err("the reservation failure is a 503, not a 202");
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    assert_eq!(error.details()["operation"], json!("reserve_turn"));
    assert_eq!(error.details()["inputId"], json!(input.input_id));
    assert_eq!(error.details()["receipt"], json!("failed"));
    assert_eq!(
        fixture
            .store
            .swarm_get_input(LOGICAL_ID, &input.input_id)
            .await
            .unwrap()
            .expect("the failed receipt stays")
            .state,
        InputState::Failed
    );
    let failed_turn = crate::domain::turn_id_for_input(&input.input_id);
    assert!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, &failed_turn)
            .await
            .unwrap()
            .is_none(),
        "a failed reservation writes no turn row"
    );
    assert_no_host_request(&fixture.server);

    // Same key: replaying the failed receipt is the same 503, never a 202.
    let replay = fixture
        .service
        .accept_input(&id, input.clone())
        .await
        .expect_err("a failed receipt must not be replayed as accepted");
    assert_eq!(replay.code(), ErrorCode::QueueUnavailable);
    assert_eq!(replay.details()["operation"], json!("replay_failed_input"));
    assert_eq!(replay.details()["inputId"], json!(input.input_id));
    assert_eq!(replay.details()["receipt"], json!("failed"));
    assert_no_host_request(&fixture.server);

    // A new key is accepted and executes exactly once.
    let mut fresh = steer_submission("after-reserve-failure", "second attempt");
    fresh.mode = InputMode::Turn;
    let fresh_turn = crate::domain::turn_id_for_input(&fresh.input_id);
    let accepted = fixture
        .service
        .accept_input(&id, fresh)
        .await
        .expect("a new key is accepted");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    let new_turn = fresh_turn;
    complete_queued_prompt(&fixture).await;
    assert_eq!(
        fixture
            .service
            .get_turn(&id, &new_turn)
            .await
            .unwrap()
            .status,
        "completed"
    );
    assert!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, &failed_turn)
            .await
            .unwrap()
            .is_none(),
        "the failed key never runs"
    );
}

#[tokio::test]
async fn failed_queued_cancellation_cannot_acknowledge_an_executable_turn() {
    let f = fixture(false).await;
    let id = logical_id();
    let mut user = steer_submission("before-cancel", "hello");
    user.mode = InputMode::Turn;
    f.service.accept_input(&id, user).await.unwrap();
    let mut cancel = steer_submission("cancel-retry", "cancel");
    cancel.kind = InputKind::Control;
    cancel.mode = InputMode::Turn;
    let mut events = f.log.channel().subscribe();
    f.store.fail_next_terminal_writes(1);
    f.service
        .accept_input(&id, cancel.clone())
        .await
        .expect_err("the durable cancellation failed");
    assert!(events.try_recv().is_err(), "no uncommitted cancellation");
    assert!(f.log.has_open_turn());
    assert!(f
        .store
        .swarm_get_input(LOGICAL_ID, &cancel.input_id)
        .await
        .unwrap()
        .is_none());
    f.service.accept_input(&id, cancel).await.unwrap();
    assert!(!f.log.has_open_turn());
    f.handoff.run_next().await.unwrap().unwrap();
    assert_no_host_request(&f.server);
    let turn_id = crate::domain::turn_id_for_input("before-cancel");
    let turn = f
        .store
        .swarm_get_turn(LOGICAL_ID, &turn_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn.status, crate::domain::TurnStatus::Cancelled);
}

async fn complete_queued_prompt(fixture: &Fixture) {
    assert_eq!(fixture.handoff.pending(), 1);
    let handoff = Arc::clone(&fixture.handoff);
    let running = tokio::spawn(async move { handoff.run_next().await.expect("queued turn") });
    let (prompt, params) = host_request(&fixture.server, "_peri/attempt").await;
    let request_id = params["requestId"]
        .as_str()
        .expect("prompt names its turn request")
        .to_owned();
    host_ok(&fixture.server, prompt, json!({ "stopReason": "end_turn" })).await;
    // The prompt reply is not the terminal: the host reports it as
    // an idle `session/update` for the same request id.
    fixture
        .log
        .ingest(
            "session/update",
            &json!({
                "sessionId": LOGICAL_ID,
                "update": {"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"},
                "_meta": {"peri.requestId": request_id},
            }),
        )
        .await;
    running.await.unwrap().unwrap();
    assert_no_host_request(&fixture.server);
    assert_eq!(fixture.handoff.pending(), 0);
}

#[tokio::test]
async fn lost_reservation_reply_still_executes_once_and_releases_the_turn() {
    let f = fixture(false).await;
    let id = logical_id();
    let mut input = steer_submission("lost-reply", "run once");
    input.mode = InputMode::Turn;
    let turn_id = crate::domain::turn_id_for_input(&input.input_id);
    f.store.lose_next_reservation_reply();
    let accepted = f.service.accept_input(&id, input.clone()).await.unwrap();
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert_written(&f.store, &input).await;
    let replay = f.service.accept_input(&id, input.clone()).await.unwrap();
    assert_eq!(replay.disposition, Disposition::Existing);
    complete_queued_prompt(&f).await;
    assert!(!f.log.has_open_turn());
    assert_eq!(
        f.service.get_turn(&id, &turn_id).await.unwrap().status,
        "completed"
    );
    assert_eq!(
        f.store
            .swarm_get_input(LOGICAL_ID, &input.input_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        InputState::HandedOff
    );
    let mut next = steer_submission("after-lost-reply", "next input");
    next.mode = InputMode::Turn;
    assert_eq!(
        f.service.accept_input(&id, next).await.unwrap().disposition,
        Disposition::Inserted
    );
}

#[tokio::test]
async fn existing_terminal_drops_only_the_local_pending_turn() {
    let f = fixture(false).await;
    let mut input = steer_submission("already-done", "do not prompt again");
    input.mode = InputMode::Turn;
    let previous = crate::store::SwarmTurnRow {
        logical_id: LOGICAL_ID.to_owned(),
        turn_id: crate::domain::turn_id_for_input(&input.input_id),
        status: crate::domain::TurnStatus::Completed,
        created_at: 1,
        started_at: Some(2),
        completed_at: Some(3),
        error: None,
        usage: None,
        subagent_id: None,
    };
    f.store.swarm_upsert_turn(previous.clone()).await.unwrap();
    f.service.accept_input(&logical_id(), input).await.unwrap();
    assert!(!f.log.has_open_turn());
    assert_eq!(f.handoff.pending(), 0);
    assert_no_host_request(&f.server);
    let stored = f
        .store
        .swarm_get_turn(LOGICAL_ID, &previous.turn_id)
        .await
        .unwrap();
    assert_eq!(stored, Some(previous));
}
