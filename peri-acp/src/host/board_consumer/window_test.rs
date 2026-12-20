//! Window wake-ownership consumer tests: a same-session observer window must
//! stay quiet (no wake poll/claim/delivery/model turn) while refreshing its UI,
//! and take over with a full baseline only after the owner releases or crashes.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport, McpResourceSubscription};
use peri_acp_types::session::{MessageQueue, SessionInbox};
use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult, Usage};
use peri_mcp_board::{BoardInstanceInput, BoardWake, WakeRole, WindowIdentity};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::BoardTaskConsumer;
use crate::host::interaction_router::SessionInteractionRouter;
use crate::transport::types::{AcpError, IncomingMessage, RequestId};
use crate::transport::AcpTransport;

fn delivery(id: &str, actor: &str, task: &str, text: &str) -> Value {
    json!({"id": id, "actor": actor, "taskId": task, "text": text})
}

fn empty_page() -> Value {
    json!({"active": false, "tasks": [], "deliveries": [], "leases": []})
}

#[derive(Default)]
struct Backend {
    /// `(window, tool, args)` in call order; subscription is logged as `subscribe`.
    calls: Mutex<Vec<(String, String, Value)>>,
    page: Mutex<Value>,
    grants: Mutex<HashMap<String, Value>>,
}

impl Backend {
    fn with_page(page: Value) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            page: Mutex::new(page),
            grants: Mutex::new(HashMap::new()),
        })
    }

    fn record(&self, window: &str, tool: &str, args: Value) {
        self.calls
            .lock()
            .push((window.to_owned(), tool.to_owned(), args));
    }

    fn calls_of(&self, window: &str, tool: &str) -> Vec<Value> {
        self.calls
            .lock()
            .iter()
            .filter(|(name, key, _)| name == window && key == tool)
            .map(|(_, _, args)| args.clone())
            .collect()
    }

    fn count(&self, window: &str, tool: &str) -> usize {
        self.calls_of(window, tool).len()
    }

    fn window_calls(&self, window: &str) -> Vec<(String, Value)> {
        self.calls
            .lock()
            .iter()
            .filter(|(name, _, _)| name == window)
            .map(|(_, key, args)| (key.clone(), args.clone()))
            .collect()
    }
}

struct Wire {
    window: String,
    backend: Arc<Backend>,
    updates: Mutex<Option<tokio::sync::mpsc::Sender<String>>>,
}

impl Wire {
    fn signal(&self) {
        if let Some(tx) = self.updates.lock().as_ref() {
            let _ = tx.try_send("board://changes".to_owned());
        }
    }

    /// Drop the subscription sender: the consumer observes stream closure.
    fn disconnect(&self) {
        *self.updates.lock() = None;
    }
}

#[async_trait]
impl McpPoolPort for Wire {
    fn snapshot(&self) -> Value {
        json!({})
    }

    async fn shutdown(&self) -> McpPoolShutdownReport {
        McpPoolShutdownReport::Complete {
            settled_services: 0,
            failed_services: 0,
        }
    }

    async fn subscribe_instance_resource(
        &self,
        instance: &str,
        uri: &str,
    ) -> Result<McpResourceSubscription, String> {
        assert_eq!(instance, "board");
        assert_eq!(uri, "board://changes");
        self.backend.record(&self.window, "subscribe", json!({}));
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        *self.updates.lock() = Some(tx);
        Ok(McpResourceSubscription::new(rx, CancellationToken::new()))
    }

    async fn call_instance_tool(
        &self,
        instance: &str,
        tool: &str,
        args: Value,
        meta: Option<Value>,
    ) -> Result<String, String> {
        assert_eq!(instance, "board");
        assert_eq!(meta, Some(json!({"peri/boardConsumer": "secret"})));
        assert!(!args.to_string().contains("secret"));
        self.backend.record(&self.window, tool, args.clone());
        let result = match tool {
            "BoardClose" | "BoardResult" | "BoardRelease" => json!({}),
            "BoardPoll" => self.backend.page.lock().clone(),
            "BoardClaim" => {
                let task_id = args["taskId"].as_str().expect("task id").to_owned();
                let grant = self
                    .backend
                    .grants
                    .lock()
                    .get(&task_id)
                    .cloned()
                    .expect("missing grant fixture");
                let epoch = grant["epoch"].as_u64().expect("epoch");
                {
                    let mut page = self.backend.page.lock();
                    if let Some(tasks) = page["tasks"].as_array_mut() {
                        tasks.retain(|task| task["id"] != task_id);
                    }
                    if !page["leases"]
                        .as_array()
                        .is_some_and(|leases| leases.iter().any(|lease| lease["taskId"] == task_id))
                    {
                        page["leases"]
                            .as_array_mut()
                            .expect("leases array")
                            .push(json!({"taskId": task_id, "epoch": epoch}));
                    }
                }
                grant
            }
            "BoardRenew" => {
                json!({
                    "taskId": args["taskId"],
                    "epoch": args["epoch"],
                    "active": true,
                    "until": 0,
                })
            }
            "BoardDeliveryAck" => {
                let id = args["id"].as_str().expect("delivery id");
                if let Some(deliveries) = self.backend.page.lock()["deliveries"].as_array_mut() {
                    deliveries.retain(|item| item["id"] != id);
                }
                json!({})
            }
            other => return Err(format!("unexpected tool {other}")),
        };
        Ok(result.to_string())
    }
}

struct Model {
    params: Mutex<Vec<AgentRunParams>>,
    answer: Value,
    wait: AtomicBool,
}

impl Model {
    fn new(answer: Value) -> Self {
        Self {
            params: Mutex::new(Vec::new()),
            answer,
            wait: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl AgentExecutor for Model {
    async fn execute(&self, params: AgentRunParams) -> AgentRunResult {
        self.params.lock().push(params);
        if self.wait.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        AgentRunResult::Ok {
            output: self.answer.clone(),
            usage: Usage { output_tokens: 1 },
            model: None,
            tool_count: None,
            token_count: None,
            phase: None,
            duration_ms: None,
        }
    }

    fn forget_run(&self, _run_id: &str) {}
}

struct WindowFixture {
    _temp: TempDir,
    root: PathBuf,
    storage: PathBuf,
    queue: Arc<MessageQueue>,
    mode: Arc<CoordinatorMode>,
}

impl WindowFixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let storage = temp.path().join("private");
        Self {
            _temp: temp,
            root,
            storage,
            queue: Arc::new(MessageQueue::new()),
            mode: Arc::new(CoordinatorMode::new(true)),
        }
    }

    fn input(&self, session: &str) -> BoardInstanceInput {
        BoardInstanceInput::with_storage(
            self.root.clone(),
            session.to_owned(),
            Some(self.storage.clone()),
        )
    }

    fn wire(&self, backend: Arc<Backend>, window: &str) -> Arc<Wire> {
        Arc::new(Wire {
            window: window.to_owned(),
            backend,
            updates: Mutex::new(None),
        })
    }

    async fn wake(&self, session: &str, window: &str) -> BoardWake {
        let input = self.input(session);
        BoardWake::prepare(&input, &WindowIdentity::new(window, 1)).await
    }

    async fn start(
        &self,
        wire: Arc<Wire>,
        model: Arc<Model>,
        wake: BoardWake,
        session: &str,
        ui: Weak<SessionInteractionRouter>,
    ) -> BoardTaskConsumer {
        BoardTaskConsumer::start_with_wake(
            wire,
            "secret".to_owned(),
            model,
            SessionInbox::new(Arc::clone(&self.queue)).handle(),
            Arc::clone(&self.mode),
            session.to_owned(),
            ui,
            wake,
        )
        .await
        .expect("start board consumer")
    }
}

#[derive(Default)]
struct RecordingTransport {
    notifications: Mutex<Vec<(String, Value)>>,
}

#[async_trait]
impl AcpTransport for RecordingTransport {
    async fn send_request(&self, _method: &str, _params: Value) -> Result<Value, AcpError> {
        Ok(Value::Null)
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<(), AcpError> {
        self.notifications.lock().push((method.to_owned(), params));
        Ok(())
    }

    async fn recv(&self) -> Option<IncomingMessage> {
        None
    }

    async fn send_response(
        &self,
        _id: RequestId,
        _result: Result<Value, AcpError>,
    ) -> Result<(), AcpError> {
        Ok(())
    }
}

fn recording_router(transport: &Arc<RecordingTransport>) -> Arc<SessionInteractionRouter> {
    let router = Arc::new(SessionInteractionRouter::new(
        "session",
        Arc::new(tokio::sync::Mutex::new(())),
    ));
    router
        .register_connection("conn-1", Arc::clone(transport) as Arc<dyn AcpTransport>)
        .expect("register connection");
    router
}

async fn eventually(condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Board consumer did not reach expected state");
}

async fn stop_and_release(consumer: BoardTaskConsumer, wake: &BoardWake) {
    consumer.stop().await;
    wake.release();
    drop(consumer);
}

#[tokio::test]
async fn observer_window_only_refreshes_ui_without_waking() {
    let fixture = WindowFixture::new();
    let backend = Backend::with_page(json!({
        "active": true,
        "tasks": [],
        "leases": [],
        "deliveries": [delivery("d1", "alice", "9", "why?")],
    }));
    let owner_wire = fixture.wire(Arc::clone(&backend), "owner-window");
    let observer_wire = fixture.wire(Arc::clone(&backend), "observer-window");
    let owner_model = Arc::new(Model::new(json!("owner answer")));
    let observer_model = Arc::new(Model::new(json!("observer answer")));

    let owner_wake = fixture.wake("session", "owner-window").await;
    assert_eq!(owner_wake.role(), WakeRole::Owner);
    let owner = fixture
        .start(
            owner_wire,
            Arc::clone(&owner_model),
            owner_wake.clone(),
            "session",
            Weak::new(),
        )
        .await;
    eventually(|| backend.count("owner-window", "BoardDeliveryAck") == 1).await;
    assert_eq!(owner_model.params.lock().len(), 1);
    assert!(!backend.calls_of("owner-window", "BoardPoll").is_empty());

    let transport = Arc::new(RecordingTransport::default());
    let router = recording_router(&transport);
    let observer_wake = fixture.wake("session", "observer-window").await;
    assert_eq!(observer_wake.role(), WakeRole::Observer);
    let observer = fixture
        .start(
            observer_wire.clone(),
            Arc::clone(&observer_model),
            observer_wake.clone(),
            "session",
            Arc::downgrade(&router),
        )
        .await;
    assert_eq!(observer.wake_role(), WakeRole::Observer);

    // The initial dirty tick refreshes this window's UI at least once; a
    // change signal must refresh it again without any wake poll.
    eventually(|| !transport.notifications.lock().is_empty()).await;
    transport.notifications.lock().clear();
    observer_wire.signal();
    eventually(|| {
        transport
            .notifications
            .lock()
            .iter()
            .any(|(method, params)| method == "board/changed" && params["sessionId"] == "session")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;

    let calls = backend.window_calls("observer-window");
    assert_eq!(
        calls.iter().filter(|(name, _)| name == "subscribe").count(),
        1,
        "observer subscribes once: {calls:?}"
    );
    for forbidden in [
        "BoardPoll",
        "BoardClaim",
        "BoardDeliveryAck",
        "BoardRenew",
        "BoardResult",
        "BoardRelease",
    ] {
        assert!(
            backend.calls_of("observer-window", forbidden).is_empty(),
            "observer must not call {forbidden}: {calls:?}"
        );
    }
    assert_eq!(observer_model.params.lock().len(), 0);
    assert_eq!(fixture.queue.len().await.unwrap(), 0);

    stop_and_release(observer, &observer_wake).await;
    stop_and_release(owner, &owner_wake).await;
    assert_eq!(backend.count("observer-window", "BoardClose"), 1);
}

#[tokio::test]
async fn owner_stop_releases_after_drain_and_successor_gets_pending_once() {
    let fixture = WindowFixture::new();
    let backend = Backend::with_page(json!({
        "active": true,
        "tasks": [],
        "leases": [],
        "deliveries": [delivery("d1", "alice", "9", "acked before takeover?")],
    }));
    let owner_wire = fixture.wire(Arc::clone(&backend), "owner-window");
    let observer_wire = fixture.wire(Arc::clone(&backend), "observer-window");
    let owner_model = Arc::new(Model::new(json!("owner answer")));
    let observer_model = Arc::new(Model::new(json!("observer answer")));

    let owner_wake = fixture.wake("session", "owner-window").await;
    let owner = fixture
        .start(
            owner_wire,
            Arc::clone(&owner_model),
            owner_wake.clone(),
            "session",
            Weak::new(),
        )
        .await;
    eventually(|| backend.count("owner-window", "BoardDeliveryAck") == 1).await;
    assert_eq!(
        backend.calls_of("owner-window", "BoardDeliveryAck")[0]["reply"],
        "owner answer"
    );
    assert_eq!(backend.page.lock()["deliveries"], json!([]));

    // A new pending delivery arrives after the owner's last poll.
    backend.page.lock()["deliveries"] = json!([delivery("d2", "bob", "10", "second?")]);
    let observer_wake = fixture.wake("session", "observer-window").await;
    assert_eq!(observer_wake.role(), WakeRole::Observer);
    let observer = fixture
        .start(
            observer_wire.clone(),
            Arc::clone(&observer_model),
            observer_wake.clone(),
            "session",
            Weak::new(),
        )
        .await;
    eventually(|| backend.count("observer-window", "subscribe") == 1).await;
    assert_eq!(observer.wake_role(), WakeRole::Observer);

    // Normal stop drains and closes the view; the caller releases the lease
    // only after stop completes, so the observer still cannot take over.
    owner.stop().await;
    assert_eq!(backend.count("owner-window", "BoardClose"), 1);
    assert_eq!(observer.wake_role(), WakeRole::Observer);
    assert!(backend.calls_of("observer-window", "BoardPoll").is_empty());

    owner_wake.release();
    assert_eq!(owner_wake.role(), WakeRole::Observer);
    observer_wire.signal();
    eventually(|| backend.count("observer-window", "BoardDeliveryAck") == 1).await;
    assert_eq!(observer.wake_role(), WakeRole::Owner);
    let acks = backend.calls_of("observer-window", "BoardDeliveryAck");
    assert_eq!(acks.len(), 1);
    assert_eq!(acks[0]["id"], "d2");
    assert_eq!(acks[0]["reply"], "observer answer");
    assert_eq!(observer_model.params.lock().len(), 1);

    // The upgraded owner built a fresh baseline poll before delivering, and
    // the previously acknowledged d1 is never re-delivered.
    let calls = backend.window_calls("observer-window");
    let poll_at = calls
        .iter()
        .position(|(name, _)| name == "BoardPoll")
        .expect("baseline poll");
    let ack_at = calls
        .iter()
        .position(|(name, _)| name == "BoardDeliveryAck")
        .expect("delivery ack");
    assert!(
        poll_at < ack_at,
        "baseline poll must precede ack: {calls:?}"
    );
    assert_eq!(observer_model.params.lock().len(), 1);

    // Further signals must not duplicate the settled delivery.
    observer_wire.signal();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(backend.count("observer-window", "BoardDeliveryAck"), 1);
    assert_eq!(observer_model.params.lock().len(), 1);

    stop_and_release(observer, &observer_wake).await;
    drop(owner);
}

#[tokio::test(start_paused = true)]
async fn observer_rescan_tick_takes_over_without_signal() {
    let fixture = WindowFixture::new();
    let backend = Backend::with_page(empty_page());
    let owner_wake = fixture.wake("session", "owner-window").await;
    assert_eq!(owner_wake.role(), WakeRole::Owner);
    let observer_wire = fixture.wire(Arc::clone(&backend), "observer-window");
    let observer_model = Arc::new(Model::new(json!("rescan answer")));
    let observer_wake = fixture.wake("session", "observer-window").await;
    assert_eq!(observer_wake.role(), WakeRole::Observer);
    let observer = fixture
        .start(
            observer_wire,
            Arc::clone(&observer_model),
            observer_wake.clone(),
            "session",
            Weak::new(),
        )
        .await;

    // A full RESCAN period passes while the owner holds the lock: the
    // observer retries the lock but still performs no wake poll.
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::task::yield_now().await;
    assert_eq!(observer.wake_role(), WakeRole::Observer);
    assert!(backend.calls_of("observer-window", "BoardPoll").is_empty());

    // Release the owner without a board://changes signal; takeover must occur
    // on the next RESCAN tick (bounded by RESCAN + scheduling margin).
    backend.page.lock()["deliveries"] = json!([delivery("d3", "carol", "11", "pending?")]);
    owner_wake.release();
    tokio::time::advance(Duration::from_secs(5)).await;
    eventually(|| backend.count("observer-window", "BoardDeliveryAck") == 1).await;
    assert_eq!(observer.wake_role(), WakeRole::Owner);
    assert_eq!(
        backend.calls_of("observer-window", "BoardDeliveryAck")[0]["id"],
        "d3"
    );
    assert_eq!(observer_model.params.lock().len(), 1);
    stop_and_release(observer, &observer_wake).await;
}

#[tokio::test]
async fn reconnect_keeps_lease_and_observer_never_upgrades() {
    let fixture = WindowFixture::new();
    let backend = Backend::with_page(json!({
        "active": true,
        "tasks": [{"id": "7", "kind": "implementation", "actor": "contractor/7/1"}],
        "deliveries": [],
        "leases": [],
    }));
    backend.grants.lock().insert(
        "7".to_owned(),
        json!({
            "taskId": "7",
            "epoch": 3,
            "actor": "contractor/7/1",
            "employment": "contractor",
            "kind": "implementation",
            "prompt": "work",
            "leaseSeconds": 120,
        }),
    );
    let owner_wire = fixture.wire(Arc::clone(&backend), "owner-window");
    let observer_wire = fixture.wire(Arc::clone(&backend), "observer-window");
    let owner_model = Arc::new(Model::new(json!("done")));
    owner_model.wait.store(true, Ordering::SeqCst);
    let owner_wake = fixture.wake("session", "owner-window").await;
    let owner = fixture
        .start(
            owner_wire.clone(),
            Arc::clone(&owner_model),
            owner_wake.clone(),
            "session",
            Weak::new(),
        )
        .await;
    eventually(|| backend.count("owner-window", "BoardClaim") == 1).await;
    eventually(|| owner_model.params.lock().len() == 1).await;
    assert!(!backend.calls_of("owner-window", "BoardPoll").is_empty());

    let observer_wake = fixture.wake("session", "observer-window").await;
    let observer_model = Arc::new(Model::new(json!("idle")));
    let observer = fixture
        .start(
            observer_wire.clone(),
            Arc::clone(&observer_model),
            observer_wake.clone(),
            "session",
            Weak::new(),
        )
        .await;
    eventually(|| backend.count("observer-window", "subscribe") == 1).await;
    assert_eq!(observer.wake_role(), WakeRole::Observer);

    // The owner loses its subscription; Reconnect::Keep retains the live lease
    // and rebuilds the baseline without restarting the in-flight claim.
    owner_wire.disconnect();
    eventually(|| backend.count("owner-window", "subscribe") == 2).await;
    eventually(|| backend.calls_of("owner-window", "BoardPoll").len() >= 2).await;
    assert_eq!(owner_model.params.lock().len(), 1);
    assert_eq!(backend.count("owner-window", "BoardClaim"), 1);
    assert_eq!(owner.wake_role(), WakeRole::Owner);
    assert_eq!(observer.wake_role(), WakeRole::Observer);
    assert!(backend.calls_of("observer-window", "BoardPoll").is_empty());
    let observer_calls = backend.window_calls("observer-window");
    assert!(
        observer_calls.iter().all(|(name, _)| name == "subscribe"),
        "observer stays quiet across owner reconnect: {observer_calls:?}"
    );

    // An observer stream loss re-subscribes without polling or taking over.
    observer_wire.disconnect();
    eventually(|| backend.count("observer-window", "subscribe") == 2).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(observer.wake_role(), WakeRole::Observer);
    assert!(backend.calls_of("observer-window", "BoardPoll").is_empty());
    let observer_calls = backend.window_calls("observer-window");
    assert_eq!(observer_calls.len(), 2, "{observer_calls:?}");
    assert!(
        observer_calls.iter().all(|(name, _)| name == "subscribe"),
        "observer reconnect stays quiet: {observer_calls:?}"
    );

    stop_and_release(observer, &observer_wake).await;

    // Owner shutdown drains the in-flight claim and settles it (blocked) before
    // the caller releases the lease.
    owner.stop().await;
    assert_eq!(backend.count("owner-window", "BoardClose"), 1);
    let results = backend.calls_of("owner-window", "BoardResult");
    assert_eq!(
        results.len(),
        1,
        "{:?}",
        backend.window_calls("owner-window")
    );
    assert_eq!(results[0]["status"], "blocked");
    let probe = fixture.wake("session", "probe-after-stop").await;
    assert_eq!(
        probe.role(),
        WakeRole::Observer,
        "stop alone must not release the wake lock"
    );
    owner_wake.release();
    assert_eq!(probe.try_upgrade(), WakeRole::Owner);
    probe.release();
    drop(owner);
}

#[tokio::test]
async fn different_sessions_hold_independent_wake_ownership() {
    let fixture = WindowFixture::new();
    let backend = Backend::with_page(empty_page());
    let alpha_wire = fixture.wire(Arc::clone(&backend), "alpha-window");
    let beta_wire = fixture.wire(Arc::clone(&backend), "beta-window");
    let alpha_model = Arc::new(Model::new(json!("alpha")));
    let beta_model = Arc::new(Model::new(json!("beta")));
    let alpha_wake = fixture.wake("alpha", "alpha-window").await;
    let beta_wake = fixture.wake("beta", "beta-window").await;
    assert_eq!(alpha_wake.role(), WakeRole::Owner);
    assert_eq!(beta_wake.role(), WakeRole::Owner);
    let alpha = fixture
        .start(
            alpha_wire,
            Arc::clone(&alpha_model),
            alpha_wake.clone(),
            "alpha",
            Weak::new(),
        )
        .await;
    let beta = fixture
        .start(
            beta_wire,
            Arc::clone(&beta_model),
            beta_wake.clone(),
            "beta",
            Weak::new(),
        )
        .await;
    eventually(|| backend.count("alpha-window", "BoardPoll") >= 1).await;
    eventually(|| backend.count("beta-window", "BoardPoll") >= 1).await;
    assert_eq!(alpha.wake_role(), WakeRole::Owner);
    assert_eq!(beta.wake_role(), WakeRole::Owner);
    stop_and_release(alpha, &alpha_wake).await;
    stop_and_release(beta, &beta_wake).await;
}

#[tokio::test]
async fn degraded_lock_runs_full_wake_without_blocking_admission() {
    let fixture = WindowFixture::new();
    // Simulate an unusable lock directory (a regular file where the directory
    // must be): the wake lease degrades explicitly to LegacyWakeAll.
    fs::create_dir_all(&fixture.storage).unwrap();
    fs::write(fixture.storage.join("board-wake"), b"not a directory").unwrap();
    let backend = Backend::with_page(json!({
        "active": true,
        "tasks": [],
        "leases": [],
        "deliveries": [delivery("d4", "dave", "12", "fallback?")],
    }));
    let wire = fixture.wire(Arc::clone(&backend), "legacy-window");
    let model = Arc::new(Model::new(json!("legacy answer")));
    let wake = fixture.wake("session", "legacy-window").await;
    assert_eq!(wake.role(), WakeRole::LegacyWakeAll);
    assert!(wake.is_degraded());
    let consumer = fixture
        .start(wire, model.clone(), wake.clone(), "session", Weak::new())
        .await;
    assert_eq!(consumer.wake_role(), WakeRole::LegacyWakeAll);
    eventually(|| backend.count("legacy-window", "BoardPoll") >= 1).await;
    eventually(|| backend.count("legacy-window", "BoardDeliveryAck") == 1).await;
    assert_eq!(model.params.lock().len(), 1);
    stop_and_release(consumer, &wake).await;
    assert_eq!(backend.count("legacy-window", "BoardClose"), 1);
}
