//! Swarm 65 P2/S1: `sessions.list` overlays live executor facts.
//!
//! The shared production service owns the merge; the per-session port only
//! reports what its host holds. The local case injects a live approval at the
//! port boundary (the real `AcpSwarmService` overlay is covered by the
//! subscription unit tests), so this file pins the public assembly.
//!
//! The cluster case is `#[ignore]`d until P2/S6 adds the `Overlay` action:
//! today `RivetDispatch` answers `None`, exactly like the pre-P2 gateway.

use std::sync::Arc;

use async_trait::async_trait;
use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::domain::{
    ApprovalDecision, EventCursor, InputSubmission, ItemOrder, ItemPage, ItemsWindow, LogicalId,
    OfficialSubagent, OfficialTurn, SessionState, SessionStatus, SessionView, SessionsWindow,
    SubagentPage, SubagentsWindow, SwarmError, TurnPage, TurnsWindow,
};
use peri_swarm::gateway::{RivetServiceConfig, RivetSwarmService};
use peri_swarm::service::{
    AcceptedInput, ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EventSubscription,
    PendingTurn, ProductionSwarmService, SessionCommands, SessionOverlay, SessionUpdateCommand,
    SwarmService,
};
use peri_swarm::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

fn row(logical_id: &str) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: logical_id.to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-0000000000b1".to_owned(),
        actor_key: format!("agent/{logical_id}"),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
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

async fn store_with(ids: &[&str]) -> Arc<dyn SwarmStore> {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    for logical_id in ids {
        store
            .swarm_upsert_session(row(logical_id))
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
    ) -> Result<AcceptedInput, SwarmError> {
        self.inner.accept_input(logical_id, submission).await
    }

    async fn run_pending_turn(&self, pending: PendingTurn) -> Result<(), SwarmError> {
        self.inner.run_pending_turn(pending).await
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

    async fn open_stream(&self, logical_id: &LogicalId) -> EventSubscription {
        self.inner.open_stream(logical_id).await
    }

    async fn live_overlay(
        &self,
        logical_id: &LogicalId,
    ) -> Result<Option<SessionOverlay>, SwarmError> {
        if *logical_id == self.live_id {
            return Ok(Some(self.overlay.clone()));
        }
        self.inner.live_overlay(logical_id).await
    }
}

#[tokio::test]
async fn local_list_overlays_a_live_approval_on_the_production_service() {
    let store = store_with(&["agent-live", "agent-cold"]).await;
    let executor = Arc::new(AcpSwarmService::new(
        Arc::clone(&store),
        ActorServiceConfig::default(),
    ));
    let commands = Arc::new(LocalOverlay {
        inner: Arc::clone(&executor),
        live_id: id("agent-live"),
        overlay: SessionOverlay {
            recovering: false,
            required_actions: vec![serde_json::json!({ "request_id": "appr_live" })],
        },
    });
    let service = ProductionSwarmService::with_commands(store, None, commands);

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
    assert_eq!(cold.status, SessionStatus::Idle);
    assert!(cold.required_actions.is_empty());
}

#[ignore = "P2-S6: RivetDispatch::live_overlay pending Overlay action"]
#[tokio::test]
async fn cluster_list_overlays_the_actor_approval_snapshot() {
    use rivetkit::client::{Client, ClientConfig};

    let store = store_with(&["agent-cluster"]).await;
    let service = RivetSwarmService::new(
        Client::new(ClientConfig::new("http://127.0.0.1:1")),
        store,
        RivetServiceConfig::default(),
    );

    let page = service.list_sessions(window()).await.expect("list");
    let live = page
        .data
        .iter()
        .find(|view| view.id == "agent-cluster")
        .expect("the cluster session is listed");
    assert_eq!(
        live.status,
        SessionStatus::RequiresAction,
        "the actor owns the live approval snapshot; the gateway list overlays it"
    );
    assert!(!live.required_actions.is_empty());
}
