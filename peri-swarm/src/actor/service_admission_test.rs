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
    assert_eq!(fixture.handoff.pending(), 1);
    let handoff = Arc::clone(&fixture.handoff);
    let running = tokio::spawn(async move { handoff.run_next().await.expect("queued turn") });
    let (prompt, params) = host_request(&fixture.server, "session/prompt").await;
    let request_id = params["requestId"]
        .as_str()
        .expect("prompt names its turn request")
        .to_owned();
    host_ok(&fixture.server, prompt, json!({ "stopReason": "end_turn" })).await;
    // The prompt reply is not the terminal: the host reports it as
    // `peri/agent_event_done` for the same request id.
    fixture
        .log
        .ingest(
            "peri/agent_event_done",
            &json!({
                "sessionId": LOGICAL_ID,
                "stopReason": "end_turn",
                "requestId": request_id,
            }),
        )
        .await;
    running.await.unwrap().unwrap();
    assert_no_host_request(&fixture.server);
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
