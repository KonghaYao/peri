//! S4：控制归属、未启动 turn 的取消、退役日志与宿主替换。
//!
//! `service_test.rs` 的子模块，共用其 fixture 与传输替身。

use super::*;
use crate::actor::service::control::TurnGate;
use crate::domain::TurnStatus;

fn cancel_submission(input_id: &str) -> InputSubmission {
    let mut control = steer_submission(input_id, "cancel");
    control.kind = InputKind::Control;
    control.mode = InputMode::Turn;
    control
}

fn slot(request_id: &str) -> TurnSlot {
    TurnSlot {
        request_id: request_id.to_owned(),
        started_at: "2026-01-01T00:00:00Z".to_owned(),
        steer_holds: Vec::new(),
    }
}

/// 已受理未启动的 queued turn：取消写 `Cancelled`，runner 的 claim 直接退出，
/// 绝不向模型发 prompt，也不写第二条终态。
#[tokio::test]
async fn cancelling_a_queued_turn_writes_cancelled_and_never_prompts() {
    let fixture = fixture(false).await;
    let mut events = fixture.log.channel().subscribe();
    let id = logical_id();
    let mut input = steer_submission("queued-input", "queued");
    input.mode = InputMode::Turn;
    fixture
        .service
        .accept_input(&id, input)
        .await
        .expect("accepted");
    assert_eq!(fixture.handoff.pending(), 1);
    let turn_id = crate::domain::turn_id_for_input("queued-input");
    let queued = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, &turn_id)
        .await
        .expect("turn read")
        .expect("queued reservation");
    assert_eq!(queued.status, TurnStatus::Queued);

    let accepted = fixture
        .service
        .accept_input(&id, cancel_submission("queued-cancel"))
        .await
        .expect("a cancel with no running slot takes over the queued turn");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    let cancelled = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, &turn_id)
        .await
        .expect("turn read")
        .expect("cancelled reservation");
    assert_eq!(cancelled.status, TurnStatus::Cancelled);
    assert!(cancelled.completed_at.is_some());
    assert_no_host_request(&fixture.server);

    // The runner that notices the reservation last must not prompt.
    let result = fixture
        .handoff
        .run_next()
        .await
        .expect("the queued job still exists");
    assert!(
        result.is_ok(),
        "a cancelled turn is a clean no-op: {result:?}"
    );
    assert_no_host_request(&fixture.server);
    let after = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, &turn_id)
        .await
        .expect("turn read")
        .expect("cancelled reservation");
    assert_eq!(after.status, TurnStatus::Cancelled);
    assert_eq!(after.completed_at, cancelled.completed_at);
    assert!(!fixture.log.has_open_turn());

    let mut live = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let StreamEvent::Official(frame) = event {
            live.push(frame);
        }
    }
    assert_eq!(
        live.iter()
            .map(OfficialEvent::event_type)
            .collect::<Vec<_>>(),
        [
            "agent.session.turn.created",
            "agent.session.turn.item.added",
            "agent.session.turn.cancelled",
            "agent.session.idle",
        ]
    );
    assert!(matches!(&live[0], OfficialEvent::TurnCreated { turn, .. }
        if turn.id == turn_id && turn.status == "queued" && turn.started_at.is_none()));
    assert!(matches!(&live[2], OfficialEvent::TurnCancelled { turn, .. }
        if *turn == cancelled.to_official()));

    for (cursor, expected) in [
        (EventCursor::START, live.as_slice()),
        (EventCursor::after(1), &live[2..]),
    ] {
        let replay = fixture.service.replay_after(&id, cursor).await.unwrap();
        let frames: Vec<_> = replay
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Official(frame) => Some(frame),
                _ => None,
            })
            .collect();
        assert_eq!(
            frames
                .iter()
                .map(|frame| frame.event_id())
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(OfficialEvent::event_id)
                .collect::<Vec<_>>()
        );
        assert_eq!(frames[frames.len() - 2], &live[2]);
    }
}

/// 取消目标属于受理时的 turn：turn 关闭（或被替换）后，同键重试不能命中新 turn。
#[tokio::test]
async fn a_cancel_target_is_bound_to_the_admitted_turn_only() {
    let gate = TurnGate::new();
    gate.publish(slot("req-1"));
    gate.note_cancel("input-1", "req-1");
    assert_eq!(gate.cancel_target("input-1").as_deref(), Some("req-1"));

    gate.clear();
    assert!(gate.cancel_target("input-1").is_none());
    gate.publish(slot("req-2"));
    assert!(!gate.is_current("req-1"));
    assert!(gate.is_current("req-2"));

    // 迟到的 note 只清理旧条目，不会把取消绑到替换者身上。
    gate.note_cancel("input-2", "req-1");
    assert!(gate.cancel_target("input-2").is_none());
    assert!(gate.cancel_target("input-1").is_none());
}

/// 退役日志拒绝迟到写入与广播；保留的 hub 不接收旧代次的帧。
#[tokio::test]
async fn a_retired_log_rejects_late_appends_and_broadcasts() {
    let fixture = fixture(false).await;
    let mut live = fixture.log.channel().subscribe();
    fixture.log.retire();
    assert!(fixture.log.is_retired());

    let error = fixture
        .log
        .record_user_input(Some("late-input"), "late")
        .await
        .expect_err("a retired log cannot append");
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    fixture
        .log
        .ingest("session/update", &chunk("late-message", "late"))
        .await;
    assert_eq!(
        fixture
            .store
            .swarm_last_seq(LOGICAL_ID)
            .await
            .expect("last seq"),
        0,
        "no late row is persisted"
    );
    assert!(
        live.try_recv().is_err(),
        "no late frame reaches the retained hub"
    );
}

/// 宿主替换：先结算旧审批（actor_lost），再退役日志并停止宿主；hub 保留，
/// 旧 request id 在新代次里不再可答。
#[tokio::test]
async fn host_replacement_settles_approvals_retires_the_log_and_keeps_the_hub() {
    let fixture = fixture(false).await;
    let request_id = pending_approval(&fixture).await;
    let subscription = fixture
        .service
        .open_stream(&logical_id())
        .await
        .expect("pre-subscribe");
    assert_eq!(
        fixture.service.hub_for(LOGICAL_ID).receiver_count(),
        1,
        "the pre-subscription is registered"
    );

    let report = fixture
        .service
        .shutdown_for_replacement(&logical_id())
        .await
        .expect("the ordinary runtime is replaced");
    assert_eq!(report.session_id, "sess-approval-test");
    assert!(!fixture.service.is_live(&logical_id()));
    let rows = approval_rows(&fixture, &request_id).await;
    assert!(
        rows.iter().any(|row| {
            row.payload["state"] == "settled" && row.payload["reason"] == "actor_lost"
        }),
        "replacement settles the old approval before retiring the log: {rows:?}"
    );
    assert!(fixture.log.is_retired());
    assert_eq!(
        fixture.service.hub_for(LOGICAL_ID).receiver_count(),
        1,
        "the hub survives a host replacement"
    );

    // The next host generation has its own log: the old request id is unknown.
    let hub = fixture.service.hub_for(LOGICAL_ID);
    let new_log = Arc::new(ItemLog::new(
        LOGICAL_ID,
        Arc::clone(&fixture.store) as Arc<dyn SwarmStore>,
        hub.sender(),
        hub.tail(),
    ));
    let (client, _server) = mpsc_transport_pair();
    let child = AcpChild::for_test(Arc::new(client), "sess-replacement");
    fixture
        .service
        .publish_runtime(Arc::new(SessionRuntime::new(Arc::new(child), new_log)));
    let error = fixture
        .service
        .respond_required_action(&logical_id(), &request_id, ApprovalDecision::Approve, None)
        .await
        .expect_err("the old approval cannot answer in the new generation");
    assert_eq!(error.code(), ErrorCode::UnknownRequiredAction);
    drop(subscription);
}

/// 已开始的 steer handoff 登记为受管任务并持有活动凭证：调用方 future 被丢弃
/// 后仍完成派发，而且只作用于准入时观察到的 turn。
#[tokio::test]
async fn an_inflight_steer_handoff_is_registered_and_survives_the_caller() {
    let fixture = fixture(false).await;
    open_turn(&fixture.runtime, "req-live", "turn_active").await;
    let submission = steer_submission("steer-late", "late steer");
    let accepting = spawn_steer(&fixture.service, submission.clone());

    // The handoff reached the host and holds a managed task + activity lease.
    let (snapshot, _) = host_request(&fixture.server, "session/input/snapshot").await;
    assert!(
        fixture.service.managed_task_count() >= 1,
        "the steer handoff is registered before it can be dropped"
    );
    accepting.abort();
    assert!(accepting.await.unwrap_err().is_cancelled());

    host_ok(&fixture.server, snapshot, json!({ "generation": "gen-1" })).await;
    let (dispatch, enqueued, dispatched) = reach_dispatch_after_snapshot(&fixture.server).await;
    assert_eq!(enqueued, "steer-late");
    assert_eq!(dispatched, "steer-late");
    host_ok(&fixture.server, dispatch, json!({ "ok": true })).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while fixture.service.managed_task_count() > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(fixture.service.managed_task_count(), 0);
    assert_eq!(
        fixture.runtime.log.active_turn().as_deref(),
        Some("req-live")
    );
    assert!(fixture.runtime.log.steer_pending());
    assert_written(&fixture.store, &submission).await;
}
