//! Case 26 #730: Mini startup reconciliation and the `session.error`
//! projection. The model stays the deterministic local stub; no paid provider
//! is involved.
use super::*;
use peri_swarm::actor::service::{LocalSessionDirectory, SessionFactory};
use peri_swarm::domain::{SessionStatus, SessionsWindow, TurnStatus};
use peri_swarm::service::SwarmService;

/// #730: `status=failed` now carries the latest failed turn's message in
/// `session.error` (both retrieve and list), bounded and without control
/// characters.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_session_projects_its_latest_turn_error() {
    clear_telemetry_env();
    let tmp = tempfile::tempdir().expect("workspace");
    let store = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("failed-projection").expect("logical id");
    let mut row = creating_row(&logical, tmp.path(), "0192f0c5-0000-7000-8000-0000000000f1");
    row.state = SessionState::Failed;
    store.swarm_upsert_session(row).await.expect("session row");
    let message = format!("provider failed\u{1b}[31m\n{}", "x".repeat(640));
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: logical.as_str().to_owned(),
            turn_id: "turn_failed".to_owned(),
            status: TurnStatus::Failed,
            created_at: 100,
            started_at: Some(100),
            completed_at: Some(101),
            error: Some(json!({ "code": "internal_error", "message": message })),
            usage: None,
            subagent_id: None,
        })
        .await
        .expect("failed turn");

    let service = ProductionSwarmService::with_commands(
        store.clone(),
        None,
        AcpSwarmService::new(store, ActorServiceConfig::cluster_closed()).defer_turn_execution(),
    );
    let view = service.retrieve_session(&logical).await.expect("retrieve");
    assert_eq!(view.status, SessionStatus::Failed);
    let error = view.error.expect("a failed session carries the turn error");
    assert!(error.starts_with("provider failed"));
    assert!(!error.contains('\u{1b}'), "control characters are dropped");
    assert!(
        error.chars().count() <= 512,
        "the projected error is bounded: {} chars",
        error.chars().count()
    );
    let page = service
        .list_sessions(SessionsWindow {
            order: ItemOrder::Asc,
            after: None,
            limit: 10,
            agent_id: None,
            metadata: Default::default(),
        })
        .await
        .expect("list");
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data[0].status, SessionStatus::Failed);
    assert_eq!(page.data[0].error.as_deref(), Some(error.as_str()));
}

/// #730: the Mini startup contract (one process means every persisting
/// `running` row is ownerless) also works over a store the service never
/// attached to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn startup_settlement_closes_turns_left_by_a_previous_host() {
    clear_telemetry_env();
    let tmp = tempfile::tempdir().expect("workspace");
    let store = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("startup-settlement").expect("logical id");
    let mut row = creating_row(&logical, tmp.path(), "0192f0c5-0000-7000-8000-0000000000f2");
    row.state = SessionState::Running;
    store.swarm_upsert_session(row).await.expect("session row");
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: logical.as_str().to_owned(),
            turn_id: "turn_open".to_owned(),
            status: TurnStatus::InProgress,
            created_at: 100,
            started_at: Some(100),
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await
        .expect("open turn");

    // Mini assembly: the startup scan belongs to the directory, not to a key.
    let factory =
        SessionFactory::per_activation(store.clone(), ActorServiceConfig::cluster_closed(), None);
    let directory = Arc::new(LocalSessionDirectory::new(factory, store.clone()));
    assert_eq!(directory.settle_ownerless_sessions().await.unwrap(), 1);
    let service =
        ProductionSwarmService::with_commands(store.clone(), None, Arc::clone(&directory));
    let view = service.retrieve_session(&logical).await.unwrap();
    assert_eq!(view.status, SessionStatus::Idle);
    assert_eq!(view.state, SessionState::Idle);
    let turn = service.get_turn(&logical, "turn_open").await.unwrap();
    assert_eq!(turn.status, "failed");
    assert_eq!(
        turn.error.as_ref().unwrap()["message"],
        json!("the host exited before the turn reached a terminal")
    );
}
