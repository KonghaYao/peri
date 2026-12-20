//! Swarm 65 P2/S6: `sessions.list` overlays live executor facts.
//!
//! The shared production service owns the merge; the per-session port only
//! reports what its host holds. The local case injects a live approval at the
//! port boundary (the real `AcpSwarmService` overlay is covered by the
//! subscription unit tests), so this file pins the public assembly.
//!
//! The cluster cases cross the actor `overlay` action: one pins the
//! unreachable-actor rule against an endpoint with no engine, one requires the
//! local Rivet engine and is `#[ignore]`d like the other engine tests.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::domain::{
    ApprovalDecision, EnvironmentKind, EventCursor, InputOutcome, InputSubmission, ItemOrder,
    ItemPage, ItemsWindow, LogicalId, OfficialSubagent, OfficialTurn, SessionState, SessionStatus,
    SessionView, SessionsWindow, SubagentPage, SubagentsWindow, SwarmError, TurnPage, TurnsWindow,
};
use peri_swarm::gateway::{RivetDispatch, RivetServiceConfig, RivetSwarmService};
use peri_swarm::service::{
    ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EventSubscription,
    ProductionSwarmService, SessionCommands, SessionOverlay, SessionUpdateCommand, SwarmService,
};
use peri_swarm::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

fn row_in(state: SessionState, logical_id: &str) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: logical_id.to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-0000000000b1".to_owned(),
        actor_key: format!("agent/{logical_id}"),
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        state,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: peri_swarm::domain::SessionAgentAttributes::default(),
        environment: peri_swarm::domain::EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

fn window() -> SessionsWindow {
    SessionsWindow {
        order: ItemOrder::Asc,
        after: None,
        limit: 10,
        agent_id: None,
        metadata: Default::default(),
    }
}

async fn store_with(rows: &[(&str, SessionState)]) -> Arc<dyn SwarmStore> {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    for (logical_id, state) in rows {
        store
            .swarm_upsert_session(row_in(*state, logical_id))
            .await
            .expect("session row");
    }
    store
}

/// A local executor whose live snapshot reports one pending approval for
/// `live_id`; every other command is the real `AcpSwarmService` behavior.
struct LocalOverlay {
    inner: Arc<AcpSwarmService>,
    live_id: LogicalId,
    overlay: SessionOverlay,
    probed: Mutex<Vec<String>>,
}

#[async_trait]
impl SessionCommands for LocalOverlay {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        self.inner.create_session(command).await
    }

    async fn get_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        self.inner.get_session(logical_id).await
    }

    async fn update_session(
        &self,
        logical_id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        self.inner.update_session(logical_id, command).await
    }

    async fn delete_session(&self, logical_id: &LogicalId) -> Result<(), SwarmError> {
        self.inner.delete_session(logical_id).await
    }

    async fn list_turns(
        &self,
        logical_id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        self.inner.list_turns(logical_id, window).await
    }

    async fn get_turn(
        &self,
        logical_id: &LogicalId,
        turn_id: &str,
    ) -> Result<OfficialTurn, SwarmError> {
        self.inner.get_turn(logical_id, turn_id).await
    }

    async fn list_subagents(
        &self,
        logical_id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        self.inner.list_subagents(logical_id, window).await
    }

    async fn get_subagent(
        &self,
        logical_id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        self.inner.get_subagent(logical_id, subagent_id).await
    }

    async fn list_items(
        &self,
        logical_id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        self.inner.list_items(logical_id, window).await
    }

    async fn accept_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.inner.accept_input(logical_id, submission).await
    }

    async fn submit_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.inner.submit_input(logical_id, submission).await
    }

    async fn respond_required_action(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        decision: ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        self.inner
            .respond_required_action(logical_id, request_id, decision, input_id)
            .await
    }

    async fn subscribe(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        self.inner.subscribe(logical_id, start).await
    }

    async fn open_stream(&self, logical_id: &LogicalId) -> Result<EventSubscription, SwarmError> {
        self.inner.open_stream(logical_id).await
    }

    async fn live_overlay(
        &self,
        logical_id: &LogicalId,
    ) -> Result<Option<SessionOverlay>, SwarmError> {
        self.probed.lock().push(logical_id.as_str().to_owned());
        if *logical_id == self.live_id {
            return Ok(Some(self.overlay.clone()));
        }
        self.inner.live_overlay(logical_id).await
    }
}

#[tokio::test]
async fn local_list_overlays_a_live_approval_on_the_production_service() {
    let store = store_with(&[
        ("agent-live", SessionState::Running),
        ("agent-cold", SessionState::Running),
        ("agent-idle", SessionState::Idle),
    ])
    .await;
    let executor = Arc::new(AcpSwarmService::new(
        Arc::clone(&store),
        ActorServiceConfig::cluster_closed(),
    ));
    let commands = Arc::new(LocalOverlay {
        inner: Arc::clone(&executor),
        live_id: id("agent-live"),
        overlay: SessionOverlay {
            recovering: false,
            required_actions: vec![serde_json::json!({ "request_id": "appr_live" })],
        },
        probed: Mutex::new(Vec::new()),
    });
    let service = ProductionSwarmService::with_commands(store, None, Arc::clone(&commands));

    let page = service.list_sessions(window()).await.expect("list");
    let live = page
        .data
        .iter()
        .find(|view| view.id == "agent-live")
        .expect("the live session is listed");
    assert_eq!(live.status, SessionStatus::RequiresAction);
    assert_eq!(live.required_actions[0]["request_id"], "appr_live");
    let cold = page
        .data
        .iter()
        .find(|view| view.id == "agent-cold")
        .expect("the cold session is listed");
    assert_eq!(cold.status, SessionStatus::InProgress);
    assert!(cold.required_actions.is_empty());
    let idle = page
        .data
        .iter()
        .find(|view| view.id == "agent-idle")
        .expect("the idle session is listed");
    assert_eq!(idle.status, SessionStatus::Idle);
    assert_eq!(
        commands.probed.lock().clone(),
        vec!["agent-cold", "agent-live"],
        "only running/recovering rows are probed; an idle row cannot own a host"
    );
}

/// The pre-S6 cluster path answered `None` and the list page never failed. An
/// unreachable actor must keep that contract: no overlay, no 503.
#[tokio::test]
async fn cluster_list_keeps_the_page_when_the_actor_is_unreachable() {
    let store = store_with(&[("agent-cluster", SessionState::Running)]).await;
    let service = RivetSwarmService::new(
        rivetkit::client::Client::new(rivetkit::client::ClientConfig::new("http://127.0.0.1:1")),
        store,
        RivetServiceConfig::default(),
    );

    let page = service
        .list_sessions(window())
        .await
        .expect("an unreachable actor is an empty overlay, not a failed page");
    let row = page
        .data
        .iter()
        .find(|view| view.id == "agent-cluster")
        .expect("the cluster session is listed");
    assert_eq!(row.status, SessionStatus::InProgress);
    assert!(row.required_actions.is_empty());
}

// ── real engine ─────────────────────────────────────────────────────────────

const ENDPOINT: &str = "http://127.0.0.1:6420";
const TOKEN: &str = "default";
const NAMESPACE: &str = "default";
/// Dedicated pool: the engine tests must not share routing state.
const POOL: &str = "peri-swarm-p2-s6";

/// Keep the run hermetic: an inherited Langfuse environment would make the ACP
/// host's `shutdown()` depend on a real endpoint.
fn clear_telemetry_env() {
    for key in [
        "LANGFUSE_PUBLIC_KEY",
        "LANGFUSE_SECRET_KEY",
        "LANGFUSE_HOST",
        "LANGFUSE_BASE_URL",
        "LANGFUSE_USER_ID",
        "LANGFUSE_TRACE_SAMPLING",
    ] {
        std::env::remove_var(key);
    }
}

/// Injected provider settings: the create path loads them, no turn runs, so the
/// base URL never has to answer.
fn settings_json() -> String {
    serde_json::json!({
        "config": {
            "active_alias": "sonnet",
            "providers": [{
                "id": "local-stub",
                "type": "openai",
                "apiKey": "test-key-not-a-credential",
                "baseUrl": "http://127.0.0.1:1/v1",
            }],
            "profiles": {
                "sonnet": { "provider": "local-stub", "model": "stub-model" }
            }
        }
    })
    .to_string()
}

/// Serve the Swarm registry on the local engine.
async fn serve_registry() -> (
    rivetkit::client::Client,
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<rivetkit::prelude::Result<()>>,
) {
    use rivetkit::{EngineSpawnMode, ServeConfig};

    let shutdown = tokio_util::sync::CancellationToken::new();
    let serve_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        peri_swarm::actor::swarm::registry()
            .serve_with_config(
                ServeConfig {
                    endpoint: ENDPOINT.to_owned(),
                    token: Some(TOKEN.to_owned()),
                    namespace: NAMESPACE.to_owned(),
                    pool_name: POOL.to_owned(),
                    engine_spawn: EngineSpawnMode::Always,
                    ..ServeConfig::default()
                },
                serve_shutdown,
            )
            .await
    });
    let client = rivetkit::client::Client::new(
        rivetkit::client::ClientConfig::new(ENDPOINT)
            .token(TOKEN)
            .namespace(NAMESPACE)
            .pool_name(POOL),
    );
    (client, shutdown, task)
}

/// Poll a throwaway key until the engine routes to a started actor.
async fn wait_ready(client: &rivetkit::client::Client) {
    use peri_swarm::actor::swarm::{Info, ACTOR_NAME};
    use rivetkit::client::GetOrCreateOptions;
    use rivetkit::TypedActorHandle;

    let key = vec!["agent".to_owned(), "agent-s6-ready".to_owned()];
    let handle: TypedActorHandle<peri_swarm::actor::swarm::SwarmActor> = TypedActorHandle::new(
        client
            .get_or_create(ACTOR_NAME, key, GetOrCreateOptions::default())
            .expect("warm-up handle"),
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match handle.send(Info {}).await {
            Ok(_) => return,
            Err(error) if tokio::time::Instant::now() < deadline => {
                tracing::debug!(error = %error, "waiting for the actor to start");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(error) => panic!("actor never became ready: {error}"),
        }
    }
}

/// Real engine: the overlay probe resolves the live actor and never creates
/// one. The approval *merge* is pinned locally above; this test proves the
/// transport half (plan §0.4: `Client::get` must not create).
#[ignore = "requires a local Rivet engine; run with --ignored"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cluster_overlay_reads_the_live_actor_without_creating_one() {
    use peri_swarm::actor::deployment::{install_deployment, StaticDeployment};
    use peri_swarm::actor::swarm::{Info, ACTOR_NAME};
    use rivetkit::client::GetOptions;
    use rivetkit::TypedActorHandle;

    clear_telemetry_env();
    let tmp = tempfile::tempdir().expect("tempdir");
    let deployment = install_deployment(StaticDeployment::new(
        Arc::new(MemorySwarmStore::new()),
        ActorServiceConfig {
            settings_json: Some(settings_json()),
            session_store_path: Some(tmp.path().join("threads.db")),
            model: None,
            machine_id: None,
            workspace_root: None,
            session_store: None,
            channel_capacity: 256,
            sandbox: None,
            capability_profile: peri_swarm::actor::DeploymentCapabilityProfile::ClusterClosed,
            vaults: Default::default(),
            artifacts: None,
            internal_base_url: None,
            artifact_mcp_key: None,
        },
    ));
    let store = deployment.store();
    let (client, shutdown, task) = serve_registry().await;
    wait_ready(&client).await;

    let dispatch = Arc::new(RivetDispatch::new(client.clone(), Arc::clone(&store), 256));
    let service =
        ProductionSwarmService::with_commands(Arc::clone(&store), None, Arc::clone(&dispatch));

    // 1. A key with no actor answers "no live host" and stays uncreated.
    let absent = id("agent-s6-absent");
    assert!(
        dispatch
            .live_overlay(&absent)
            .await
            .expect("probe")
            .is_none(),
        "an absent actor has no live facts"
    );

    // 2. Create a session through the gateway: the actor now owns a host, so
    //    the same probe crosses the real `overlay` action and answers a
    //    snapshot instead of `None`.
    let logical = id("agent-s6-live");
    let created = service
        .create_session(CreateSessionCommand {
            logical_id: logical.clone(),
            cwd: PathBuf::from(tmp.path()),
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
        .expect("create session through the actor");
    assert!(created.created, "first create must create");
    let live = dispatch
        .live_overlay(&logical)
        .await
        .expect("probe")
        .expect("the actor owns a live host");
    assert!(!live.recovering);
    assert!(live.required_actions.is_empty());

    // 3. The list overlay probes the same row the same way.
    let mut running = store
        .swarm_get_session(logical.as_str())
        .await
        .expect("read row")
        .expect("created row");
    running.state = SessionState::Running;
    store
        .swarm_upsert_session(running)
        .await
        .expect("running row");
    let page = service.list_sessions(window()).await.expect("list");
    let listed = page
        .data
        .iter()
        .find(|view| view.id == logical.as_str())
        .expect("the live session is listed");
    assert_eq!(listed.status, SessionStatus::InProgress);
    assert!(listed.required_actions.is_empty());

    // 4. The probe really resolved nothing above: `get` never created the
    //    absent actor, so an action against it still fails.
    let key = vec!["agent".to_owned(), absent.as_str().to_owned()];
    let handle: TypedActorHandle<peri_swarm::actor::swarm::SwarmActor> = TypedActorHandle::new(
        client
            .get(ACTOR_NAME, key, GetOptions::default())
            .expect("absent handle"),
    );
    assert!(
        handle.send(Info {}).await.is_err(),
        "the overlay probe must not mint an actor"
    );

    shutdown.cancel();
    let _ = task.await;
}

/// A just-deleted actor may be unreachable while the registry retires it.
/// Only a successful state-store lookup proving absence permits a 404.
#[tokio::test]
async fn retrieval_during_actor_teardown_distinguishes_absence_from_an_outage() {
    use peri_swarm::domain::ErrorCode;
    let store = store_with(&[("agent-live", SessionState::Idle)]).await;
    let service = RivetSwarmService::new(
        rivetkit::client::Client::new(rivetkit::client::ClientConfig::new("http://127.0.0.1:1")),
        store,
        RivetServiceConfig::default(),
    );
    let missing = service
        .retrieve_session(&id("agent-deleted"))
        .await
        .unwrap_err();
    assert_eq!(missing.code(), ErrorCode::UnknownAgent);
    let offline = service
        .retrieve_session(&id("agent-live"))
        .await
        .unwrap_err();
    assert_eq!(offline.code(), ErrorCode::UpstreamUnavailable);
}
