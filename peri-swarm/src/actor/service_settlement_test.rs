//! #730: Mini startup reconciliation, graceful-exit settlement and the
//! `session.error` projection.
//!
//! These tests own a real [`AcpSwarmService`] with a live runtime (in-memory
//! ACP transport) and the persisted rows a previous host leaves behind.

use super::*;
use crate::domain::{SessionStatus, TurnStatus};
use crate::store::SwarmTurnRow;

pub(super) async fn accept_turn(fixture: &Fixture) -> String {
    let mut input = steer_submission("settlement-input", "wait for the host");
    input.mode = InputMode::Turn;
    fixture
        .service
        .accept_input(&logical_id(), input)
        .await
        .unwrap();
    assert_eq!(fixture.handoff.pending(), 1, "输入已受理，尚未执行");
    crate::domain::turn_id_for_input("settlement-input")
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

    let service = AcpSwarmService::new(store.clone(), ActorServiceConfig::cluster_closed());
    let settled = super::super::settle_ownerless_sessions(store.as_ref(), None)
        .await
        .expect("startup settlement");
    assert_eq!(settled, 2);

    let row = store.swarm_get_session(LOGICAL_ID).await.unwrap().unwrap();
    assert_eq!(row.state, SessionState::Idle);
    let turn = service.get_turn(&logical_id(), "turn_stale").await.unwrap();
    assert_eq!(turn.status, "waiting");
    assert_eq!(turn.started_at, Some(100));
    assert_eq!(turn.completed_at, None);
    assert_eq!(turn.error, None);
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
    assert_eq!(view.status, SessionStatus::InProgress);
}

/// Graceful shutdown closes in-flight turns before the store goes away.
#[tokio::test]
async fn shutdown_settles_the_inflight_turn() {
    let fixture = fixture(false).await;
    let pending = accept_turn(&fixture).await;
    let turn_id = pending.clone();
    let handoff = Arc::clone(&fixture.handoff);
    let running = tokio::spawn(async move { handoff.run_next().await.expect("queued turn") });
    host_request(&fixture.server, "_peri/attempt").await;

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

/// A turn that finished but could not write its terminal is retried by the
/// shutdown before the synthetic settlement. `host_exited` must never overwrite
/// a completed outcome that is still owed to the store.
#[tokio::test]
async fn shutdown_writes_a_retained_terminal_before_settling_as_host_exited() {
    let fixture = fixture(false).await;
    let pending = accept_turn(&fixture).await;
    let turn_id = pending.clone();
    let handoff = Arc::clone(&fixture.handoff);
    let running = tokio::spawn(async move { handoff.run_next().await.expect("queued turn") });
    let (prompt, params) = host_request(&fixture.server, "_peri/attempt").await;
    let request_id = params["requestId"]
        .as_str()
        .expect("prompt names its turn request")
        .to_owned();
    // The model finished, but every bounded terminal write fails: the real
    // outcome is retained in memory and the row stays `in_progress`.
    fixture.store.fail_next_terminal_writes(3);
    host_ok(&fixture.server, prompt, json!({ "stopReason": "end_turn" })).await;
    // The prompt reply is not the terminal: an idle `session/update` is.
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
    let row = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, &turn_id)
        .await
        .unwrap()
        .expect("the opening row stays");
    assert_eq!(row.status, TurnStatus::InProgress);

    let reports = fixture
        .service
        .shutdown_all_and_settle(Duration::from_millis(250))
        .await;
    assert_eq!(reports.len(), 1);
    let turn = fixture
        .service
        .get_turn(&logical_id(), &turn_id)
        .await
        .unwrap();
    assert_eq!(
        turn.status, "completed",
        "the retained terminal wins over host_exited"
    );
    let session = fixture
        .store
        .swarm_get_session(LOGICAL_ID)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session.state, SessionState::Idle);
}

#[tokio::test]
async fn settle_interrupted_queued_fails_in_progress_waits_waiting_stays() {
    let fixture = fixture(false).await;
    for (turn_id, status, created_at, started_at) in [
        ("turn_queued", TurnStatus::Queued, 10, None),
        ("turn_in_progress", TurnStatus::InProgress, 20, Some(20)),
        ("turn_waiting", TurnStatus::Waiting, 30, Some(30)),
    ] {
        fixture
            .store
            .swarm_upsert_turn(SwarmTurnRow {
                logical_id: LOGICAL_ID.to_owned(),
                turn_id: turn_id.to_owned(),
                status,
                created_at,
                started_at,
                completed_at: None,
                error: None,
                usage: Some(json!({ "input_tokens": 5 })),
                subagent_id: None,
            })
            .await
            .unwrap();
    }

    fixture.log.settle_interrupted_turn().await.unwrap();

    let queued = fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_queued")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queued.status, TurnStatus::Failed);
    assert!(queued.completed_at.is_some());
    assert_eq!(
        queued.error.unwrap()["message"],
        "the turn was interrupted before it reached a terminal"
    );
    for (turn_id, started_at) in [("turn_in_progress", 20), ("turn_waiting", 30)] {
        let row = fixture
            .store
            .swarm_get_turn(LOGICAL_ID, turn_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, TurnStatus::Waiting, "{turn_id}");
        assert_eq!(row.started_at, Some(started_at), "{turn_id}");
        assert_eq!(row.completed_at, None, "{turn_id}");
        assert_eq!(row.error, None, "{turn_id}");
        assert_eq!(row.usage.unwrap()["input_tokens"], 5, "{turn_id}");
    }
}

#[tokio::test]
async fn ownerless_settlement_paths_do_not_fail_waiting() {
    // reconcile_ownerless_turns: 无主 in_progress -> waiting，读侧投影 in_progress。
    let reconcile_fixture = fixture(false).await;
    reconcile_fixture
        .store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: LOGICAL_ID.to_owned(),
            turn_id: "turn_reconcile".to_owned(),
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
    let view = reconcile_fixture
        .service
        .get_session(&logical_id())
        .await
        .unwrap();
    assert_eq!(view.status, SessionStatus::InProgress);
    let turn = reconcile_fixture
        .service
        .get_turn(&logical_id(), "turn_reconcile")
        .await
        .unwrap();
    assert_eq!(turn.status, "waiting");
    assert_eq!(turn.started_at, Some(100));
    assert_eq!(turn.completed_at, None);

    // settle_ownerless_sessions (Mini 启动扫描) leaves waiting untouched.
    let store = Arc::new(MemorySwarmStore::new());
    let mut row = session_row(Vec::new());
    row.state = SessionState::Running;
    store.swarm_upsert_session(row).await.unwrap();
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: LOGICAL_ID.to_owned(),
            turn_id: "turn_startup_waiting".to_owned(),
            status: TurnStatus::Waiting,
            created_at: 100,
            started_at: Some(100),
            completed_at: None,
            error: None,
            usage: Some(json!({ "input_tokens": 3 })),
            subagent_id: None,
        })
        .await
        .unwrap();
    super::super::settle_ownerless_sessions(store.as_ref(), None)
        .await
        .unwrap();
    let waiting = store
        .swarm_get_turn(LOGICAL_ID, "turn_startup_waiting")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waiting.status, TurnStatus::Waiting);
    assert_eq!(waiting.started_at, Some(100));
    assert_eq!(waiting.completed_at, None);
    assert_eq!(waiting.error, None);
    assert_eq!(waiting.usage.unwrap()["input_tokens"], 3);
    assert!(store.swarm_has_open_turn(LOGICAL_ID).await.unwrap());
    assert_eq!(
        store
            .swarm_get_session(LOGICAL_ID)
            .await
            .unwrap()
            .unwrap()
            .state,
        SessionState::Idle
    );

    // retirement / shutdown settlement keeps the waiting turn open.
    let shutdown_fixture = fixture(false).await;
    super::waiting_tests::open_waiting_turn(&shutdown_fixture, "req-w", "turn_shutdown_waiting")
        .await;
    let reports = shutdown_fixture
        .service
        .shutdown_all_and_settle(Duration::from_millis(50))
        .await;
    assert_eq!(reports.len(), 1);
    let waiting = shutdown_fixture
        .store
        .swarm_get_turn(LOGICAL_ID, "turn_shutdown_waiting")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waiting.status, TurnStatus::Waiting);
    assert_eq!(waiting.completed_at, None);
    assert_eq!(waiting.error, None);
    assert!(shutdown_fixture
        .store
        .swarm_has_open_turn(LOGICAL_ID)
        .await
        .unwrap());
}
