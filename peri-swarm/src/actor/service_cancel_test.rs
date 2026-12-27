use super::*;
use crate::domain::{InputState, TurnStatus};

use super::super::set_cancel_settle_wait;

const CANCEL_ID: &str = "0192f0c5-0000-7000-8000-000000000071";

fn cancel_submission(input_id: &str) -> InputSubmission {
    let mut control = steer_submission(input_id, "cancel");
    control.kind = InputKind::Control;
    control.mode = InputMode::Turn;
    control
}

fn running(request_id: &str) -> TurnSlot {
    TurnSlot {
        request_id: request_id.to_owned(),
        started_at: "2026-01-01T00:00:00Z".to_owned(),
        steer_holds: Vec::new(),
    }
}

fn targeted(input_id: &str, turn_id: &str) -> InputSubmission {
    let mut submission = cancel_submission(input_id);
    submission.kind = InputKind::CancelTurn {
        turn_id: turn_id.to_owned(),
    };
    submission
}

async fn host_running(fixture: &Fixture, request_id: &str, kind: &str) {
    fixture
        .log
        .ingest(
            "session/update",
            &json!({
                "sessionId": LOGICAL_ID,
                "update": {"sessionUpdate": "state_update", "state": "running"},
                "_meta": {
                    "peri.requestId": request_id,
                    "peri.generation": "generation-1",
                    "peri.runKind": kind,
                },
            }),
        )
        .await;
}

async fn start_prompt(fixture: &Fixture) {
    open_turn(&fixture.runtime, "prompt-1", "turn_1").await;
    host_running(fixture, "prompt-1", "execution").await;
}

#[tokio::test(start_paused = true)]
async fn immediate_cancel_waits_for_its_own_execution_and_releases_admission() {
    let fixture = fixture(false).await;
    let id = logical_id();
    open_turn(&fixture.runtime, "prompt-1", "turn_1").await;
    let mut cancel = std::pin::pin!(fixture.service.cancel_turn(&id, Some("prompt-1")));
    assert!(futures::poll!(cancel.as_mut()).is_pending());
    assert_no_host_request(&fixture.server);
    assert!(fixture.runtime.gate.admission().try_lock().is_ok());

    // A previous turn or a queued run without an admitted steer cannot authorise a stop.
    host_running(&fixture, "old-prompt", "execution").await;
    host_running(&fixture, "prompt-1", "queued").await;
    assert!(futures::poll!(cancel.as_mut()).is_pending());
    assert_no_host_request(&fixture.server);
    host_running(&fixture, "prompt-1", "execution").await;
    assert!(futures::poll!(cancel.as_mut()).is_pending());
    let message = bounded(fixture.server.recv(), "cancel reached the running host")
        .await
        .unwrap();
    assert!(
        matches!(message, IncomingMessage::Notification { method, .. } if method == "session/cancel")
    );
    fixture
        .log
        .finish_turn("prompt-1", TurnOutcome::Completed("cancelled".into()))
        .await;
    fixture.runtime.gate.clear();
    bounded(cancel, "cancel observed closure").await.unwrap();
    assert_no_host_request(&fixture.server);
    let turn = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn.status, TurnStatus::Cancelled);
}

#[tokio::test(start_paused = true)]
async fn a_prompt_ending_during_startup_cannot_forward_cancel_to_its_successor() {
    let fixture = fixture(false).await;
    let id = logical_id();
    open_turn(&fixture.runtime, "req-1", "turn_1").await;
    let mut cancel = std::pin::pin!(fixture.service.cancel_turn(&id, None));
    assert!(futures::poll!(cancel.as_mut()).is_pending());
    assert_no_host_request(&fixture.server);
    close_first_turn(&fixture.runtime).await;
    open_turn(&fixture.runtime, "req-2", "turn_2").await;
    host_running(&fixture, "req-2", "execution").await;
    bounded(cancel, "old cancellation must finish")
        .await
        .unwrap();
    assert_no_host_request(&fixture.server);
    assert!(fixture.runtime.gate.is_current("req-2"));
}

#[tokio::test(start_paused = true)]
async fn missing_running_frame_rejects_cancel_without_a_receipt() {
    let fixture = fixture(false).await;
    open_turn(&fixture.runtime, "prompt-1", "turn_1").await;
    let error = fixture
        .service
        .accept_input(&logical_id(), targeted(CANCEL_ID, "turn_1"))
        .await
        .expect_err("the host has not confirmed a cancellable execution");
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    assert_eq!(error.details()["reason"], "execution_start_timeout");
    assert_unwritten(&fixture.store, CANCEL_ID).await;
    assert_no_host_request(&fixture.server);
    assert!(fixture.runtime.gate.is_current("prompt-1"));
}

#[tokio::test]
async fn targeted_stop_does_not_cancel_a_new_running_turn_or_record_a_receipt() {
    let fixture = fixture(false).await;
    fixture.log.begin_turn("prompt-2", "turn_2").await.unwrap();
    fixture.runtime.gate.publish(running("prompt-2"));
    let error = fixture
        .service
        .accept_input(&logical_id(), targeted(CANCEL_ID, "turn_1"))
        .await
        .expect_err("a stop for the previous turn must be rejected at admission");
    assert_eq!(error.code(), ErrorCode::SessionConflict);
    assert_no_host_request(&fixture.server);
    assert!(fixture.runtime.gate.is_current("prompt-2"));
    assert!(fixture
        .store
        .swarm_get_input(LOGICAL_ID, CANCEL_ID)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn targeted_stop_only_cancels_its_queued_turn_even_after_a_replay() {
    let fixture = fixture(false).await;
    let id = logical_id();
    let first = crate::domain::turn_id_for_input("first");
    let second = crate::domain::turn_id_for_input("second");
    for input_id in ["first", "second"] {
        let mut input = steer_submission(input_id, "queued");
        input.mode = InputMode::Turn;
        fixture.service.accept_input(&id, input).await.unwrap();
        let result = fixture
            .service
            .accept_input(&id, targeted(CANCEL_ID, &first))
            .await
            .unwrap();
        let expected = if input_id == "first" {
            Disposition::Inserted
        } else {
            Disposition::Existing
        };
        assert_eq!(result.disposition, expected);
    }
    let late = fixture
        .service
        .accept_input(&id, targeted("late", &first))
        .await
        .unwrap_err();
    assert_eq!(late.code(), ErrorCode::SessionConflict);
    let retarget = fixture
        .service
        .accept_input(&id, targeted(CANCEL_ID, &second))
        .await
        .unwrap_err();
    assert_eq!(retarget.code(), ErrorCode::InputConflict);
    let first = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, &first)
        .await
        .unwrap()
        .unwrap();
    let second = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, &second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.status, TurnStatus::Cancelled);
    assert_eq!(second.status, TurnStatus::Queued);
    assert_no_host_request(&fixture.server);
}

#[tokio::test]
async fn targeted_cancel_uses_v2_session_metadata() {
    let fixture = fixture(false).await;
    fixture
        .runtime
        .child
        .cancel(Some(&crate::actor::CancelTarget {
            request_id: "req-1".to_owned(),
            generation: "gen-1".to_owned(),
        }))
        .await
        .unwrap();
    let message = bounded(fixture.server.recv(), "expected a targeted cancel")
        .await
        .unwrap();
    let IncomingMessage::Notification { method, params } = message else {
        panic!("expected a cancellation notification, got {message:?}");
    };
    assert_eq!(method, "session/cancel");
    assert_eq!(
        params,
        json!({
            "sessionId": "sess-approval-test",
            "_meta": {"peri.requestId": "req-1", "peri.generation": "gen-1"}
        })
    );
}

#[tokio::test]
async fn cancel_sends_acp_notification_and_the_terminal_settles_pending_approvals() {
    let fixture = fixture(false).await;
    let approval_id = pending_approval(&fixture).await;
    host_running(&fixture, "prompt-1", "execution").await;
    fixture.runtime.gate.publish(TurnSlot {
        request_id: "prompt-1".to_owned(),
        started_at: "2026-01-01T00:00:00Z".to_owned(),
        steer_holds: Vec::new(),
    });
    let mut events = fixture.log.channel().subscribe();
    let mut control = steer_submission("0192f0c5-0000-7000-8000-000000000071", "cancel");
    control.kind = InputKind::Control;
    control.mode = InputMode::Turn;
    let service = Arc::clone(&fixture.service);
    let request = tokio::spawn(async move { service.accept_input(&logical_id(), control).await });
    let notification = bounded(fixture.server.recv(), "cancel did not reach ACP transport")
        .await
        .expect("notification");
    let IncomingMessage::Notification { method, params } = notification else {
        panic!("expected a cancellation notification, got {notification:?}");
    };
    assert_eq!(method, "session/cancel");
    assert_eq!(params, json!({"sessionId": "sess-approval-test"}));

    // 模拟宿主报告取消终态；通知本身不会替宿主写终态。
    fixture
        .log
        .finish_turn("prompt-1", TurnOutcome::Completed("cancelled".into()))
        .await;
    fixture.runtime.gate.clear();
    let accepted = bounded(request, "cancel acceptance did not return")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert_eq!(
        fixture.handoff.pending(),
        0,
        "a cancel does not open a turn"
    );
    let turn = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn.status, TurnStatus::Cancelled);
    let mut observed = Vec::new();
    while let Ok(event) = events.try_recv() {
        observed.push(event);
    }
    let (_, required) = requires_action_snapshot(&observed).expect("settlement snapshot");
    assert!(required.is_empty());
    let rows = approval_rows(&fixture, &approval_id).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].payload["state"], "settled");
    assert_eq!(rows[1].payload["reason"], "turn_ended");
}

#[tokio::test]
async fn a_cancel_that_never_reaches_the_host_writes_no_receipt() {
    // 关闭的传输：`session/cancel` 下发失败。
    let fixture = fixture(true).await;
    start_prompt(&fixture).await;
    let before = fixture
        .store
        .swarm_last_seq(LOGICAL_ID)
        .await
        .expect("last seq");

    let error = fixture
        .service
        .accept_input(&logical_id(), cancel_submission(CANCEL_ID))
        .await
        .expect_err("a closed transport cannot deliver the cancel");
    // HTTP 503：文案必须说“取消未送达”，不能声称“已受理”。
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    assert!(
        error.message().contains("cancellation"),
        "{}",
        error.message()
    );
    assert_eq!(error.details()["operation"], "session/cancel");
    // n-5：上游 message 不进 details（"Transport closed" 是 ACP 的原文）。
    assert_eq!(error.details()["rpcCode"], -32603);
    assert_eq!(error.details()["reason"], "acp_error");
    assert!(
        !error.details().to_string().contains("Transport closed")
            && !error.message().contains("Transport closed"),
        "the upstream message must not be echoed: {error:?}"
    );
    // 没有留下“已受理”的持久收据：同键可以重新受理。
    assert!(fixture
        .store
        .swarm_get_input(LOGICAL_ID, CANCEL_ID)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        fixture
            .store
            .swarm_last_seq(LOGICAL_ID)
            .await
            .expect("last seq"),
        before
    );
    assert!(fixture.runtime.gate.slot().is_some(), "turn slot kept");
}

#[tokio::test]
async fn a_failed_cancel_redelivery_reports_the_existing_receipt() {
    set_cancel_settle_wait(Duration::from_millis(50));
    // 首次下发成功：收据已写，取消目标已绑定。
    let fixture = fixture(false).await;
    start_prompt(&fixture).await;
    let before = fixture
        .store
        .swarm_last_seq(LOGICAL_ID)
        .await
        .expect("last seq");
    let accepted = bounded(
        fixture
            .service
            .accept_input(&logical_id(), cancel_submission(CANCEL_ID)),
        "first cancel",
    )
    .await
    .expect("delivered cancel is accepted");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert!(bounded(fixture.server.recv(), "first session/cancel")
        .await
        .is_some());

    // 传输关闭后的同键重发失败：收据已存在，文案不能说“未写收据”。
    fixture.runtime.child.close_transport();
    let error = bounded(
        fixture
            .service
            .accept_input(&logical_id(), cancel_submission(CANCEL_ID)),
        "cancel redelivery",
    )
    .await
    .expect_err("a closed transport cannot redeliver the cancel");
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(error.code(), ErrorCode::CancelRedeliveryFailed);
    assert!(
        error.message().contains("receipt already exists"),
        "{}",
        error.message()
    );
    assert!(
        !error.message().contains("no receipt"),
        "a written receipt must not be reported as missing: {}",
        error.message()
    );
    assert_eq!(error.details()["operation"], "session/cancel");
    assert_eq!(error.details()["receipt"], "accepted");
    assert_eq!(error.details()["reason"], "acp_error");
    // 重发失败不删收据，同键仍可再次重试；也不新增 item。
    assert!(fixture
        .store
        .swarm_get_input(LOGICAL_ID, CANCEL_ID)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        fixture
            .store
            .swarm_last_seq(LOGICAL_ID)
            .await
            .expect("last seq"),
        before
    );

    // 传输可用时同键重发成功：202 existing，且不新增 item。
    let fixture = super::fixture(false).await;
    start_prompt(&fixture).await;
    let before = fixture
        .store
        .swarm_last_seq(LOGICAL_ID)
        .await
        .expect("last seq");
    let accepted = bounded(
        fixture
            .service
            .accept_input(&logical_id(), cancel_submission(CANCEL_ID)),
        "first cancel",
    )
    .await
    .expect("delivered cancel is accepted");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert!(bounded(fixture.server.recv(), "first session/cancel")
        .await
        .is_some());
    let replay = bounded(
        fixture
            .service
            .accept_input(&logical_id(), cancel_submission(CANCEL_ID)),
        "cancel replay",
    )
    .await
    .expect("replay");
    assert_eq!(replay.disposition, Disposition::Existing);
    assert!(
        bounded(fixture.server.recv(), "re-delivered session/cancel")
            .await
            .is_some()
    );
    assert_eq!(
        fixture
            .store
            .swarm_last_seq(LOGICAL_ID)
            .await
            .expect("last seq"),
        before
    );
    set_cancel_settle_wait(Duration::from_secs(0));
}

#[tokio::test]
async fn a_timed_out_cancel_is_delivered_again_on_the_same_key_without_new_items() {
    let fixture = fixture(false).await;
    // 宿主收到取消但不应答终态：等待窗口到期后仍必须以 202 返回。
    set_cancel_settle_wait(Duration::from_millis(50));
    start_prompt(&fixture).await;
    let before = fixture
        .store
        .swarm_last_seq(LOGICAL_ID)
        .await
        .expect("last seq");

    let accepted = bounded(
        fixture
            .service
            .accept_input(&logical_id(), cancel_submission(CANCEL_ID)),
        "cancel acceptance",
    )
    .await
    .expect("delivered cancel is accepted");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    let first = bounded(fixture.server.recv(), "first session/cancel")
        .await
        .expect("notification");
    assert!(
        matches!(first, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{first:?}"
    );
    // 已送达但宿主未确认：收据存在且仍是 accepted。
    let receipt = fixture
        .store
        .swarm_get_input(LOGICAL_ID, CANCEL_ID)
        .await
        .unwrap()
        .expect("receipt");
    assert_eq!(receipt.state, InputState::Accepted);
    assert_eq!(
        fixture.runtime.gate.slot().expect("slot").request_id,
        "prompt-1"
    );

    // 同键重放：目标 turn 仍在 slot → 重新下发 session/cancel，返回 existing。
    let replay = bounded(
        fixture
            .service
            .accept_input(&logical_id(), cancel_submission(CANCEL_ID)),
        "cancel replay",
    )
    .await
    .expect("replay");
    assert_eq!(replay.disposition, Disposition::Existing);
    let second = bounded(fixture.server.recv(), "re-delivered session/cancel")
        .await
        .expect("notification");
    assert!(
        matches!(second, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{second:?}"
    );
    // 重试不新增 item。
    assert_eq!(
        fixture
            .store
            .swarm_last_seq(LOGICAL_ID)
            .await
            .expect("last seq"),
        before
    );

    // 目标 turn 离开 slot 后，后来的 turn 不会被同键重放误取消。
    fixture.runtime.gate.publish(running("prompt-2"));
    let replay = bounded(
        fixture
            .service
            .accept_input(&logical_id(), cancel_submission(CANCEL_ID)),
        "cancel replay after the turn ended",
    )
    .await
    .expect("replay");
    assert_eq!(replay.disposition, Disposition::Existing);
    let quiet = tokio::time::timeout(Duration::from_millis(100), fixture.server.recv()).await;
    assert!(
        quiet.is_err(),
        "a later turn must not be cancelled: {quiet:?}"
    );
    assert_eq!(
        fixture
            .store
            .swarm_last_seq(LOGICAL_ID)
            .await
            .expect("last seq"),
        before
    );
    set_cancel_settle_wait(Duration::from_secs(0));
}

#[tokio::test]
async fn waiting_cancel_preserves_started_at_and_usage() {
    let fixture = fixture(false).await;
    super::waiting_tests::open_waiting_turn(&fixture, "prompt-1", "turn_1").await;
    let before = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.status, TurnStatus::Waiting);
    assert!(before.started_at.is_some());
    assert_eq!(before.usage.unwrap()["input_tokens"], 7);

    let accepted = bounded(
        fixture
            .service
            .accept_input(&logical_id(), cancel_submission(CANCEL_ID)),
        "waiting cancel returns",
    )
    .await
    .expect("a waiting turn can be cancelled");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    let notification = bounded(fixture.server.recv(), "waiting cancel reaches the host")
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );

    let cancelled = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.status, TurnStatus::Cancelled);
    assert_eq!(cancelled.started_at, before.started_at);
    assert_eq!(cancelled.usage.unwrap()["input_tokens"], 7);
    assert!(cancelled.completed_at.is_some());
    assert_eq!(cancelled.error, None);
    assert!(!fixture.log.has_open_turn());
    assert!(!fixture.log.is_waiting_turn());
}

#[tokio::test]
async fn cancel_turn_without_expected_closes_a_waiting_turn() {
    let fixture = fixture(false).await;
    super::waiting_tests::open_waiting_turn(&fixture, "prompt-1", "turn_1").await;
    let before = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    bounded(
        fixture.service.cancel_turn(&logical_id(), None),
        "direct waiting cancel returns",
    )
    .await
    .expect("cancel_turn closes the waiting turn");
    let notification = bounded(fixture.server.recv(), "session/cancel notification")
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );
    let turn = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(turn.status, TurnStatus::Cancelled);
    assert_eq!(turn.started_at, before.started_at);
    assert_eq!(turn.usage.unwrap()["input_tokens"], 7);
    assert!(turn.completed_at.is_some());
    assert_eq!(turn.error, None);
}

async fn expect_session_cancel(fixture: &Fixture, reason: &str) {
    let notification = bounded(fixture.server.recv(), reason)
        .await
        .expect("notification");
    assert!(
        matches!(notification, IncomingMessage::Notification { ref method, .. } if method == "session/cancel"),
        "{notification:?}"
    );
}

/// Run the next turn after an old cancel was queued: its prompt must arrive
/// only after the notification and must not be followed by a late cancel.
async fn run_next_turn_after_cancel(fixture: &Fixture, next_turn: &str) {
    assert_eq!(
        fixture.handoff.pending(),
        1,
        "the new turn is admitted once the old notification is queued"
    );
    let handoff = Arc::clone(&fixture.handoff);
    let running = tokio::spawn(async move { handoff.run_next().await.expect("next turn job") });
    let (prompt, params) = host_request(&fixture.server, "_peri/attempt").await;
    let request_id = params["requestId"]
        .as_str()
        .expect("prompt request id")
        .to_owned();
    assert_no_host_request(&fixture.server);
    fixture
        .log
        .ingest(
            "session/update",
            &super::waiting_tests::waiting_running(&request_id, "execution", "gen-next"),
        )
        .await;
    host_ok(&fixture.server, prompt, json!({ "stopReason": "end_turn" })).await;
    fixture
        .log
        .ingest(
            "session/update",
            &super::waiting_tests::waiting_idle(&request_id, "end_turn", false),
        )
        .await;
    bounded(running, "next turn finishes")
        .await
        .expect("turn task joined")
        .expect("next turn completes");
    let turn = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, next_turn)
        .await
        .expect("read next turn")
        .expect("next turn row");
    assert_eq!(turn.status, TurnStatus::Completed);
}

#[tokio::test]
async fn waiting_cancel_holds_admission_until_its_notification_is_queued() {
    let fixture = fixture(false).await;
    super::waiting_tests::open_waiting_turn(&fixture, "req-1", "turn_1").await;
    let gate = fixture.runtime.child.block_next_cancel().await;
    let service = Arc::clone(&fixture.service);
    let cancel = tokio::spawn(async move { service.cancel_turn(&logical_id(), None).await });
    gate.wait_until_blocked().await;
    assert!(
        fixture.runtime.gate.admission().try_lock().is_err(),
        "waiting cancel must hold admission while its notification is blocked"
    );
    assert!(
        fixture.runtime.gate.steer().try_lock().is_err(),
        "waiting cancel keeps the steer -> admission lock order while notifying"
    );
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .expect("read cancelled turn")
            .expect("cancelled turn row")
            .status,
        TurnStatus::Cancelled
    );
    let next_turn = crate::domain::turn_id_for_input("after-waiting-cancel");
    let mut next = steer_submission("after-waiting-cancel", "next turn");
    next.mode = InputMode::Turn;
    let id = logical_id();
    let mut accepting = std::pin::pin!(fixture.service.accept_input(&id, next));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), accepting.as_mut())
            .await
            .is_err(),
        "a new turn must stay blocked until the cancelled turn's notification is queued"
    );
    assert_eq!(
        fixture.handoff.pending(),
        0,
        "the blocked input did not reach handoff"
    );
    assert!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, &next_turn)
            .await
            .expect("read next turn")
            .is_none(),
        "the blocked input did not open a new turn"
    );
    gate.release();
    bounded(cancel, "waiting cancel returns")
        .await
        .expect("cancel task")
        .expect("waiting cancel result");
    expect_session_cancel(&fixture, "waiting cancel reaches the host").await;
    let accepted = bounded(accepting, "next turn admitted after the notification")
        .await
        .expect("next turn accepted");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    run_next_turn_after_cancel(&fixture, &next_turn).await;
}

#[tokio::test]
async fn expected_waiting_cancel_holds_admission_until_its_followup_notification_is_queued() {
    let fixture = fixture(false).await;
    open_turn(&fixture.runtime, "req-1", "turn_1").await;
    let service = Arc::clone(&fixture.service);
    let cancel =
        tokio::spawn(async move { service.cancel_turn(&logical_id(), Some("req-1")).await });
    // Let the cancel wait for the Attempt's generation before holding
    // admission, then supply it and settle that Attempt into waiting behind
    // the queued cancel.
    tokio::task::yield_now().await;
    let admission = fixture.runtime.gate.admission().lock().await;
    fixture
        .log
        .ingest(
            "session/update",
            &super::waiting_tests::waiting_running("req-1", "execution", "gen-1"),
        )
        .await;
    fixture
        .log
        .ingest(
            "session/update",
            &super::waiting_tests::waiting_idle("req-1", "end_turn", true),
        )
        .await;
    assert!(fixture.log.is_waiting_turn());
    fixture.runtime.gate.clear();
    let gate = fixture.runtime.child.block_next_cancel().await;
    drop(admission);
    gate.wait_until_blocked().await;
    assert!(
        fixture.runtime.gate.admission().try_lock().is_err(),
        "follow-up waiting cancel must hold admission while its notification is blocked"
    );
    assert!(
        fixture.runtime.gate.steer().try_lock().is_err(),
        "follow-up waiting cancel keeps the steer -> admission lock order while notifying"
    );
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, "turn_1")
            .await
            .expect("read cancelled turn")
            .expect("cancelled turn row")
            .status,
        TurnStatus::Cancelled
    );
    let next_turn = crate::domain::turn_id_for_input("after-expected-cancel");
    let mut next = steer_submission("after-expected-cancel", "next turn");
    next.mode = InputMode::Turn;
    let id = logical_id();
    let mut accepting = std::pin::pin!(fixture.service.accept_input(&id, next));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), accepting.as_mut())
            .await
            .is_err(),
        "a new turn must stay blocked until the follow-up notification is queued"
    );
    assert_eq!(
        fixture.handoff.pending(),
        0,
        "the blocked input did not reach handoff"
    );
    assert!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, &next_turn)
            .await
            .expect("read next turn")
            .is_none(),
        "the blocked input did not open a new turn"
    );
    gate.release();
    bounded(cancel, "expected waiting cancel returns")
        .await
        .expect("cancel task")
        .expect("cancel result");
    expect_session_cancel(&fixture, "follow-up cancel reaches the host").await;
    let accepted = bounded(
        accepting,
        "next turn admitted after the follow-up notification",
    )
    .await
    .expect("next turn accepted");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    run_next_turn_after_cancel(&fixture, &next_turn).await;
}
