//! The shared production service decides only cross-session facts.
//!
//! Per-session commands are recorded through a fake [`SessionCommands`] port so
//! these tests also pin *which* calls the shared layer makes: list never
//! creates, open_stream never checks a row, and only retrieve probes the
//! sandbox bridge.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine as _;
use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::broadcast;

use crate::dispatch::{SessionCommands, SessionOverlay};
use crate::domain::{
    ApprovalDecision, EventCursor, InputOutcome, InputSubmission, ItemOrder, ItemPage, ItemsWindow,
    LogicalId, OfficialSubagent, OfficialTurn, SandboxState, SandboxView, SessionState,
    SessionStatus, SessionView, SessionsWindow, SubagentPage, SubagentsWindow, SwarmError,
    TurnPage, TurnsWindow,
};
use crate::sandbox::{SandboxClient, SandboxClientConfig};
use crate::service::{
    project_session, ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EventSubscription,
    ProductionSwarmService, SessionUpdateCommand, SwarmService,
};
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

struct Recording {
    calls: Mutex<Vec<&'static str>>,
    /// Ids the shared list layer asked for a live overlay.
    probed: Mutex<Vec<String>>,
    /// One id whose probe fails, to pin the page-level failure rule.
    fail_overlay_for: Option<String>,
    stall: bool,
    overlay: Option<SessionOverlay>,
    row: SwarmSessionRow,
    sandbox: Option<SandboxView>,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            probed: Mutex::new(Vec::new()),
            fail_overlay_for: None,
            stall: false,
            overlay: None,
            row: row("agent-recording"),
            sandbox: None,
        }
    }
}

impl Recording {
    fn with_overlay(row: SwarmSessionRow, overlay: Option<SessionOverlay>) -> Self {
        Self {
            overlay,
            row,
            ..Self::default()
        }
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().clone()
    }

    fn probed(&self) -> Vec<String> {
        self.probed.lock().clone()
    }

    fn record(&self, call: &'static str) {
        self.calls.lock().push(call);
    }
}

fn unused() -> SwarmError {
    SwarmError::upstream_unavailable("test_stub")
}

fn subscription() -> EventSubscription {
    let (sender, receiver) = broadcast::channel(1);
    drop(sender);
    EventSubscription::new(Vec::new(), receiver, Arc::new(AtomicU64::new(0)))
}

#[async_trait]
impl SessionCommands for Recording {
    async fn create_session(
        &self,
        _command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        self.record("create_session");
        Err(unused())
    }

    async fn get_session(&self, _id: &LogicalId) -> Result<SessionView, SwarmError> {
        self.record("get_session");
        Ok(project_session(
            &self.row,
            None,
            false,
            self.sandbox.clone(),
            Vec::new(),
            Vec::new(),
        ))
    }

    async fn update_session(
        &self,
        _id: &LogicalId,
        _command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        self.record("update_session");
        Err(unused())
    }

    async fn delete_session(&self, _id: &LogicalId) -> Result<(), SwarmError> {
        self.record("delete_session");
        Err(unused())
    }

    async fn list_turns(
        &self,
        _id: &LogicalId,
        _window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        self.record("list_turns");
        Err(unused())
    }

    async fn get_turn(&self, _id: &LogicalId, _turn_id: &str) -> Result<OfficialTurn, SwarmError> {
        self.record("get_turn");
        Err(unused())
    }

    async fn list_subagents(
        &self,
        _id: &LogicalId,
        _window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        self.record("list_subagents");
        Err(unused())
    }

    async fn get_subagent(
        &self,
        _id: &LogicalId,
        _subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        self.record("get_subagent");
        Err(unused())
    }

    async fn list_items(
        &self,
        _id: &LogicalId,
        _window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        self.record("list_items");
        Err(unused())
    }

    async fn accept_input(
        &self,
        _id: &LogicalId,
        _submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.record("accept_input");
        Err(unused())
    }

    async fn submit_input(
        &self,
        _id: &LogicalId,
        _submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.record("submit_input");
        Err(unused())
    }

    async fn respond_required_action(
        &self,
        _id: &LogicalId,
        _request_id: &str,
        _decision: ApprovalDecision,
        _input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        self.record("respond_required_action");
        Err(unused())
    }

    async fn subscribe(
        &self,
        _id: &LogicalId,
        _start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        self.record("subscribe");
        Ok(subscription())
    }

    async fn open_stream(&self, _id: &LogicalId) -> Result<EventSubscription, SwarmError> {
        self.record("open_stream");
        Ok(subscription())
    }

    async fn live_overlay(&self, id: &LogicalId) -> Result<Option<SessionOverlay>, SwarmError> {
        self.record("live_overlay");
        self.probed.lock().push(id.as_str().to_owned());
        if self.stall {
            std::future::pending::<()>().await;
        }
        if self.fail_overlay_for.as_deref() == Some(id.as_str()) {
            return Err(unused());
        }
        Ok(self.overlay.clone())
    }
}

fn row(id: &str) -> SwarmSessionRow {
    row_in(SessionState::Idle, id)
}

fn row_in(state: SessionState, id: &str) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: id.to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-0000000000aa".to_owned(),
        actor_key: format!("agent/{id}"),
        cwd: "/tmp".to_owned(),
        state,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        environment: crate::domain::EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

fn window(limit: u32) -> SessionsWindow {
    SessionsWindow {
        order: ItemOrder::Asc,
        after: None,
        limit,
        agent_id: None,
        metadata: Default::default(),
    }
}

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

async fn store_with(ids: &[&str]) -> Arc<dyn SwarmStore> {
    store_with_state(ids, SessionState::Idle).await
}

/// Rows in `state`; only `running`/`recovering` rows are overlay candidates.
async fn store_with_state(ids: &[&str], state: SessionState) -> Arc<dyn SwarmStore> {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    for logical_id in ids {
        store
            .swarm_upsert_session(row_in(state, logical_id))
            .await
            .expect("session row");
    }
    store
}

#[tokio::test]
async fn list_overlays_live_actions_without_creating_a_session() {
    let store = store_with_state(&["agent-one", "agent-two"], SessionState::Recovering).await;
    let commands = Arc::new(Recording::with_overlay(
        row("agent-one"),
        Some(SessionOverlay {
            recovering: true,
            required_actions: vec![json!({ "request_id": "appr_1" })],
        }),
    ));
    let service = ProductionSwarmService::with_commands(store, None, Arc::clone(&commands));

    let page = service.list_sessions(window(10)).await.expect("list");
    assert_eq!(page.data.len(), 2);
    for view in &page.data {
        assert_eq!(view.state, SessionState::Running, "the host is recovering");
        assert_eq!(view.status, SessionStatus::RequiresAction);
        assert_eq!(view.required_actions.len(), 1);
    }
    assert_eq!(
        commands.calls(),
        vec!["live_overlay", "live_overlay"],
        "list reads rows and overlays live facts; it never creates"
    );
    drop(service);
}

#[tokio::test]
async fn list_without_a_live_overlay_keeps_the_row_projection() {
    let store = store_with_state(&["agent-cold"], SessionState::Running).await;
    let commands = Arc::new(Recording::with_overlay(row("agent-cold"), None));
    let service = ProductionSwarmService::with_commands(store, None, Arc::clone(&commands));

    let page = service.list_sessions(window(10)).await.expect("list");
    assert_eq!(page.data.len(), 1);
    assert_eq!(
        page.data[0].state,
        SessionState::Running,
        "the overlay must not rewrite a row it cannot see"
    );
    assert_eq!(page.data[0].status, SessionStatus::InProgress);
    assert!(page.data[0].required_actions.is_empty());
    assert_eq!(commands.calls(), vec!["live_overlay"]);
}

#[tokio::test]
async fn list_probes_only_live_rows_and_survives_one_failed_probe() {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(row_in(SessionState::Running, "agent-running"))
        .await
        .expect("running row");
    store
        .swarm_upsert_session(row_in(SessionState::Idle, "agent-idle"))
        .await
        .expect("idle row");
    let commands = Arc::new(Recording {
        fail_overlay_for: Some("agent-running".to_owned()),
        ..Recording::default()
    });
    let service = ProductionSwarmService::with_commands(store, None, Arc::clone(&commands));

    let page = service.list_sessions(window(10)).await.expect("list");
    assert_eq!(page.data.len(), 2, "a failed probe must not fail the page");
    assert_eq!(
        commands.probed(),
        vec!["agent-running"],
        "only a row that can own a live host is probed"
    );
    let running = page
        .data
        .iter()
        .find(|view| view.id == "agent-running")
        .expect("running row");
    assert_eq!(
        running.status,
        SessionStatus::InProgress,
        "the failed probe leaves the row projection intact"
    );
}

#[tokio::test(start_paused = true)]
async fn slow_replicas_share_one_page_deadline() {
    let store = store_with_state(&["agent-a", "agent-b", "agent-c"], SessionState::Running).await;
    let commands = Arc::new(Recording {
        stall: true,
        ..Recording::default()
    });
    let service = ProductionSwarmService::with_commands(store, None, Arc::clone(&commands));
    let start = tokio::time::Instant::now();
    let page = service.list_sessions(window(10)).await.unwrap();
    assert_eq!(page.data.len(), 3);
    assert_eq!(commands.probed().len(), 3);
    assert!(start.elapsed() < std::time::Duration::from_millis(1100));
}

#[tokio::test]
async fn list_probes_at_most_the_overlay_bound() {
    let ids: Vec<String> = (0..40).map(|index| format!("agent-{index:02}")).collect();
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let store = store_with_state(&refs, SessionState::Running).await;
    let commands = Arc::new(Recording::default());
    let service = ProductionSwarmService::with_commands(store, None, Arc::clone(&commands));

    service.list_sessions(window(40)).await.expect("list");
    assert_eq!(
        commands.probed().len(),
        32,
        "one page bounds the actor round trips by MAX_LIST_OVERLAY"
    );
}

/// The Cluster `overlay` action carries this payload verbatim; a rename would
/// silently drop the live half of the list page across the transport.
#[test]
fn session_overlay_keeps_its_camel_case_action_wire_shape() {
    let overlay = SessionOverlay {
        recovering: true,
        required_actions: vec![json!({ "request_id": "appr_wire" })],
    };
    let wire = serde_json::to_value(&overlay).expect("serialize");
    assert_eq!(
        wire,
        json!({
            "recovering": true,
            "requiredActions": [{ "request_id": "appr_wire" }],
        })
    );
    let decoded: SessionOverlay = serde_json::from_value(wire).expect("deserialize");
    assert_eq!(decoded, overlay);
}

#[tokio::test]
async fn subscribe_rejects_an_unknown_session_before_the_executor() {
    let store = store_with(&["agent-known"]).await;
    let commands = Arc::new(Recording::default());
    let service = ProductionSwarmService::with_commands(store, None, Arc::clone(&commands));

    let error = service
        .subscribe(&id("agent-missing"), EventCursor::Tail)
        .await
        .expect_err("unknown session");
    assert_eq!(error.code(), crate::domain::ErrorCode::UnknownAgent);
    assert!(
        commands.calls().is_empty(),
        "no command reaches the executor"
    );

    let _subscription = service
        .subscribe(&id("agent-known"), EventCursor::Tail)
        .await
        .expect("known session");
    assert_eq!(commands.calls(), vec!["subscribe"]);
}

#[tokio::test]
async fn open_stream_never_checks_the_row() {
    let store = store_with(&[]).await;
    let commands = Arc::new(Recording::default());
    let service = ProductionSwarmService::with_commands(store, None, Arc::clone(&commands));

    async fn consume(_subscription: EventSubscription) {}
    consume(
        service
            .open_stream(&id("agent-not-created"))
            .await
            .expect("pre-subscribe registers a channel"),
    )
    .await;
    assert_eq!(
        commands.calls(),
        vec!["open_stream"],
        "pre-subscribe registers a channel and performs no existence check"
    );
}

#[derive(Default)]
struct ObserveCalls(AtomicUsize);

async fn observe_view(
    State(calls): State<Arc<ObserveCalls>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    calls.0.fetch_add(1, Ordering::SeqCst);
    let workspace = format!("/{id}/workspace");
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(workspace.as_bytes());
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-peri-sandbox-workspace",
        HeaderValue::from_str(&encoded).expect("workspace header"),
    );
    (
        StatusCode::OK,
        headers,
        Json(json!({
            "sandbox_id": id,
            "state": "ready",
            "has_started": true,
            "mcp_url": null,
        })),
    )
}

async fn start_bridge() -> (SandboxClient, Arc<ObserveCalls>) {
    let calls = Arc::new(ObserveCalls::default());
    let router = Router::new()
        .route("/v1/sandboxes/{id}", get(observe_view))
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = SandboxClient::new(SandboxClientConfig {
        base_url: format!("http://{addr}").parse().unwrap(),
        token: None,
    });
    (client, calls)
}

#[tokio::test]
async fn retrieve_probes_the_sandbox_and_list_keeps_the_persisted_projection() {
    let store = store_with(&["agent-hosted"]).await;
    let (client, calls) = start_bridge().await;
    let sandbox_id = peri_sandbox_protocol::derive_sandbox_id("env_test");
    let commands = Arc::new(Recording {
        sandbox: Some(SandboxView {
            logical_env_id: "env_test".to_owned(),
            sandbox_id: Some(sandbox_id.clone()),
            run_id: None,
            state: None,
            workspace_path: Some(format!("/{sandbox_id}/workspace")),
        }),
        ..Recording::default()
    });
    let service = ProductionSwarmService::with_commands(store, Some(client), commands);

    let view = service
        .retrieve_session(&id("agent-hosted"))
        .await
        .expect("retrieve");
    assert_eq!(
        view.sandbox.as_ref().and_then(|sandbox| sandbox.state),
        Some(SandboxState::Ready),
        "retrieve refreshes the live sandbox state"
    );
    assert_eq!(calls.0.load(Ordering::SeqCst), 1);

    let page = service.list_sessions(window(10)).await.expect("list");
    assert_eq!(page.data.len(), 1);
    assert!(
        page.data[0].sandbox.is_none(),
        "list projects only the persisted binding and never invents a live state"
    );
    assert_eq!(
        calls.0.load(Ordering::SeqCst),
        1,
        "list must not probe the sandbox bridge"
    );
}
