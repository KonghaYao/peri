// Observation-loop coverage for the two SEP-2663 additions. The pure-function
// tests next to `task_notifications`/`task_input` prove classification and
// upload semantics; these fixtures run the real loop over an in-process peer so
// the `select!` wiring, settlement and "never fabricate an answer" rules are
// exercised end to end.

use std::sync::atomic::AtomicBool;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::interaction::ElicitationDecision;
use peri_acp_types::interaction::InteractionContext;
use peri_acp_types::interaction::InteractionResponse;
use peri_acp_types::interaction::TrustedInteractionOwner;
use peri_acp_types::interaction::UserInteractionBroker;
use rmcp::model::ElicitRequest;
use rmcp::model::ElicitRequestParams;
use rmcp::model::ElicitationSchema;
use rmcp::model::ErrorData;
use rmcp::model::InputRequest;
use rmcp::model::InputRequests;
use rmcp::model::SubscriptionFilter;
use rmcp::model::UpdateTaskParams;
use rmcp::service::SubscriptionContext;
use rmcp::ClientLifecycleMode;
use rmcp::ServiceExt;
use tokio_util::sync::CancellationToken;

use crate::mcp::client::mcpp_client_info_for_profile;
use crate::mcp::client::ClientStatus;
use crate::mcp::client::McpClientHandle;
use crate::mcp::client::OAuthStatus;
use crate::mcp::client::PeriClientHandler;
use crate::mcp::client::InteractionRoute;
use crate::mcp::client::ManagedTaskSubscription;
use crate::mcp::client::TaskInteraction;

const FLOW_TASK_ID: &str = "flow-1";
const FLOW_POLL_MS: u64 = 250;
const FLOW_SLOW_POLL_MS: u64 = 30_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlowMode {
    /// Working until the notification stream pushes the terminal snapshot.
    TerminalNotification,
    /// `input_required` until answered, then Working and finally Completed.
    InputRequired,
}

struct FlowServer {
    mode: FlowMode,
    accept_listen: bool,
    state: Arc<FlowState>,
}

#[derive(Default)]
struct FlowState {
    updates: Mutex<Vec<UpdateTaskParams>>,
    polls: AtomicUsize,
    answered: AtomicBool,
    completed: AtomicBool,
    resumed_polls: AtomicUsize,
    listen_requests: AtomicUsize,
}

impl FlowServer {
    fn new(mode: FlowMode, accept_listen: bool) -> Self {
        Self {
            mode,
            accept_listen,
            state: Arc::new(FlowState::default()),
        }
    }

    fn snapshot(&self, status: TaskStatus, payload: TaskPayload) -> DetailedTask {
        let poll_interval_ms = match self.mode {
            FlowMode::TerminalNotification => FLOW_SLOW_POLL_MS,
            FlowMode::InputRequired => FLOW_POLL_MS,
        };
        DetailedTask::new(
            Task::new(
                FLOW_TASK_ID,
                status,
                "2026-11-01T00:00:00Z",
                "2026-11-01T00:00:01Z",
            )
            .with_poll_interval_ms(poll_interval_ms),
            payload,
        )
    }

    fn completed(&self) -> DetailedTask {
        self.snapshot(
            TaskStatus::Completed,
            TaskPayload::Completed {
                result: serde_json::Map::new(),
            },
        )
    }

    fn input_required(&self) -> DetailedTask {
        let mut requests = InputRequests::new();
        requests.insert(
            "confirm".to_owned(),
            InputRequest::Elicitation(ElicitRequest::new(
                ElicitRequestParams::FormElicitationParams {
                    meta: None,
                    message: "confirm?".to_owned(),
                    requested_schema: ElicitationSchema::builder()
                        .required_bool("approve")
                        .build()
                        .expect("schema"),
                },
            )),
        );
        self.snapshot(
            TaskStatus::InputRequired,
            TaskPayload::InputRequired {
                input_requests: requests,
            },
        )
    }
}

impl ServerHandler for FlowServer {
    fn get_info(&self) -> ServerConfig {
        let mut config = ServerConfig::default();
        config.capabilities = ServerCapabilities::builder().enable_tasks().build();
        config
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        // `None` is the SDK's "subscriptions/listen unimplemented" answer; the
        // client must then poll only.
        if !self.accept_listen {
            return None;
        }
        let mut builder = SubscriptionFilter::builder();
        if let Some(ids) = requested.task_ids.as_ref() {
            builder = builder.task_ids(ids.iter().cloned());
        }
        Some(builder.build())
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        self.state.listen_requests.fetch_add(1, Ordering::SeqCst);
        if self.mode == FlowMode::TerminalNotification {
            // Terminal state is final: publish the whole snapshot once.
            self.state.completed.store(true, Ordering::SeqCst);
            let _ = context.sink().notify_task_status(self.completed()).await;
        }
        context.cancelled().await;
        Ok(())
    }

    async fn get_task(
        &self,
        _: GetTaskParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        self.state.polls.fetch_add(1, Ordering::SeqCst);
        let detail = match self.mode {
            FlowMode::TerminalNotification => {
                if self.state.completed.load(Ordering::SeqCst) {
                    self.completed()
                } else {
                    self.snapshot(TaskStatus::Working, TaskPayload::Working)
                }
            }
            FlowMode::InputRequired => {
                if self.state.completed.load(Ordering::SeqCst) {
                    self.completed()
                } else if !self.state.answered.load(Ordering::SeqCst) {
                    self.input_required()
                } else if self.state.resumed_polls.fetch_add(1, Ordering::SeqCst) == 0 {
                    self.snapshot(TaskStatus::Working, TaskPayload::Working)
                } else {
                    self.state.completed.store(true, Ordering::SeqCst);
                    self.completed()
                }
            }
        };
        Ok(GetTaskResult::new(detail))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        if self.mode != FlowMode::InputRequired {
            return Err(ErrorData::invalid_params("no pending input requests", None));
        }
        self.state.updates.lock().push(request);
        self.state.answered.store(true, Ordering::SeqCst);
        Ok(())
    }
}

/// Accepts every elicitation; counts how often the user was asked.
struct PromptBroker {
    prompts: AtomicUsize,
}

#[async_trait]
impl UserInteractionBroker for PromptBroker {
    async fn request(
        &self,
        _owner: TrustedInteractionOwner,
        context: InteractionContext,
    ) -> InteractionResponse {
        assert!(matches!(context, InteractionContext::Elicitation { .. }));
        self.prompts.fetch_add(1, Ordering::SeqCst);
        InteractionResponse::Elicitation(ElicitationDecision::Accept {
            content: serde_json::json!({ "approve": true }),
        })
    }
}

fn interaction(broker: Arc<PromptBroker>) -> TaskInteraction {
    TaskInteraction::from_route(&InteractionRoute {
        server: "flow".to_owned(),
        tool: "tool".to_owned(),
        owner: TrustedInteractionOwner::host("peri/test", 1),
        broker: broker as Arc<dyn UserInteractionBroker>,
        cancellation: CancellationToken::new(),
    })
}

struct FlowFixture {
    wire: FlowWire,
    pool: Arc<McpClientPool>,
    owner: McpTaskOwner,
    manager: Arc<dyn TaskManager>,
    state: Arc<FlowState>,
}

/// `subscriptions/listen` only exists at 2026-07-28; the generic `Wire` fixture
/// negotiates the legacy lifecycle, which is the wrong subject here.
struct FlowWire {
    client: rmcp::service::RunningService<rmcp::service::RoleClient, PeriClientHandler>,
    server: tokio::task::JoinHandle<()>,
}

async fn connect_modern(handler: impl ServerHandler) -> FlowWire {
    let (client_io, server_io) = tokio::io::duplex(8192);
    let server = tokio::spawn(async move {
        handler
            .serve(tokio::io::split(server_io))
            .await
            .expect("serve fixture")
            .waiting()
            .await
            .expect("fixture clean close");
    });
    let client = rmcp::serve_client_with_lifecycle(
        PeriClientHandler::new(
            mcpp_client_info_for_profile(&crate::mcp::apps::McpCapabilityProfile::disabled()),
            None,
        ),
        tokio::io::split(client_io),
        ClientLifecycleMode::Auto {
            preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
            legacy_version: None,
        },
    )
    .await
    .expect("MCP handshake");
    FlowWire { client, server }
}

impl FlowWire {
    /// The task registration resolves its owner identity through the client
    /// handle, so the pool needs one even though this fixture never refreshes
    /// the peer through it.
    fn install(&self, pool: &McpClientPool, name: &str) {
        let handle = Arc::new(McpClientHandle {
            call_gate: Default::default(),
            name: name.to_owned(),
            version: None,
            connected_at: None,
            cache_version: None,
            protocol_version: None,
            peer: Some(self.client.peer().clone()),
            tools: Vec::new(),
            resources: Vec::new(),
            status: ClientStatus::Connected,
            oauth_status: OAuthStatus::None,
            source: None,
            url: None,
            skills_capable: false,
        });
        pool.advance_handle_generation(&handle);
        pool.clients.write().insert(name.to_owned(), handle);
    }

    async fn close(mut self) {
        self.client
            .close_with_timeout(Duration::from_secs(1))
            .await
            .expect("client close");
        tokio::time::timeout(Duration::from_secs(1), self.server)
            .await
            .expect("server close deadline")
            .expect("server join");
    }
}

async fn flow_fixture(server: FlowServer, interaction: Option<TaskInteraction>) -> FlowFixture {
    let state = Arc::clone(&server.state);
    let wire = connect_modern(server).await;
    let (owner, spawner) = McpTaskOwner::new();
    let pool = Arc::new(McpClientPool::new_pending_with_spawner(spawner));
    wire.install(&pool, "flow");
    let queue = Arc::new(MessageQueue::new());
    pool.register_inbox("session", SessionInbox::new(Arc::clone(&queue)).handle());
    let manager: Arc<dyn TaskManager> =
        Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
    pool.bind_session_task_manager("session", &manager);
    let ticket = pool
        .register_external_task(
            "session",
            Some("session"),
            None,
            "flow",
            FLOW_TASK_ID,
            BgTaskKind::Mcp,
            "flow task",
            false,
            "2026-11-01T00:00:00Z",
        )
        .expect("external task registration");
    pool.spawn_managed_task_subscription(ManagedTaskSubscription {
        server: "flow".into(),
        session_id: "session".into(),
        raw_task_id: FLOW_TASK_ID.into(),
        ticket,
        owner_scoped: false,
        is_workspace_shell: false,
        initial_peer: wire.client.peer().clone(),
        interaction,
    })
    .expect("subscription admission");
    FlowFixture {
        wire,
        pool,
        owner,
        manager,
        state,
    }
}

async fn wait_until(mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if predicate() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn shutdown(fixture: FlowFixture) {
    let FlowFixture {
        wire,
        pool,
        mut owner,
        ..
    } = fixture;
    pool.clients.write().clear();
    wire.close().await;
    drop(pool);
    owner.begin_shutdown();
    let _ = owner.shutdown().await;
}

/// A terminal `notifications/tasks` snapshot settles the task without waiting
/// for the next poll (the fixture suggests a 30s interval).
#[tokio::test]
async fn terminal_notification_settles_before_next_poll() {
    let fixture = flow_fixture(FlowServer::new(FlowMode::TerminalNotification, true), None).await;
    let settled = wait_until(|| !fixture.manager.has_unsettled_external()).await;
    assert!(
        settled,
        "the terminal notification must settle the task before the 30s poll deadline \
         (polls={}, listens={}, completed={})",
        fixture.state.polls.load(Ordering::SeqCst),
        fixture.state.listen_requests.load(Ordering::SeqCst),
        fixture.state.completed.load(Ordering::SeqCst),
    );
    let polls = fixture.state.polls.load(Ordering::SeqCst);
    assert_eq!(
        fixture.state.listen_requests.load(Ordering::SeqCst),
        1,
        "exactly one per-task notification stream is opened"
    );
    assert!(
        polls <= 2,
        "the terminal snapshot must not trigger another tasks/get: {polls} polls"
    );
    shutdown(fixture).await;
}

/// `input_required` reuses the elicitation surface, uploads the answers through
/// `tasks/update`, resumes and settles on the later terminal observation.
#[tokio::test]
async fn input_required_prompts_updates_and_settles() {
    let server = FlowServer::new(FlowMode::InputRequired, false);
    let state = Arc::clone(&server.state);
    let broker = Arc::new(PromptBroker {
        prompts: AtomicUsize::new(0),
    });
    let fixture = flow_fixture(server, Some(interaction(Arc::clone(&broker)))).await;
    assert!(
        wait_until(|| !fixture.manager.has_unsettled_external()).await,
        "an answered input_required task must resume and settle"
    );
    assert_eq!(
        broker.prompts.load(Ordering::SeqCst),
        1,
        "each outstanding key is prompted exactly once"
    );
    let (update_count, updated_task, response) = {
        let updates = state.updates.lock();
        (
            updates.len(),
            updates.first().map(|update| update.task_id.clone()),
            updates
                .first()
                .and_then(|update| update.input_responses.get("confirm").cloned()),
        )
    };
    assert_eq!(update_count, 1, "one tasks/update carries the answers");
    assert_eq!(updated_task.as_deref(), Some(FLOW_TASK_ID));
    assert_eq!(
        response,
        Some(serde_json::json!({
            "action": "accept",
            "content": { "approve": true },
        }))
    );
    shutdown(fixture).await;
}

/// Recovery-adopted tasks have no interaction owner: the loop reports once and
/// keeps polling instead of fabricating an answer.
#[tokio::test]
async fn input_required_without_interaction_never_answers() {
    let server = FlowServer::new(FlowMode::InputRequired, false);
    let state = Arc::clone(&server.state);
    let fixture = flow_fixture(server, None).await;
    assert!(
        wait_until(|| state.polls.load(Ordering::SeqCst) >= 2).await,
        "the loop must keep polling an unanswered input_required task"
    );
    tokio::time::sleep(Duration::from_millis(FLOW_POLL_MS)).await;
    assert!(
        state.updates.lock().is_empty(),
        "an observer without interaction ownership must not send tasks/update"
    );
    assert!(
        fixture.manager.has_unsettled_external(),
        "input_required is never a terminal settlement"
    );
    shutdown(fixture).await;
}

