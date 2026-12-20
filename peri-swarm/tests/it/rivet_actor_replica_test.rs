//! Replica-group attachment test (requires a local Rivet engine).
//!
//! Child module of `rivet_actor_test.rs`; shares its helpers.

use super::*;

// ── M1: replica group with an external engine ───────────────────────────────

/// Two registries attach to the same externally managed loopback Engine.
/// Prepare the `peri-swarm-m1` pool in the default namespace on port 6420
/// and export its disposable token as `PERI_TEST_RIVET_TOKEN`. Neither
/// registry can own the Engine: shutting down its owner also stops routing.
///
/// The test then stops A and proves that B alone reconstructs the actor from
/// the shared store (`live = false`, the same `MAX(seq)`), replays items from a
/// cursor, and returns 502 when an interrupted row references a missing
/// Peri session.
///
/// Evidence limits:
///
/// - `install_deployment` is **process-level**, so both registries share this
///   process's store and actor configuration. That is equivalent to "both
///   replicas read the same PostgreSQL databases"; it is **not** "two hosts",
///   and it says nothing about a multi-node engine or TLS.
/// - because the deployment is process-wide, run this test alone in its own
///   process: `--test it --ignored --exact
///   rivet_actor_test::replica_tests::<this name>`.
#[ignore = "requires an independent local Rivet Engine with peri-swarm-m1 and PERI_TEST_RIVET_TOKEN"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attaching_registry_recovers_actors_started_by_the_spawning_registry() {
    if std::env::var_os("SWARM_TRACE_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .try_init();
    }
    clear_telemetry_env();
    assert!(
        peri_swarm::actor::deployment::current_deployment().is_none(),
        "a swarm deployment is already installed: this process-wide state belongs to another \
         test. Run this test alone: --test it --ignored --exact \
         rivet_actor_test::replica_tests::an_attaching_registry_recovers_actors_started_by_the_spawning_registry"
    );

    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let session_store: PathBuf = tmp.path().join("threads-m1.db");

    let deployment = install_deployment(StaticDeployment::new(
        Arc::new(MemorySwarmStore::new()),
        ActorServiceConfig {
            settings_json: Some(settings_json(&base_url)),
            session_store_path: Some(session_store),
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
    ));
    let store: Arc<dyn SwarmStore> = deployment.store();

    let logical = LogicalId::parse("agent-m1-a").expect("logical id");
    let running = LogicalId::parse("agent-m1-running").expect("logical id");

    // The control plane must outlive both registries, including a graceful drain of A.
    let token = std::env::var("PERI_TEST_RIVET_TOKEN")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .expect("run with a separate loopback Engine and a disposable PERI_TEST_RIVET_TOKEN");
    let replica_a =
        ServedRegistry::start_with_token(REPLICA_POOL, EngineSpawnMode::Never, &token).await;
    replica_a.wait_ready(logical.as_str()).await;
    let service_a = RivetSwarmService::new(
        replica_a.client.clone(),
        Arc::clone(&store),
        RivetServiceConfig::default(),
    );
    let (_, mut first_turn) = timeout(Duration::from_secs(20), service_a.open_stream(&logical))
        .await
        .expect("open_stream returns as soon as the actor sends headers")
        .expect("pre-subscribe")
        .into_parts();
    let created = service_a
        .create_session(CreateSessionCommand {
            logical_id: logical.clone(),
            cwd: cwd.clone(),
            model: None,
            instructions: Some("m1 replica".to_owned()),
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
        .expect("create through replica A");
    assert!(created.created);
    let (_, terminal) = collect_until_terminal(&mut first_turn, Duration::from_secs(30)).await;
    assert!(
        matches!(&terminal, Some(TurnEvent::Completed { .. })),
        "first turn terminal: {terminal:?}"
    );
    let before = service_a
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
        .expect("items from replica A");
    assert!(!before.items.is_empty(), "the first turn produced items");
    assert_eq!(stub.main_calls(), 1, "exactly one model turn ran on A");

    // ── replica B attaches: same endpoint, namespace and pool ───────────────
    let replica_b =
        ServedRegistry::start_with_token(REPLICA_POOL, EngineSpawnMode::Never, &token).await;
    let attached = replica_b.wait_ready(logical.as_str()).await;
    assert!(
        attached.live,
        "B routes to the actor A already started; the live host lives on A"
    );

    // ── stop A: B alone must reconstruct the actor from the shared store ────
    replica_a.shutdown().await;
    let rebuilt = replica_b.wait_ready(logical.as_str()).await;
    let recovery = rebuilt
        .recovery
        .clone()
        .expect("on_start restored the session row on B");
    assert_eq!(recovery.root_session_id, created.session.root_session_id);
    assert_eq!(
        recovery.last_item_seq, before.last_item_seq,
        "the rebuilt actor restores MAX(seq) from the shared store"
    );
    assert!(
        !rebuilt.live,
        "a rebuilt actor restores only the read-only view (no ACP host)"
    );

    let service_b = RivetSwarmService::new(
        replica_b.client.clone(),
        Arc::clone(&store),
        RivetServiceConfig::default(),
    );
    let after = service_b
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
        .expect("items through replica B");
    assert_eq!(
        after.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        before.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        "B reads the same persisted items as A"
    );

    // Cursor replay on the rebuilt actor (no host): the actor replays from the
    // store, so frames arrive without any model or sandbox service involvement.
    let (_, mut replay) = service_b
        .subscribe(&logical, EventCursor::START)
        .await
        .expect("subscribe through replica B")
        .into_parts();
    let replayed = timeout(Duration::from_secs(20), async {
        let mut items = Vec::new();
        while let Ok(event) = replay.recv().await {
            if let StreamEvent::Item(item) = event {
                items.push(item);
                if items.len() == after.items.len() {
                    break;
                }
            }
        }
        items
    })
    .await
    .expect("cursor replay through replica B");
    assert_eq!(
        replayed.iter().map(|item| item.seq).collect::<Vec<_>>(),
        after.items.iter().map(|item| item.seq).collect::<Vec<_>>(),
        "replay follows the cursor order"
    );

    // A Swarm row with no matching Peri root must fail attachment without
    // inventing a replacement session identity.
    store
        .swarm_upsert_session(SwarmSessionRow {
            logical_id: running.as_str().to_owned(),
            root_session_id: "0192f0c4-0000-7000-8000-0000000000bb".to_owned(),
            actor_key: format!("agent/{}", running.as_str()),
            cwd: cwd.to_string_lossy().into_owned(),
            state: SessionState::Running,
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            agent_id: "root".to_owned(),
            agent: peri_swarm::domain::SessionAgentAttributes::default(),
            metadata: Default::default(),
            prompt_cache_options: None,
            environment: EnvironmentRef {
                kind: EnvironmentKind::None,
                id: None,
            },
            created_at: "2026-11-21T00:00:00.000000Z".to_owned(),
            last_activity_at: "2026-11-21T00:00:00.000000Z".to_owned(),
            last_item_seq: 0,
        })
        .await
        .expect("seed a running row");
    let refused = service_b
        .submit_input(&running, user_input("input-m1-running", "resume"))
        .await
        .expect_err("a missing Peri root cannot be recovered");
    assert_eq!(refused.kind(), ErrorKind::BadGateway, "{refused:?}");
    assert_eq!(refused.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(
        refused.details()["operation"],
        serde_json::json!("acp_child")
    );
    let row = store
        .swarm_get_session(running.as_str())
        .await
        .expect("read the running row")
        .expect("row");
    assert_eq!(
        row.state,
        SessionState::Running,
        "the refusal leaves the row untouched"
    );

    replica_b.shutdown().await;
}
