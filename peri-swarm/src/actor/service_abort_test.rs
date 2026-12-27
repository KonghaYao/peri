use super::*;
use crate::domain::{SessionStatus, TurnStatus};
use crate::service::{ProductionSwarmService, SwarmService};

async fn accept_turn(fixture: &Fixture) -> String {
    let mut input = steer_submission("abort-input", "wait for the host");
    input.mode = InputMode::Turn;
    fixture
        .service
        .accept_input(&logical_id(), input)
        .await
        .unwrap();
    assert_eq!(fixture.handoff.pending(), 1, "输入已受理，尚未执行");
    crate::domain::turn_id_for_input("abort-input")
}

/// [回归测试] actor 停止时，不等 ACP prompt 应答也会先写 failed 终态。
#[tokio::test]
async fn actor_stop_settles_the_open_turn_before_releasing_the_slot() {
    let fixture = fixture(false).await;
    let pending = accept_turn(&fixture).await;
    let turn_id = pending.clone();
    let handoff = Arc::clone(&fixture.handoff);
    let running = tokio::spawn(async move { handoff.run_next().await.expect("queued turn") });
    host_request(&fixture.server, "_peri/attempt").await;
    assert_eq!(
        fixture
            .service
            .get_turn(&logical_id(), &turn_id)
            .await
            .unwrap()
            .status,
        TurnStatus::InProgress.as_str()
    );
    fixture.service.actor_stop.cancel();
    let error = bounded(running, "actor 停止必须结算 turn")
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    let turn = fixture
        .service
        .get_turn(&logical_id(), &turn_id)
        .await
        .unwrap();
    assert_eq!(turn.status, TurnStatus::Failed.as_str());
    assert!(turn.completed_at.is_some());
    let service = ProductionSwarmService::with_commands(
        fixture.store.clone(),
        None,
        AcpSwarmService::new(fixture.store.clone(), ActorServiceConfig::cluster_closed()),
    );
    let session = service.retrieve_session(&logical_id()).await.unwrap();
    assert_eq!(session.status, SessionStatus::Failed);
    assert!(!fixture.store.swarm_has_open_turn(LOGICAL_ID).await.unwrap());
    let mut cancel = steer_submission("abort-cancel", "cancel");
    cancel.kind = InputKind::Control;
    cancel.mode = InputMode::Turn;
    let accepted = service.accept_input(&logical_id(), cancel).await.unwrap();
    assert_eq!(accepted.disposition, Disposition::Inserted);
    service.delete_session(&logical_id()).await.unwrap();
    assert!(fixture
        .store
        .swarm_get_session(LOGICAL_ID)
        .await
        .unwrap()
        .is_none());
}

/// [回归测试] future 在 begin_turn 提升预留行之前被 abort，也不能遗留已受理的 turn。
#[tokio::test]
async fn dropped_turn_future_settles_a_partially_opened_turn() {
    let fixture = fixture(false).await;
    let pending = accept_turn(&fixture).await;
    let turn_id = pending.clone();
    let handoff = Arc::clone(&fixture.handoff);
    let guard = fixture.log.lock_seq_for_test().await;
    let mut slot = fixture.runtime.gate.subscribe();
    let running = tokio::spawn(async move { handoff.run_next().await.expect("queued turn") });
    drop(
        bounded(slot.wait_for(Option::is_some), "turn 占用 slot")
            .await
            .unwrap(),
    );
    // The runner claimed the reservation (`queued → in_progress`) inside the
    // admission before it blocked on the seq lock; `begin_turn` has not written
    // the terminal yet.
    assert_eq!(
        fixture
            .store
            .swarm_get_turn(LOGICAL_ID, &turn_id)
            .await
            .unwrap()
            .expect("acceptance reserves the turn")
            .status,
        TurnStatus::InProgress
    );
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert!(slot.borrow().is_some(), "终态写入前不能释放 slot");
    drop(guard);
    drop(
        bounded(slot.wait_for(Option::is_none), "终态写入后释放 slot")
            .await
            .unwrap(),
    );
    let turn = fixture
        .service
        .get_turn(&logical_id(), &turn_id)
        .await
        .unwrap();
    assert_eq!(turn.status, TurnStatus::Failed.as_str());
    assert!(turn.completed_at.is_some());
}
