//! Real ACP store and model transport with the persistent state of a lost actor.
use super::*;
use peri_acp_types::messages::{BaseMessage, MessageId};
use peri_acp_types::session::{MessageKind, MessagePolicy, MessageSource, MqInput};
use peri_acp_types::session_resources::SessionStoreShutdownPort;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::thread::WorkState;
use peri_resources::Resources;
use peri_swarm::domain::{SessionStatus, SessionsWindow};
use peri_swarm::service::{SwarmService, UpdateField};
use peri_swarm::store::SwarmSessionUpdate;

async fn replay_terminals(
    service: &AcpSwarmService,
    logical: &LogicalId,
    cursor: EventCursor,
) -> Vec<(String, String)> {
    use peri_swarm::domain::OfficialEvent;
    service
        .replay_after(logical, cursor)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|event| match event {
            StreamEvent::Official(
                OfficialEvent::TurnCompleted { turn, .. } | OfficialEvent::TurnFailed { turn, .. },
            ) => Some((turn.id, turn.status)),
            _ => None,
        })
        .collect()
}

async fn exercise_interrupted_entry(durable_work: bool) {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("workspace");
    let cfg = service_config(&base_url, &tmp);
    let store = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("interrupted").expect("logical id");
    let first = AcpSwarmService::new(store.clone(), cfg.clone()).defer_turn_execution();
    let created = first
        .create_session(create_command(&logical, tmp.path(), None))
        .await
        .unwrap();
    let root = created.session.root_session_id;
    let opener = user_input(
        &uuid(94),
        InputMode::Turn,
        "original side-effecting request",
    );
    first
        .accept_input(&logical, opener.clone())
        .await
        .expect("accept the opener");
    let old_turn = format!("turn_input_{}", uuid(94));
    first.shutdown_all().await;
    // The external process-kill verifier covers the actual crash. Here we set
    // both owners' records as they would be after prompt admission.
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: logical.as_str().to_owned(),
            turn_id: old_turn.clone(),
            status: peri_swarm::domain::TurnStatus::InProgress,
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
        .swarm_update_session(SwarmSessionUpdate {
            logical_id: logical.as_str().to_owned(),
            state: SessionState::Running,
            last_item_seq: 1,
            last_activity_at: peri_time::now_utc_rfc3339(),
        })
        .await
        .unwrap();
    let (resources, owner) = Resources::open_with(Some(session_store_path(&tmp)))
        .await
        .unwrap()
        .into_parts();
    resources
        .set_work_state(&root, WorkState::Working)
        .await
        .unwrap();
    let id = MessageId::new();
    if durable_work {
        resources
            .mq_enqueue(
                &root,
                MqInput {
                    id,
                    kind: MessageKind::Defer,
                    source: MessageSource::SubAgentComplete,
                    payload: PersistedPayload::Message(BaseMessage::Human {
                        id,
                        content: "previously queued result".into(),
                    }),
                    policy: MessagePolicy::ensure_processing(),
                    original_draft: None,
                    plugin_selections: Vec::new(),
                },
            )
            .await
            .unwrap();
    }
    owner.shutdown().await.unwrap();
    drop(resources);

    let next = AcpSwarmService::new(store.clone(), cfg).defer_turn_execution();
    assert!(replay_terminals(&next, &logical, EventCursor::START)
        .await
        .is_empty());
    for _ in 0..2 {
        assert_eq!(
            next.get_turn(&logical, &old_turn).await.unwrap().status,
            "in_progress"
        );
        assert_eq!(
            next.list_turns(
                &logical,
                TurnsWindow {
                    order: ItemOrder::Asc,
                    after: None,
                    limit: 10
                }
            )
            .await
            .unwrap()
            .data[0]
                .status,
            "in_progress"
        );
        assert_eq!(
            next.get_session(&logical).await.unwrap().state,
            SessionState::Running
        );
        assert_eq!(
            next.accept_input(&logical, opener.clone())
                .await
                .unwrap()
                .disposition,
            Disposition::Existing
        );
    }
    let cancel_id = uuid(95);
    let cancel = next
        .accept_input(&logical, control_input(&cancel_id, "cancel"))
        .await
        .expect_err("未恢复的持久 turn 没有可取消的 host");
    assert_eq!(cancel.kind(), ErrorKind::BadGateway);
    assert_eq!(cancel.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(cancel.details()["operation"], "session_resume_required");
    assert!(store
        .swarm_get_input(logical.as_str(), &cancel_id)
        .await
        .unwrap()
        .is_none());
    next.create_session(create_command(
        &logical,
        tmp.path(),
        Some("original side-effecting request"),
    ))
    .await
    .expect("the retried create attaches");
    assert_eq!(
        next.deferred_turns(),
        0,
        "a persisted user item means the create records no second turn"
    );
    assert!(!next.is_live(&logical));
    assert_eq!(stub.main_calls(), 0);

    let input = user_input(&uuid(96), InputMode::Turn, "fresh explicit prompt");
    let (a, b) = tokio::join!(
        next.accept_input(&logical, input.clone()),
        next.accept_input(&logical, input)
    );
    a.expect("first concurrent retry");
    b.expect("second concurrent retry");
    assert_eq!(
        next.deferred_turns(),
        1,
        "concurrent retries must open exactly one turn"
    );
    let old = next.get_turn(&logical, &old_turn).await.unwrap();
    let old_terminal = if durable_work {
        assert_eq!(
            old.status, "completed",
            "D4: the recovery continuation belongs to the original turn"
        );
        assert!(old.completed_at.is_some());
        assert_eq!(old.error, None);
        "completed"
    } else {
        assert_eq!(old.status, "failed");
        let error = old.error.unwrap();
        assert_eq!(error["code"], json!("internal_error"));
        assert_eq!(
            error["message"],
            json!("session recovery failed: no_recoverable_root")
        );
        "failed"
    };
    assert_eq!(
        stub.main_calls(),
        usize::from(durable_work),
        "only a durable queue may run before the new prompt"
    );
    if durable_work {
        assert!(stub
            .delivered_user_texts()
            .iter()
            .any(|s| s.contains("previously queued result")));
    }
    let new_id = format!("turn_input_{}", uuid(96));
    next.run_next_turn()
        .await
        .expect("a queued turn")
        .expect("the fresh prompt runs");
    // _peri/attempt 可能先于终态通知返回，终态从调用方看是异步的；与既有
    // `wait_turn` 契约一致，等待 completed 落盘后再断言。
    wait_turn(&next, &logical, &new_id, "completed").await;
    assert_eq!(stub.main_calls(), usize::from(durable_work) + 1);
    assert!(!stub
        .delivered_user_texts()
        .iter()
        .any(|s| s.contains("original side-effecting request")));
    for cursor in [EventCursor::START, EventCursor::after(1)] {
        assert_eq!(
            replay_terminals(&next, &logical, cursor).await,
            vec![
                (old_turn.clone(), old_terminal.into()),
                (new_id.clone(), "completed".into()),
            ]
        );
    }
    next.shutdown_all().await;
    let (resources, owner) = Resources::open_with(Some(session_store_path(&tmp)))
        .await
        .unwrap()
        .into_parts();
    assert_eq!(
        resources.mq_history_contains(&root, id).await.unwrap(),
        durable_work
    );
    owner.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_synchronous_turn_is_failed_only_on_fresh_user_input() {
    exercise_interrupted_entry(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_session_hands_durable_work_to_acp_before_fresh_input() {
    exercise_interrupted_entry(true).await;
}

/// ILOG-5: a crash after the initial input's user item must not record it twice.
///
/// The external process-kill verifier covers the real crash; here the dead
/// attempt is reproduced from its durable half: the create had persisted its
/// reserved identity, the user item (`seq = 1`) and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_after_user_item_keeps_initial_input_once() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("workspace");
    let cfg = service_config(&base_url, &tmp);
    let store = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("interrupted-initial").expect("logical id");

    let first = AcpSwarmService::new(store.clone(), cfg.clone()).defer_turn_execution();
    let mut command = create_command(&logical, tmp.path(), Some("side-effecting initial input"));
    command.defer_initial_turn = true;
    first.create_session(command).await.expect("create");
    // The durable half of the create ran; the prompt never reached the model.
    let admitted = items_of(&first, &logical).await;
    assert_eq!(
        admitted.len(),
        1,
        "the create recorded one user item: {admitted:?}"
    );
    assert_eq!(admitted[0].0, 1);
    assert_eq!(stub.main_calls(), 0, "no turn was executed");
    first.shutdown_all().await;

    // A crash before the create replied leaves the row `Creating`.
    store
        .swarm_update_session(SwarmSessionUpdate {
            logical_id: logical.as_str().to_owned(),
            state: SessionState::Creating,
            last_item_seq: 1,
            last_activity_at: peri_time::now_utc_rfc3339(),
        })
        .await
        .expect("rewrite the interrupted row");

    let next = AcpSwarmService::new(store.clone(), cfg).defer_turn_execution();
    next.create_session(create_command(
        &logical,
        tmp.path(),
        Some("side-effecting initial input"),
    ))
    .await
    .expect("recover the interrupted create");
    assert_eq!(
        next.deferred_turns(),
        0,
        "a persisted user item means the initial input is already recorded"
    );
    assert_eq!(
        items_of(&next, &logical).await,
        admitted,
        "recovery does not append a second user item"
    );
    assert_eq!(
        stub.main_calls(),
        0,
        "recovery must not replay the initial prompt into the model"
    );
    next.shutdown_all().await;
}

/// #730/#731: a lost host is read as `in_progress`; the same key replays the old
/// receipt (a permanent tombstone) and never opens or re-executes a turn. Only a
/// fresh key settles the old turn and starts a new one.
///
/// This pins the idempotency half only: the receipt is not a delivery proof
/// (#731), so the test never treats `existing` as a recovered turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_same_key_replay_is_a_tombstone_until_a_fresh_key() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("workspace");
    let cfg = service_config(&base_url, &tmp);
    let store = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("interrupted-tombstone").expect("logical id");
    let first = AcpSwarmService::new(store.clone(), cfg.clone()).defer_turn_execution();
    first
        .create_session(create_command(&logical, tmp.path(), None))
        .await
        .expect("create");
    let opener_id = uuid(110);
    let opener = user_input(&opener_id, InputMode::Turn, "original request");
    first
        .accept_input(&logical, opener.clone())
        .await
        .expect("accept the opener");
    let old_turn = format!("turn_input_{}", uuid(110));
    first.shutdown_all().await;

    // The durable half a killed host leaves: the turn opened, the session is
    // still `running`, and the user item is the only item.
    store
        .swarm_upsert_turn(SwarmTurnRow {
            logical_id: logical.as_str().to_owned(),
            turn_id: old_turn.clone(),
            status: peri_swarm::domain::TurnStatus::InProgress,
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
        .swarm_update_session(SwarmSessionUpdate {
            logical_id: logical.as_str().to_owned(),
            state: SessionState::Running,
            last_item_seq: 1,
            last_activity_at: peri_time::now_utc_rfc3339(),
        })
        .await
        .unwrap();

    let next = AcpSwarmService::new(store.clone(), cfg).defer_turn_execution();
    let before = next.get_session(&logical).await.expect("session view");
    assert_eq!(before.status, SessionStatus::InProgress);
    assert_eq!(before.state, SessionState::Running);
    assert_eq!(
        before.turn.request_id, None,
        "a restarted process has no live turn slot"
    );

    for _ in 0..2 {
        let replay = next.accept_input(&logical, opener.clone()).await.unwrap();
        assert_eq!(replay.disposition, Disposition::Existing);
        assert_eq!(
            next.deferred_turns(),
            0,
            "a same-key replay must not schedule a turn"
        );
    }
    // #731: the receipt is `existing` forever; no turn, item or model call is
    // added and the old persistent turn stays open.
    let turns = next
        .list_turns(
            &logical,
            TurnsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(turns.data.len(), 1, "the replay opened no turn");
    assert_eq!(turns.data[0].id, old_turn);
    assert_eq!(turns.data[0].status, "in_progress");
    assert_eq!(items_of(&next, &logical).await.len(), 1);
    assert_eq!(stub.main_calls(), 0, "the replay re-executed nothing");

    // A fresh key is the only operation that settles the lost turn.
    let fresh_id = uuid(111);
    let fresh = next
        .accept_input(
            &logical,
            user_input(&fresh_id, InputMode::Turn, "fresh prompt"),
        )
        .await
        .expect("fresh input recovers the session");
    assert_eq!(fresh.disposition, Disposition::Inserted);
    next.run_next_turn()
        .await
        .expect("a queued turn")
        .expect("the fresh prompt runs");
    wait_turn(
        &next,
        &logical,
        &format!("turn_input_{fresh_id}"),
        "completed",
    )
    .await;

    let old = next.get_turn(&logical, &old_turn).await.unwrap();
    assert_eq!(old.status, "failed");
    assert_eq!(old.error.unwrap()["code"], json!("internal_error"));
    let settled = next.get_session(&logical).await.expect("session view");
    assert_eq!(settled.state, SessionState::Idle);
    assert_eq!(settled.status, SessionStatus::Idle);
    assert_eq!(
        stub.main_calls(),
        1,
        "only the fresh input reached the model"
    );
    next.shutdown_all().await;
}

/// Association fields a caller can persist without a private ledger:
/// `turn_input_<inputId>`, the item `payload.inputId`, and string metadata.
/// The same key with a different body is a conflict, not a new execution.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_associates_inputs_with_turn_and_item_identities() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("workspace");
    let cfg = service_config(&base_url, &tmp);
    let service =
        AcpSwarmService::new(Arc::new(MemorySwarmStore::new()), cfg).defer_turn_execution();
    let logical = LogicalId::parse("recovery-association").expect("logical id");

    let metadata: std::collections::BTreeMap<String, String> = [
        ("logicalTask".to_owned(), "task-26".to_owned()),
        ("attempt".to_owned(), "1".to_owned()),
        ("source".to_owned(), "recovered-controller".to_owned()),
    ]
    .into_iter()
    .collect();
    let mut command = create_command(&logical, tmp.path(), None);
    command.metadata = UpdateField::Set(metadata.clone());
    service.create_session(command).await.expect("create");

    let input_id = uuid(120);
    let accepted = service
        .accept_input(
            &logical,
            user_input(&input_id, InputMode::Turn, "associate me"),
        )
        .await
        .expect("accept input");
    assert_eq!(accepted.disposition, Disposition::Inserted);
    assert_eq!(service.deferred_turns(), 1, "a turn is due");

    let page = service
        .list_items(
            &logical,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: ItemsWindow::MAX_LIMIT,
            },
        )
        .await
        .expect("items");
    let user = page
        .items
        .iter()
        .find(|item| item.payload["role"] == json!("user"))
        .expect("the accepted user item");
    assert_eq!(user.item_id, format!("itim_input_{input_id}"));
    assert_eq!(user.payload["inputId"], json!(input_id));

    let view = service.get_session(&logical).await.expect("session view");
    assert_eq!(view.metadata, metadata, "metadata values stay strings");

    // Same key and body: the old receipt, no second item.
    let replay = service
        .accept_input(
            &logical,
            user_input(&input_id, InputMode::Turn, "associate me"),
        )
        .await
        .expect("replay");
    assert_eq!(replay.disposition, Disposition::Existing);
    assert_eq!(page.items.len(), items_of(&service, &logical).await.len());

    // Same key, different body: conflict before any receipt is written.
    let conflict = service
        .accept_input(
            &logical,
            user_input(&input_id, InputMode::Turn, "different body"),
        )
        .await
        .expect_err("same key with a different body");
    assert_eq!(conflict.kind(), ErrorKind::Conflict);
    assert_eq!(conflict.code(), ErrorCode::InputConflict);
    assert_eq!(conflict.details()["inputId"], json!(input_id));

    service
        .run_next_turn()
        .await
        .expect("a queued turn")
        .expect("the turn runs");
    wait_turn(
        &service,
        &logical,
        &format!("turn_input_{input_id}"),
        "completed",
    )
    .await;
    assert_eq!(stub.main_calls(), 1);
    service.shutdown_all().await;
}

/// `sessions.list` never carries the live turn slot; `sessions.retrieve` does.
/// A caller that polls the list cannot tell a running turn from a lost host.
///
/// This records the current public shape tracked by #730. It is a limitation
/// clients must work around, not a contract that the list should stay blind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sessions_list_hides_the_live_turn_retrieve_reports() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    // Keep the model in flight so the slot and the persisted turn row overlap.
    stub.set_delay(1_500);
    let tmp = tempfile::tempdir().expect("workspace");
    let cfg = service_config(&base_url, &tmp);
    let store = Arc::new(MemorySwarmStore::new());
    let executor = Arc::new(AcpSwarmService::new(store.clone(), cfg).defer_turn_execution());
    let service = Arc::new(ProductionSwarmService::with_commands(
        store.clone(),
        None,
        Arc::clone(&executor),
    ));
    let logical = LogicalId::parse("live-turn-visibility").expect("logical id");
    service
        .create_session(create_command(&logical, tmp.path(), None))
        .await
        .expect("create");

    service
        .accept_input(
            &logical,
            user_input(&uuid(130), InputMode::Turn, "slow request"),
        )
        .await
        .expect("accept input");
    let runner = {
        let executor = Arc::clone(&executor);
        tokio::spawn(async move { executor.run_next_turn().await.expect("a queued turn") })
    };
    assert!(
        wait_for_main_calls(&stub, 1, Duration::from_secs(10)).await,
        "the turn reached the model"
    );

    let live = service.get_session(&logical).await.expect("session view");
    assert_eq!(live.status, SessionStatus::InProgress);
    assert!(
        live.turn
            .request_id
            .as_deref()
            .is_some_and(|id| !id.is_empty()),
        "retrieve exposes the live request id: {live:?}"
    );
    assert!(live.turn.started_at.is_some());

    let page = service
        .list_sessions(SessionsWindow {
            order: ItemOrder::Desc,
            after: None,
            limit: 10,
            agent_id: None,
            metadata: Default::default(),
        })
        .await
        .expect("sessions");
    let listed = page
        .data
        .iter()
        .find(|view| view.id == logical.as_str())
        .expect("the live session is listed");
    assert_eq!(listed.status, SessionStatus::InProgress);
    assert_eq!(
        listed.turn.request_id, None,
        "sessions.list never joins the live turn slot"
    );

    runner.await.expect("runner task").expect("turn finishes");
    wait_idle(&executor, &logical).await;
    let done = service.get_session(&logical).await.expect("session view");
    assert_eq!(done.status, SessionStatus::Idle);
    assert_eq!(done.turn.request_id, None);
    executor.shutdown_all().await;
}
