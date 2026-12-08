//! Case 26 #731: the 202's queued turn reservation and host-loss visibility.
//!
//! The model stays the deterministic local stub; no paid provider is involved.
use super::*;
use peri_swarm::domain::{InputState, SessionStatus, TurnStatus};

/// One accepted input is one turn row: `queued` before execution, then the same
/// row promoted to `in_progress`/`completed` by `begin_turn`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_input_reserves_a_queued_turn_that_execution_reuses() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("workspace");
    let cfg = service_config(&base_url, &tmp);
    let store = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("queued-reservation").expect("logical id");
    let service = AcpSwarmService::new(store.clone(), cfg).defer_turn_execution();
    service
        .create_session(create_command(&logical, tmp.path(), None))
        .await
        .expect("create");

    let input_id = uuid(150);
    service
        .accept_input(
            &logical,
            user_input(&input_id, InputMode::Turn, "reserved prompt"),
        )
        .await
        .expect("accept");
    let turn_id = format!("turn_input_{input_id}");
    assert_eq!(service.deferred_turns(), 1, "the turn is due");

    let page = service
        .list_turns(
            &logical,
            TurnsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("turns");
    assert_eq!(page.data.len(), 1, "202 persisted one turn row: {page:?}");
    assert_eq!(page.data[0].id, turn_id);
    assert_eq!(page.data[0].status, "queued");
    assert_eq!(
        store
            .swarm_get_input(logical.as_str(), &input_id)
            .await
            .unwrap()
            .expect("receipt")
            .state,
        InputState::Accepted
    );

    service
        .run_next_turn()
        .await
        .expect("a queued turn")
        .expect("turn runs");
    wait_turn(&service, &logical, &turn_id, "completed").await;
    let page = service
        .list_turns(
            &logical,
            TurnsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("turns");
    assert_eq!(
        page.data.len(),
        1,
        "begin_turn reuses the reservation instead of opening a second row"
    );
    assert_eq!(page.data[0].id, turn_id);
    assert_eq!(page.data[0].status, "completed");
    assert_eq!(
        store
            .swarm_get_input(logical.as_str(), &input_id)
            .await
            .unwrap()
            .expect("receipt")
            .state,
        InputState::HandedOff
    );
    assert_eq!(stub.main_calls(), 1, "the input reached the model once");
    service.shutdown_all().await;
}

/// #731: a crash after the `202` leaves a visible `queued` turn. The same key is
/// a tombstone; only a fresh key recovers, failing the never-delivered turn and
/// sending exactly one model request (the new text).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_turn_survives_a_host_loss_and_is_failed_only_by_recovery() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("workspace");
    let cfg = service_config(&base_url, &tmp);
    let store = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("queued-host-loss").expect("logical id");
    let first = AcpSwarmService::new(store.clone(), cfg.clone()).defer_turn_execution();
    first
        .create_session(create_command(&logical, tmp.path(), None))
        .await
        .expect("create");
    let opener_id = uuid(151);
    let opener = user_input(&opener_id, InputMode::Turn, "never delivered");
    first
        .accept_input(&logical, opener.clone())
        .await
        .expect("accept the opener");
    let old_turn = format!("turn_input_{opener_id}");
    first.shutdown_all().await;

    // The process died between the receipt and the background turn.
    let queued = store
        .swarm_get_turn(logical.as_str(), &old_turn)
        .await
        .unwrap()
        .expect("the 202 reserved a turn");
    assert_eq!(queued.status, TurnStatus::Queued);
    assert_eq!(stub.main_calls(), 0, "nothing executed");

    let next = AcpSwarmService::new(store.clone(), cfg).defer_turn_execution();
    // A read-only process has no ownership proof, so it must not settle the row.
    let page = next
        .list_turns(
            &logical,
            TurnsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("turns");
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data[0].status, "queued");

    for _ in 0..2 {
        let replay = next
            .accept_input(&logical, opener.clone())
            .await
            .expect_err("D5: a spent key is a 503, never a second execution");
        assert_eq!(replay.code(), ErrorCode::QueueUnavailable);
    }
    assert_eq!(stub.main_calls(), 0);

    let fresh_id = uuid(152);
    let fresh = next
        .accept_input(
            &logical,
            user_input(&fresh_id, InputMode::Turn, "fresh continuation"),
        )
        .await
        .expect("a fresh key recovers the session");
    assert_eq!(fresh.disposition, Disposition::Inserted);
    next.run_next_turn()
        .await
        .expect("a queued turn")
        .expect("the fresh key runs");
    wait_turn(
        &next,
        &logical,
        &format!("turn_input_{fresh_id}"),
        "completed",
    )
    .await;

    let old = next.get_turn(&logical, &old_turn).await.unwrap();
    assert_eq!(old.status, "failed");
    assert_eq!(old.error.as_ref().unwrap()["code"], json!("internal_error"));
    assert_eq!(
        old.error.as_ref().unwrap()["message"],
        json!("the turn was interrupted before it reached a terminal")
    );
    let settled = next.get_session(&logical).await.unwrap();
    assert_eq!(settled.state, SessionState::Idle);
    assert_eq!(settled.status, SessionStatus::Idle);
    assert_eq!(stub.main_calls(), 1, "only the fresh input ran");
    let delivered = stub.delivered_user_texts();
    assert!(delivered
        .iter()
        .any(|text| text.contains("fresh continuation")));
    assert!(
        !delivered
            .iter()
            .any(|text| text.contains("never delivered")),
        "the queued input was never handed to the model: {delivered:?}"
    );
    next.shutdown_all().await;
}
