use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_process_acp_session_projects_turns_steering_cancel_and_paging() {
    if std::env::var_os("SWARM_TRACE_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .try_init();
    }
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = Arc::new(
        AcpSwarmService::new(
            Arc::new(MemorySwarmStore::new()),
            ActorServiceConfig {
                settings_json: Some(settings_json(&base_url)),
                session_store_path: Some(session_store_path(&tmp)),
                session_store: None,
                machine_id: None,
                workspace_root: None,
                model: None,
                channel_capacity: 512,
                sandbox: None,
                capability_profile: peri_swarm::actor::DeploymentCapabilityProfile::ClusterClosed,
                vaults: Default::default(),
                artifacts: None,
                internal_base_url: None,
                artifact_mcp_key: None,
            },
        )
        .defer_turn_execution(),
    );
    let logical = LogicalId::parse("agent-s4-e2e").expect("logical id");

    // Register the stream before the first turn executes (`open_stream`).
    let (_, mut live) = service
        .open_stream(&logical)
        .await
        .expect("pre-subscribe")
        .into_parts();

    // ── create + first turn ────────────────────────────────────────────────
    let created = service
        .create_session(CreateSessionCommand {
            logical_id: logical.clone(),
            cwd: cwd.clone(),
            model: None,
            instructions: Some("keep it short".to_owned()),
            mcp_tools: Vec::new(),
            metadata: Default::default(),
            prompt_cache_options: Default::default(),
            initial_input: Some("hello".to_owned()),
            initial_input_id: None,
            saved_agent: None,
            environment: EnvironmentKind::None,
            environment_id: None,
            vault_ids: peri_swarm::vaults::session::VaultIds::Keep,
            vault_allowed_domains: None,
            root_session_id: None,
            defer_initial_turn: false,
        })
        .await
        .expect("create session");
    assert!(created.created, "first create must create");
    assert!(
        matches!(
            created.session.state,
            SessionState::Running | SessionState::Idle
        ),
        "create with an initial input starts a turn: {:?}",
        created.session.state
    );
    assert_eq!(created.session.cwd, cwd.to_string_lossy());
    assert_eq!(
        created.session.agent.instructions.as_deref(),
        Some("keep it short")
    );
    let root_session_id = created.session.root_session_id.clone();
    let parsed = uuid::Uuid::parse_str(&root_session_id).expect("uuid root session id");
    assert_eq!(
        parsed.get_version(),
        Some(uuid::Version::SortRand),
        "reserved root session id must be UUIDv7"
    );
    assert_eq!(
        stub.main_calls(),
        1,
        "one turn request for the first turn (total requests incl. helpers: {})",
        stub.calls()
    );

    let first = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(&first.terminal, Some(TurnEvent::Completed { stop_reason, .. }) if stop_reason == "end_turn"),
        "first turn terminal: {:?}",
        first.terminal
    );
    let first_texts = completed_text(&first);
    assert_eq!(first_texts.len(), 1, "one completed message stream");
    assert_eq!(first_texts[0].1, format!("{TURN_PREFIX}0"));
    // `model`/`instructions` reach the provider through the assembled config.
    let recorded = stub.requests();
    assert_eq!(
        recorded[0].get("model").and_then(Value::as_str),
        Some("stub-model"),
        "the profile model is what the provider is asked for"
    );
    assert!(
        recorded[0]
            .get("messages")
            .and_then(Value::as_array)
            .is_some_and(|messages| {
                messages.iter().any(|message| {
                    message_content_text(&message["content"]).contains("keep it short")
                })
            }),
        "inline instructions reach the model request: {}",
        recorded[0]
    );
    let idle = service.get_session(&logical).await.expect("session view");
    assert_eq!(idle.state, SessionState::Idle, "turn finished");
    // The accepted input is a single user frame; the host's echo is not
    // projected, so the log can be folded into the full conversation.
    let user_items: Vec<_> = first
        .items
        .iter()
        .filter(|item| item.payload["role"] == "user")
        .collect();
    assert_eq!(user_items.len(), 1, "one frame per accepted input");
    assert_eq!(user_items[0].payload["text"], json!("hello"));
    // The assistant stream is one merged row; its live deltas carry the same
    // identity but are not rows (see `StreamEvent::Delta`).
    let message_items: Vec<_> = first
        .items
        .iter()
        .filter(|item| item.kind == ItemKind::Message && item.payload["messageId"].is_string())
        .collect();
    assert_eq!(
        message_items.len(),
        1,
        "one persisted row per assistant stream"
    );
    assert_eq!(message_items[0].payload["complete"], json!(true));
    let ids: HashSet<_> = message_items
        .iter()
        .map(|item| item.item_id.clone())
        .collect();
    assert_eq!(ids.len(), 1, "one stable item id per message");
    assert!(first
        .turns
        .iter()
        .any(|turn| matches!(turn, TurnEvent::Started { .. })));
    let seqs: Vec<u64> = first.items.iter().map(|item| item.seq).collect();
    assert!(
        seqs.windows(2).all(|pair| pair[0] < pair[1]),
        "item seq is strictly increasing"
    );

    // ── follow-up turn while idle ──────────────────────────────────────────
    let follow = service
        .submit_input(&logical, user_input(&uuid(1), InputMode::Turn, "again"))
        .await
        .expect("follow-up accepted");
    assert_eq!(follow.disposition, Disposition::Inserted);
    assert_eq!(
        stub.main_calls(),
        2,
        "the follow-up opened a second model request"
    );
    let second = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(matches!(second.terminal, Some(TurnEvent::Completed { .. })));
    assert_eq!(completed_text(&second)[0].1, format!("{TURN_PREFIX}1"));

    // ── steering inside a running turn ─────────────────────────────────────
    // Hold the in-flight answer so the steer lands while the turn is waiting on
    // the model: the host cancels that attempt and continues the handed-off
    // input as a queued run.
    stub.set_delay(3000);
    let turn = {
        let service = Arc::clone(&service);
        let logical = logical.clone();
        let submission = user_input(&uuid(2), InputMode::Turn, "running turn");
        tokio::spawn(async move { service.submit_input(&logical, submission).await })
    };
    assert!(
        wait_for_main_calls(&stub, 3, Duration::from_secs(15)).await,
        "third model request started"
    );
    let steer = service
        .submit_input(
            &logical,
            user_input(&uuid(3), InputMode::Steer, "steer-me-now"),
        )
        .await
        .expect("steer accepted while running");
    assert!(steer.accepted);
    let running = service.get_session(&logical).await.expect("session view");
    assert_eq!(
        running.state,
        SessionState::Running,
        "steering must not close the turn"
    );
    // The host cancels the in-flight attempt and continues the handoff as a
    // queued run; the same Swarm turn ends when that run terminates.
    assert!(
        wait_for_main_calls(&stub, 4, Duration::from_secs(30)).await,
        "the steer continuation reached the model (calls={}, main={}, bodies={})",
        stub.calls(),
        stub.main_calls(),
        stub.requests()
            .iter()
            .map(|body| body["messages"].to_string())
            .collect::<Vec<_>>()
            .join("\n---\n")
    );
    let third = collect_until_terminal(&mut live, Duration::from_secs(60)).await;
    let turn_result = timeout(Duration::from_secs(60), turn)
        .await
        .expect("turn task finished")
        .expect("turn task joined")
        .expect("running turn accepted");
    assert_eq!(turn_result.input_id, uuid(2));
    assert!(
        matches!(
            &third.terminal,
            Some(TurnEvent::Completed { stop_reason, .. }) if stop_reason == "end_turn"
        ),
        "the steered turn ends with the continuation, got {:?}",
        third.terminal
    );
    assert!(
        stub.delivered_user_texts()
            .iter()
            .any(|text| text.contains("steer-me-now")),
        "the steer input reached the model inside the running turn"
    );
    assert_eq!(
        third
            .turns
            .iter()
            .filter(|turn| matches!(turn, TurnEvent::Completed { .. }))
            .count(),
        1,
        "steering must not open a second Swarm turn"
    );
    assert_eq!(
        third
            .turns
            .iter()
            .filter(|turn| matches!(turn, TurnEvent::Started { .. }))
            .count(),
        1,
        "the queued run continues the open turn instead of starting one"
    );

    // A second `mode=turn` input while running is refused, not silently queued.
    stub.set_delay(400);
    let main_before = stub.main_calls();
    let running_turn = {
        let service = Arc::clone(&service);
        let logical = logical.clone();
        let submission = user_input(&uuid(4), InputMode::Turn, "will be cancelled");
        tokio::spawn(async move { service.submit_input(&logical, submission).await })
    };
    assert!(wait_for_main_calls(&stub, main_before + 1, Duration::from_secs(15)).await);
    let conflict = service
        .submit_input(
            &logical,
            user_input(&uuid(5), InputMode::Turn, "not allowed"),
        )
        .await
        .expect_err("second turn while running");
    assert_eq!(conflict.code(), ErrorCode::TurnInProgress);

    // ── cancel is bound to the observed turn ──────────────────────────────
    let cancel = service
        .submit_input(&logical, control_input(&uuid(7), "cancel"))
        .await
        .expect("cancel accepted");
    assert_eq!(cancel.mode, InputMode::Turn);
    let cancelled_events = collect_until_terminal(&mut live, Duration::from_secs(40)).await;
    let cancelled_terminal = cancelled_events
        .terminal
        .clone()
        .expect("cancelled turn terminal");
    assert!(
        matches!(&cancelled_terminal, TurnEvent::Completed { stop_reason, .. } if stop_reason == "cancelled")
            || matches!(&cancelled_terminal, TurnEvent::Failed { .. }),
        "cancel terminal: {cancelled_terminal:?}"
    );
    let _ = timeout(Duration::from_secs(40), running_turn)
        .await
        .expect("cancelled turn task finished");

    // A stale cancel while idle must not stop the next turn.
    let stale = service
        .submit_input(&logical, control_input(&uuid(8), "cancel"))
        .await
        .expect("stale cancel accepted");
    assert!(stale.accepted);
    stub.set_delay(0);
    let calls_before = stub.main_calls();
    let after_cancel = service
        .submit_input(
            &logical,
            user_input(&uuid(9), InputMode::Turn, "after cancel"),
        )
        .await
        .expect("next turn after cancel");
    assert!(after_cancel.accepted);
    let after = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(&after.terminal, Some(TurnEvent::Completed { stop_reason, .. }) if stop_reason == "end_turn"),
        "the turn after a stale cancel must run to completion, got {:?}",
        after.terminal
    );
    assert_eq!(
        stub.main_calls(),
        calls_before + 1,
        "exactly one more model call"
    );

    // ── reconnect from persisted history ─────────────────────────────────
    let all = service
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
    assert!(!all.items.is_empty());
    assert_eq!(all.last_item_seq, all.items.last().expect("last item").seq);

    let (backlog, mut reconnected) = service
        .subscribe(&logical, EventCursor::START)
        .await
        .expect("subscribe")
        .into_parts();
    let replayed: Vec<_> = backlog
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Item(item) => Some(item.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        replayed.len(),
        all.items.len(),
        "reconnect replays every persisted item exactly once"
    );
    assert_eq!(
        replayed.iter().map(|item| item.seq).collect::<Vec<_>>(),
        all.items.iter().map(|item| item.seq).collect::<Vec<_>>()
    );

    let midpoint = all.items[all.items.len() / 2].seq;
    let (tail, _) = service
        .subscribe(&logical, EventCursor::after(midpoint))
        .await
        .expect("subscribe tail")
        .into_parts();
    assert!(tail
        .iter()
        .all(|event| event.item_seq().is_none_or(|seq| seq > midpoint)));

    // Live delivery still works after a reconnect subscription.
    let before_live = stub.main_calls();
    let live_turn = service
        .submit_input(&logical, user_input(&uuid(10), InputMode::Turn, "live"))
        .await
        .expect("live turn");
    assert!(live_turn.accepted);
    let live_events = collect_until_terminal(&mut reconnected, Duration::from_secs(30)).await;
    assert!(matches!(
        live_events.terminal,
        Some(TurnEvent::Completed { .. })
    ));
    assert_eq!(stub.main_calls(), before_live + 1);

    // ── item paging ───────────────────────────────────────────────────────
    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = service
            .list_items(
                &logical,
                ItemsWindow {
                    order: ItemOrder::Asc,
                    after,
                    after_id: None,
                    limit: 2,
                },
            )
            .await
            .expect("page");
        // `limit` counts items, so `items` (every row of the page's items) can
        // exceed it; `data` carries exactly one row per item.
        assert!(page.data.len() <= 2);
        paged.extend(page.items.iter().map(|item| item.seq));
        match page.next_cursor {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    assert_eq!(
        paged,
        all.items
            .iter()
            .map(|item| item.seq)
            .chain(
                service
                    .list_items(
                        &logical,
                        ItemsWindow {
                            order: ItemOrder::Asc,
                            after: Some(all.items.last().expect("last").seq),
                            after_id: None,
                            limit: ItemsWindow::MAX_LIMIT,
                        },
                    )
                    .await
                    .expect("items after")
                    .items
                    .iter()
                    .map(|item| item.seq)
            )
            .collect::<Vec<_>>(),
        "paging visits every seq once, in order"
    );

    // ── ACP history paging (`_peri/history/read`) ───────────────────────────────
    let initial = service
        .load_history(&logical, None, None)
        .await
        .expect("initial history");
    assert!(
        initial.snapshot_token.is_some(),
        "negotiated history pagination returns a snapshot token"
    );
    if let Some(cursor) = initial.next_cursor.clone() {
        let page = service
            .load_history(&logical, Some(&cursor), Some(1))
            .await
            .expect("history page");
        assert_eq!(page.snapshot_token, initial.snapshot_token);
    }
    let limit_without_cursor = service
        .load_history(&logical, None, Some(1))
        .await
        .expect_err("limit without cursor");
    assert_eq!(limit_without_cursor.code(), ErrorCode::InvalidInput);
    let malformed = service
        .load_history(&logical, Some("not-a-cursor"), None)
        .await
        .expect_err("malformed cursor");
    assert_eq!(malformed.code(), ErrorCode::InvalidInput);

    // ── teardown ──────────────────────────────────────────────────────────
    let reports = service.shutdown_all().await;
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].complete,
        "host shutdown report: {:?}",
        reports[0]
    );
    assert_eq!(reports[0].session_id, root_session_id);
}

#[ignore = "local ACP measurement; the production idle path uses _peri/attempt"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_mq_dispatch_produces_a_turn() {
    // Measurement for `design §9 R2`: does `session/input/enqueue` +
    // `session/input/dispatch` reach the model while the session is idle?
    // The answer decides whether `mode=turn` can share the steer path.
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let logical = LogicalId::parse("agent-s4-idle-mq").expect("logical id");
    let log = Arc::new(peri_swarm::actor::ItemLog::new(
        logical.as_str(),
        Arc::new(MemorySwarmStore::new()),
        broadcast::channel(64).0,
        Arc::new(AtomicU64::new(0)),
    ));
    let child = peri_swarm::actor::AcpChild::spawn(
        peri_swarm::actor::ChildConfig {
            capability_profile: peri_swarm::actor::DeploymentCapabilityProfile::ClusterClosed,
            cwd: tmp.path().to_path_buf(),
            session_store: peri_swarm::actor::runtime::local_session_store(Some(
                session_store_path(&tmp),
            )),
            settings_json: Some(settings_json(&base_url)),
            machine_id: None,
            workspace_root: None,
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            workspace: None,
            artifacts_mcp: None,
            root_session_id: uuid(40),
            session_resources: None,
        },
        Arc::clone(&log),
    )
    .await
    .expect("spawn child");

    let snapshot = child.snapshot().await.expect("snapshot");
    let generation = snapshot
        .get("generation")
        .and_then(Value::as_str)
        .expect("generation")
        .to_owned();
    child
        .enqueue_input(
            &uuid(41),
            &generation,
            &uuid::Uuid::now_v7().to_string(),
            "idle mq input",
        )
        .await
        .expect("enqueue");
    child
        .dispatch_inputs(&generation, &uuid::Uuid::now_v7().to_string(), &[uuid(41)])
        .await
        .expect("dispatch");

    let reached_model = wait_for_main_calls(&stub, 1, Duration::from_secs(60)).await;
    eprintln!(
        "IDLE_MQ reached_model={reached_model} calls={} main={}",
        stub.calls(),
        stub.main_calls()
    );
    let shutdown = child.shutdown().await;
    assert!(
        reached_model,
        "idle enqueue+dispatch must open a turn: calls={} main={}",
        stub.calls(),
        stub.main_calls()
    );
    assert!(shutdown.complete, "host shutdown: {shutdown:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_unavailable_is_a_diagnosable_error() {
    clear_telemetry_env();
    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let service = AcpSwarmService::new(
        Arc::clone(&store),
        ActorServiceConfig {
            // A trusted document with no provider profile: assembly must fail
            // before a host is spawned, and the client must get a 502 that says
            // *what* is missing (never a credential value).
            settings_json: Some(json!({ "config": {} }).to_string()),
            session_store_path: Some(session_store_path(&tmp)),
            session_store: None,
            machine_id: None,
            workspace_root: None,
            model: None,
            channel_capacity: 16,
            sandbox: None,
            capability_profile: peri_swarm::actor::DeploymentCapabilityProfile::ClusterClosed,
            vaults: Default::default(),
            artifacts: None,
            internal_base_url: None,
            artifact_mcp_key: None,
        },
    )
    .defer_turn_execution();
    let logical = LogicalId::parse("agent-s4-no-model").expect("logical id");
    let error = service
        .create_session(CreateSessionCommand {
            logical_id: logical.clone(),
            cwd: tmp.path().to_path_buf(),
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            metadata: Default::default(),
            prompt_cache_options: Default::default(),
            initial_input: None,
            initial_input_id: None,
            saved_agent: None,
            environment: EnvironmentKind::None,
            environment_id: None,
            vault_ids: peri_swarm::vaults::session::VaultIds::Keep,
            vault_allowed_domains: None,
            root_session_id: None,
            defer_initial_turn: false,
        })
        .await
        .expect_err("no provider");
    assert_eq!(error.code(), ErrorCode::AgentError);
    assert_eq!(error.kind(), peri_swarm::domain::ErrorKind::BadGateway);
    assert!(
        error.message().contains("no LLM provider"),
        "message: {}",
        error.message()
    );
    // The identity row survives as `creating` so a retry keeps the reserved
    // root id; no host is live for it (`design §3`).
    let row = store
        .swarm_get_session(logical.as_str())
        .await
        .expect("read the row")
        .expect("the interrupted create keeps its row");
    assert_eq!(row.state, SessionState::Creating);
    assert!(!service.is_live(&logical));
    assert!(service.shutdown_all().await.is_empty());
}
