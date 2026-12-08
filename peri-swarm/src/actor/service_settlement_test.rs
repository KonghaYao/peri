//! #730: Mini startup reconciliation, graceful-exit settlement and the
//! `session.error` projection.
//!
//! These tests own a real [`AcpSwarmService`] with a live runtime (in-memory
//! ACP transport) and the persisted rows a previous host leaves behind.

use super::*;
use crate::domain::{SessionStatus, TurnStatus};
use crate::store::SwarmTurnRow;

pub(super) async fn accept_turn(fixture: &Fixture) -> crate::service::PendingTurn {
    let mut input = steer_submission("settlement-input", "wait for the host");
    input.mode = InputMode::Turn;
    fixture
        .service
        .accept_input(&logical_id(), input)
        .await
        .unwrap()
        .pending_turn
        .expect("输入已受理，尚未执行")
}

/// Persisted half of a turn whose terminal never reached the store: the session
/// is `running` and the turn row is open, with no live runtime owning it.
pub(super) async fn seed_stale_turn(store: &MemorySwarmStore, turn_id: &str) {
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: LOGICAL_ID.to_owned(),
            turn_id: turn_id.to_owned(),
            status: TurnStatus::InProgress,
            created_at: 100,
            started_at: Some(100),
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await
        .unwrap();
    store
        .swarm_update_session(crate::store::SwarmSessionUpdate {
            logical_id: LOGICAL_ID.to_owned(),
            state: SessionState::Running,
            last_item_seq: 0,
            last_activity_at: peri_time::now_utc_rfc3339(),
        })
        .await
        .unwrap();
}

/// Mini startup reconciliation: one process, so every persisted `running` row
/// and open turn belongs to the previous host.
#[tokio::test]
async fn mini_startup_settles_running_sessions_and_open_turns() {
    let store = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row(Vec::new()))
        .await
        .expect("session row");
    seed_stale_turn(&store, "turn_stale").await;
    // A crash between `state=running` and the turn upsert leaves no turn row.
    store
        .swarm_upsert_session(SwarmSessionRow {
            logical_id: "agent-running-only".to_owned(),
            root_session_id: "0192f0c5-0000-7000-8000-000000000002".to_owned(),
            actor_key: "agent/agent-running-only".to_owned(),
            state: SessionState::Running,
            ..session_row(Vec::new())
        })
        .await
        .expect("running session");

    let service = AcpSwarmService::new(store.clone(), ActorServiceConfig::default());
    let settled = service
        .settle_ownerless_sessions()
        .await
        .expect("startup settlement");
    assert_eq!(settled, 2);

    let row = store.swarm_get_session(LOGICAL_ID).await.unwrap().unwrap();
    assert_eq!(row.state, SessionState::Idle);
    let turn = service.get_turn(&logical_id(), "turn_stale").await.unwrap();
    assert_eq!(turn.status, "failed");
    assert_eq!(
        turn.error.as_ref().unwrap()["message"],
        json!("the host exited before the turn reached a terminal")
    );
    assert_eq!(
        store
            .swarm_get_session("agent-running-only")
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::Idle
    );
    let view = service.get_session(&logical_id()).await.unwrap();
    assert_eq!(view.status, SessionStatus::Idle);
}

/// Graceful shutdown closes in-flight turns before the store goes away.
#[tokio::test]
async fn shutdown_settles_the_inflight_turn() {
    let fixture = fixture(false).await;
    let pending = accept_turn(&fixture).await;
    let turn_id = pending.turn_id.clone();
    let service = Arc::clone(&fixture.service);
    let running = tokio::spawn(async move { service.run_pending_turn(pending).await });
    host_request(&fixture.server, "session/prompt").await;

    let reports = fixture
        .service
        .shutdown_all_and_settle(Duration::from_millis(250))
        .await;
    assert_eq!(reports.len(), 1);
    assert!(
        !fixture.store.swarm_has_open_turn(LOGICAL_ID).await.unwrap(),
        "a clean shutdown must not leave an open turn"
    );
    let row = fixture
        .store
        .swarm_get_session(LOGICAL_ID)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(row.state, SessionState::Running);
    let turn = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, &turn_id)
        .await
        .unwrap()
        .expect("the turn row exists");
    assert!(!turn.status.is_open());

    // The prompt future observes the closed transport and finishes; do not let
    // it outlive the test.
    if tokio::time::timeout(Duration::from_secs(2), running)
        .await
        .is_err()
    {
        // The row is already terminal; an abandoned task only waits on a
        // transport the shutdown closed.
    }
}
