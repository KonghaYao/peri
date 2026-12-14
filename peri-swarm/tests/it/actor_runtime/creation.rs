use super::*;

/// A create that replays its input into a reserved turn is refused before it
/// records anything.
///
/// The accepted turn's user item opens the log's turn slot; execution has not
/// started yet (the handler would spawn it). Recording the create input there
/// used to leave a stray opener whose turn could never start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_on_a_reserved_turn_is_refused_before_the_user_item() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()),
        service_config(&base_url, &tmp),
    )
    .defer_turn_execution();
    let logical = LogicalId::parse("agent-create-reserved").expect("logical id");
    service
        .create_session(create_command(&logical, &cwd, None))
        .await
        .expect("create");

    service
        .accept_input(&logical, user_input(&uuid(31), InputMode::Turn, "occupied"))
        .await
        .expect("accept");
    assert_eq!(service.deferred_turns(), 1, "the turn is due");
    assert_eq!(stub.main_calls(), 0, "the accepted turn has not run");
    let before = items_of(&service, &logical).await;
    assert_eq!(before.len(), 1, "one user item opened the turn");

    // Both create modes follow the same admission rule: `defer` only changes
    // who executes the turn, not whether a second opener may be recorded.
    for defer in [false, true] {
        let mut command = create_command(&logical, &cwd, Some("replayed"));
        command.defer_initial_turn = defer;
        let error = service
            .create_session(command)
            .await
            .expect_err("a create must not open a second turn");
        assert_eq!(error.code(), ErrorCode::TurnInProgress);
        assert_eq!(error.details()["suggest"], json!("steer"));
    }

    let after = items_of(&service, &logical).await;
    assert_eq!(
        after, before,
        "a refused create leaves no stray user item: {after:?}"
    );
    assert_eq!(stub.main_calls(), 0, "no turn was started");

    let reports = service.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "host shutdown report: {:?}",
        reports[0]
    );
}

/// A create while the turn slot is held by a running prompt is refused too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_on_a_running_turn_is_refused_before_the_user_item() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    stub.set_delay(3_000);
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = Arc::new(
        AcpSwarmService::new(
            Arc::new(MemorySwarmStore::new()),
            service_config(&base_url, &tmp),
        )
        .defer_turn_execution(),
    );
    let logical = LogicalId::parse("agent-create-running").expect("logical id");
    service
        .create_session(create_command(&logical, &cwd, None))
        .await
        .expect("create");
    service
        .accept_input(
            &logical,
            user_input(&uuid(41), InputMode::Turn, "long task"),
        )
        .await
        .expect("accept");
    let runner = {
        let service = Arc::clone(&service);
        tokio::spawn(async move { service.run_next_turn().await.expect("a queued turn") })
    };
    // The model request proves the prompt is in flight and holds the slot.
    assert!(
        wait_for_main_calls(&stub, 1, Duration::from_secs(10)).await,
        "the running turn reaches the model"
    );

    for defer in [false, true] {
        let mut command = create_command(&logical, &cwd, Some("replayed"));
        command.defer_initial_turn = defer;
        let error = service
            .create_session(command)
            .await
            .expect_err("a create must not replay its input into a running turn");
        assert_eq!(error.code(), ErrorCode::TurnInProgress);
    }

    runner
        .await
        .expect("turn task")
        .expect("the accepted turn completes");
    wait_idle(&service, &logical).await;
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
    let user_texts: Vec<&str> = page
        .items
        .iter()
        .filter(|item| item.payload["role"] == json!("user"))
        .map(|item| item.payload["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        user_texts,
        ["long task"],
        "the refused creates recorded no user item"
    );

    let reports = service.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "host shutdown report: {:?}",
        reports[0]
    );
}

/// A retried create on an existing idle row defers its first turn once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn existing_idle_row_defers_the_first_turn_exactly_once() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()),
        service_config(&base_url, &tmp),
    )
    .defer_turn_execution();
    let logical = LogicalId::parse("agent-create-existing-defer").expect("logical id");
    let first = service
        .create_session(create_command(&logical, &cwd, None))
        .await
        .expect("create");
    assert!(first.created);

    let mut command = create_command(&logical, &cwd, Some("hello"));
    command.defer_initial_turn = true;
    let reused = service.create_session(command).await.expect("reuse");
    assert!(!reused.created, "an existing row is not a new session");
    assert_eq!(service.deferred_turns(), 1, "the first turn is deferred");
    assert_eq!(
        reused.session.last_item_seq, 1,
        "defer persisted only the user item"
    );
    assert_eq!(reused.session.state, SessionState::Running);
    assert_eq!(stub.main_calls(), 0, "the deferred turn has not run");
    let before = items_of(&service, &logical).await;
    assert_eq!(before.len(), 1, "one user item, no assistant item");

    service
        .run_next_turn()
        .await
        .expect("a queued first turn")
        .expect("run the deferred first turn");
    wait_idle(&service, &logical).await;
    assert_eq!(stub.main_calls(), 1, "one turn request after the reuse");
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
    let user_items = page
        .items
        .iter()
        .filter(|item| item.payload["role"] == json!("user"))
        .count();
    assert_eq!(
        user_items, 1,
        "the deferred execution reuses the recorded item"
    );
    assert!(
        page.items.iter().any(|item| {
            item.payload["role"] == json!("assistant") && item.payload["complete"] == json!(true)
        }),
        "the reused row ran the assistant turn"
    );

    let reports = service.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "host shutdown report: {:?}",
        reports[0]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn creating_row_resumes_with_the_persisted_root_session_id() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("agent-create-recover").expect("logical id");
    let reserved = uuid(901);
    store
        .swarm_upsert_session(creating_row(&logical, &cwd, &reserved))
        .await
        .expect("seed the interrupted create row");

    let service = AcpSwarmService::new(Arc::clone(&store), service_config(&base_url, &tmp))
        .defer_turn_execution();
    let resumed = service
        .create_session(create_command(&logical, &cwd, None))
        .await
        .expect("resume the interrupted create");

    assert!(
        !resumed.created,
        "a recovered create reports the session, not a new one"
    );
    assert_eq!(resumed.session.root_session_id, reserved);
    assert_eq!(resumed.session.state, SessionState::Idle);
    assert!(service.is_live(&logical), "recovery starts one live host");
    let history = service
        .load_history(&logical, None, None)
        .await
        .expect("the peri session is readable");
    assert!(
        history.snapshot_token.is_some(),
        "session/resume addressed the recovered peri session"
    );
    assert_eq!(stub.main_calls(), 0, "recovery prompts no turn");
    let reports = service.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "host shutdown report: {:?}",
        reports[0]
    );
    assert_eq!(
        reports[0].session_id, reserved,
        "the host ran the persisted root id"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn creating_row_with_a_persisted_peri_session_reattaches_without_replaying() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("agent-create-reattach").expect("logical id");
    let command = create_command(&logical, &cwd, Some("hello"));

    let first = AcpSwarmService::new(Arc::clone(&store), service_config(&base_url, &tmp))
        .defer_turn_execution();
    let created = first
        .create_session(command.clone())
        .await
        .expect("first create");
    assert!(created.created);
    assert_eq!(stub.main_calls(), 1);
    let reserved = created.session.root_session_id.clone();
    wait_idle(&first, &logical).await;
    let before = items_of(&first, &logical).await;
    assert!(!before.is_empty(), "the first turn persisted items");
    let item_seq = first
        .get_session(&logical)
        .await
        .expect("view")
        .last_item_seq;
    assert!(first.shutdown_all().await[0].complete, "host died");

    // The process died after the row and the Peri session existed but before
    // the row reached `idle`; the retry sees exactly that state.
    store
        .swarm_update_session(SwarmSessionUpdate {
            logical_id: logical.as_str().to_owned(),
            state: SessionState::Creating,
            last_item_seq: item_seq,
            last_activity_at: "2026-11-20T00:00:00.000000Z".to_owned(),
        })
        .await
        .expect("mark the create as interrupted");

    let second = AcpSwarmService::new(Arc::clone(&store), service_config(&base_url, &tmp))
        .defer_turn_execution();
    // `stream:true` retries with the same deferred-create flag; the recovery
    // window must not turn the already persisted input into a second turn.
    let mut retry = command.clone();
    retry.defer_initial_turn = true;
    let resumed = second
        .create_session(retry)
        .await
        .expect("reattach to the persisted session");

    assert!(!resumed.created);
    assert_eq!(
        second.deferred_turns(),
        0,
        "a persisted item means the interrupted attempt already recorded the input"
    );
    assert_eq!(resumed.session.root_session_id, reserved);
    assert_eq!(resumed.session.state, SessionState::Idle);
    assert!(second.is_live(&logical), "the retry attached a host");
    assert_eq!(
        stub.main_calls(),
        1,
        "the recovered create does not replay the initial input"
    );
    assert_eq!(
        items_of(&second, &logical).await,
        before,
        "session/resume replay does not duplicate persisted items"
    );
    assert_eq!(second.shutdown_all().await[0].session_id, reserved);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retried_create_keeps_one_row_and_the_first_root_session_id() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("agent-create-retry").expect("logical id");
    let service = AcpSwarmService::new(Arc::clone(&store), service_config(&base_url, &tmp))
        .defer_turn_execution();

    let created = service
        .create_session(create_command(&logical, &cwd, None))
        .await
        .expect("first create");
    let reserved = created.session.root_session_id.clone();

    // A retry carrying a different reservation must not replace the identity
    // the store already holds.
    let mut retry = create_command(&logical, &cwd, None);
    retry.root_session_id = Some(uuid(903));
    let retried = service.create_session(retry).await.expect("retried create");
    assert!(!retried.created);
    assert_eq!(retried.session.root_session_id, reserved);

    let row = store
        .swarm_get_session(logical.as_str())
        .await
        .expect("read the row")
        .expect("one row");
    assert_eq!(row.logical_id, logical.as_str());
    assert_eq!(row.root_session_id, reserved);
    assert_eq!(row.state, SessionState::Idle);
    assert_eq!(
        stub.main_calls(),
        0,
        "neither create carried an initial input"
    );
    assert_eq!(service.shutdown_all().await[0].session_id, reserved);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_create_keeps_the_creating_row_and_retries_with_the_same_root_id() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("agent-create-failure").expect("logical id");
    let reserved = uuid(904);

    // The deployment has no provider: the row is written, then assembly fails.
    let failing = AcpSwarmService::new(
        Arc::clone(&store),
        ActorServiceConfig {
            settings_json: Some(json!({ "config": {} }).to_string()),
            ..service_config(&base_url, &tmp)
        },
    )
    .defer_turn_execution();
    let mut command = create_command(&logical, &cwd, Some("hello"));
    command.root_session_id = Some(reserved.clone());
    let error = failing
        .create_session(command)
        .await
        .expect_err("the host cannot be assembled");
    assert_eq!(error.kind(), peri_swarm::domain::ErrorKind::BadGateway);
    assert!(!failing.is_live(&logical));

    let row = store
        .swarm_get_session(logical.as_str())
        .await
        .expect("read the row")
        .expect("the failed create keeps its row");
    assert_eq!(row.state, SessionState::Creating);
    assert_eq!(row.root_session_id, reserved);

    let service = AcpSwarmService::new(Arc::clone(&store), service_config(&base_url, &tmp))
        .defer_turn_execution();
    let recovered = service
        .create_session(create_command(&logical, &cwd, Some("hello")))
        .await
        .expect("the retry completes the create");
    assert!(!recovered.created);
    assert_eq!(recovered.session.root_session_id, reserved);
    wait_idle(&service, &logical).await;
    let view = service.get_session(&logical).await.expect("view");
    assert_eq!(view.state, SessionState::Idle);
    assert_eq!(
        stub.main_calls(),
        1,
        "the initial input runs once, on the attempt that reached a host"
    );
    let row = store
        .swarm_get_session(logical.as_str())
        .await
        .expect("read the row")
        .expect("still one row");
    assert_eq!(row.root_session_id, reserved);
    assert_eq!(row.state, SessionState::Idle);
    assert_eq!(service.shutdown_all().await[0].session_id, reserved);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_profile_slot_is_a_structured_502_and_the_identity_is_reusable() {
    if std::env::var_os("SWARM_TRACE_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .try_init();
    }
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("agent-unknown-profile-slot").expect("logical id");

    // `profiles.custom` is ignored by the typed model, and the active alias
    // names that same custom slot. The create must say why.
    let unknown_slot = json!({
        "config": {
            "active_alias": "custom",
            "providers": [{
                "id": "local-stub",
                "type": "openai",
                "apiKey": "test-key-not-a-credential",
                "baseUrl": base_url,
            }],
            "profiles": {
                "sonnet": { "provider": "local-stub", "model": "stub-model" },
                "custom": { "provider": "local-stub", "model": "stub-model" }
            }
        }
    })
    .to_string();
    let failing = AcpSwarmService::new(
        Arc::clone(&store),
        ActorServiceConfig {
            settings_json: Some(unknown_slot),
            ..service_config(&base_url, &tmp)
        },
    )
    .defer_turn_execution();
    let error = failing
        .create_session(create_command(&logical, &cwd, Some("hello")))
        .await
        .expect_err("the active alias names an unknown profile slot");
    assert_eq!(error.kind(), ErrorKind::BadGateway);
    assert_eq!(error.code(), ErrorCode::AgentError);
    assert_eq!(error.details()["reason"], json!("unknown_profile_slot"));
    assert_eq!(error.details()["activeAlias"], json!("custom"));
    assert_eq!(
        error.details()["validSlots"],
        json!(["fable", "opus", "sonnet", "haiku"])
    );
    assert!(
        !error
            .details()
            .to_string()
            .contains("test-key-not-a-credential"),
        "the 502 must not echo credentials: {}",
        error.details()
    );
    assert_eq!(stub.main_calls(), 0, "no provider request was sent");

    let row = store
        .swarm_get_session(logical.as_str())
        .await
        .expect("read the row")
        .expect("the failed create keeps its row");
    assert_eq!(row.state, SessionState::Creating);

    // Safe retry: correct the alias, reuse the persisted identity, run once.
    let service = AcpSwarmService::new(Arc::clone(&store), service_config(&base_url, &tmp))
        .defer_turn_execution();
    let recovered = service
        .create_session(create_command(&logical, &cwd, Some("hello")))
        .await
        .expect("the retry completes the create");
    assert!(!recovered.created);
    assert_eq!(recovered.session.root_session_id, row.root_session_id);
    wait_idle(&service, &logical).await;
    assert_eq!(stub.main_calls(), 1);
    assert_eq!(service.shutdown_all().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_rejects_a_root_session_id_the_host_could_never_honor() {
    clear_telemetry_env();
    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let service = AcpSwarmService::new(
        Arc::clone(&store),
        ActorServiceConfig {
            session_store_path: Some(session_store_path(&tmp)),
            channel_capacity: 16,
            ..ActorServiceConfig::cluster_closed()
        },
    )
    .defer_turn_execution();
    let logical = LogicalId::parse("agent-create-bad-root").expect("logical id");
    let mut command = create_command(&logical, tmp.path(), None);
    command.root_session_id = Some("not-a-uuid".to_owned());

    let error = service
        .create_session(command)
        .await
        .expect_err("a non-UUIDv7 root id is refused");
    assert_eq!(error.code(), ErrorCode::InvalidInput);
    assert_eq!(
        error.details()["field"],
        json!("rootSessionId"),
        "the refusal names the field: {}",
        error.details()
    );
    assert!(
        store
            .swarm_get_session(logical.as_str())
            .await
            .expect("read the row")
            .is_none(),
        "an identity the host can never honor is not persisted"
    );
}

/// An Automation retry can find a committed opener after its executor died
/// before claiming the queued turn. The spent key must not report a delivery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_keyed_create_retry_fails_an_unclaimed_opener_without_replaying_it() {
    use peri_swarm::domain::{InputState, TurnStatus};

    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let logical = LogicalId::parse("agent-create-lost-opener").expect("logical id");
    let input_id = uuid(7140);
    let turn_id = peri_swarm::domain::turn_id_for_input(&input_id);
    let mut command = create_command(&logical, tmp.path(), Some("deliver once"));
    command.initial_input_id = Some(input_id.clone());
    command.defer_initial_turn = true;

    let first = AcpSwarmService::new(Arc::clone(&store), service_config(&base_url, &tmp))
        .defer_turn_execution();
    first.create_session(command.clone()).await.expect("create");
    let items = items_of(&first, &logical).await;
    assert_eq!(items.len(), 1);
    let warm = first
        .create_session(command.clone())
        .await
        .expect("live owner");
    assert!(!warm.created);
    assert_eq!(first.deferred_turns(), 1);
    // Stop ACP without process-level settlement and drop the unpolled job.
    assert!(first.shutdown_all().await[0].complete);
    drop(first);
    assert_eq!(
        store
            .swarm_get_turn(logical.as_str(), &turn_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        TurnStatus::Queued
    );

    let next = AcpSwarmService::new(Arc::clone(&store), service_config(&base_url, &tmp))
        .defer_turn_execution();
    let error = next
        .create_session(command)
        .await
        .expect_err("the previous owner lost its job");
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    assert_eq!(error.details()["operation"], json!("replay_failed_input"));
    assert_eq!(
        store
            .swarm_get_turn(logical.as_str(), &turn_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        TurnStatus::Failed
    );
    assert_eq!(
        store
            .swarm_get_input(logical.as_str(), &input_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        InputState::Failed
    );
    assert_eq!(next.deferred_turns(), 0);
    assert!(!next.is_live(&logical));
    assert_eq!(items_of(&next, &logical).await, items);
    assert_eq!(stub.main_calls(), 0);
}
