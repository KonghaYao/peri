//! Mini idle retirement with real background work.
//!
//! A subagent runs in the host's task manager after the parent turn ends. The
//! prompt reply only carries a snapshot (`pendingTasks`) at turn exit; once the
//! subagent finishes, retirement must ask the host again instead of trusting
//! that snapshot. The case uses a real in-process ACP host and a model stub
//! that delegates one fork; the parent turn is cancelled before the host's
//! bounded wait, so its reply still reports the running child, and the child
//! finishes later without another swarm turn.
//!
//! ```sh
//! ulimit -n 4096
//! ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_background_idle
//! ```

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use peri_swarm::actor::service::{
    ActorServiceConfig, LocalOptions, LocalSessionDirectory, SessionFactory,
};
use peri_swarm::domain::{EnvironmentKind, InputKind, InputMode, InputSubmission, LogicalId};
use peri_swarm::service::{CreateSessionCommand, SessionCommands};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::state_store_support::{is_background_helper, message_content_text, settings_json};

const IDLE: Duration = Duration::from_secs(1);
/// Long enough that the parent turn always finishes first.
const CHILD_DELAY: Duration = Duration::from_secs(4);

// ── model stub ──────────────────────────────────────────────────────────────

#[derive(Default)]
struct DelegatingStub {
    calls: AtomicUsize,
    child_calls: AtomicUsize,
    child_finished: AtomicBool,
    child_started_notify: Notify,
    child_done: Notify,
}

impl DelegatingStub {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn child_calls(&self) -> usize {
        self.child_calls.load(Ordering::SeqCst)
    }

    fn child_finished(&self) -> bool {
        self.child_finished.load(Ordering::SeqCst)
    }

    async fn wait_child_started(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let notified = self.child_started_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.child_calls() > 0 {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the background subagent never started"
            );
            let _ = tokio::time::timeout(Duration::from_millis(50), notified).await;
        }
    }

    async fn wait_child_finished(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let notified = self.child_done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.child_finished() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the background subagent never finished"
            );
            let _ = tokio::time::timeout(Duration::from_millis(50), notified).await;
        }
    }
}

fn sse_frames(frames: &[Value]) -> Response {
    let mut sse = String::new();
    for frame in frames {
        sse.push_str("data: ");
        sse.push_str(&frame.to_string());
        sse.push_str("\n\n");
    }
    sse.push_str("data: [DONE]\n\n");
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        sse,
    )
        .into_response()
}

fn text_frames(text: &str) -> Response {
    sse_frames(&[
        json!({
            "id": "chatcmpl-background-stub",
            "object": "chat.completion.chunk",
            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": text } }],
        }),
        json!({
            "id": "chatcmpl-background-stub",
            "object": "chat.completion.chunk",
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
        }),
    ])
}

async fn stub_chat(
    axum::extract::State(stub): axum::extract::State<Arc<DelegatingStub>>,
    body: Bytes,
) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    stub.calls.fetch_add(1, Ordering::SeqCst);
    if is_background_helper(&request) {
        return text_frames("helper");
    }
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let is_child = messages.iter().any(|message| {
        message["role"] == json!("user")
            && message_content_text(&message["content"]).contains("<fork_directive>")
    });
    if is_child {
        stub.child_calls.fetch_add(1, Ordering::SeqCst);
        stub.child_started_notify.notify_waiters();
        tokio::time::sleep(CHILD_DELAY).await;
        stub.child_finished.store(true, Ordering::SeqCst);
        stub.child_done.notify_waiters();
        return text_frames("child finished");
    }
    if messages
        .iter()
        .any(|message| message["role"] == json!("tool"))
    {
        return text_frames("parent finished");
    }
    // First parent call: always background, so the parent turn ends while the
    // child is still running.
    sse_frames(&[
        json!({
            "id": "chatcmpl-background-stub",
            "object": "chat.completion.chunk",
            "choices": [{
                "index": 0,
                "delta": {"tool_calls": [{
                    "index": 0,
                    "id": "call_agent",
                    "type": "function",
                    "function": {
                        "name": "Agent",
                        "arguments": "{\"fork\":true,\"prompt\":\"child work\"}",
                    },
                }]},
            }],
        }),
        json!({
            "id": "chatcmpl-background-stub",
            "object": "chat.completion.chunk",
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }],
        }),
    ])
}

async fn start_stub() -> (String, Arc<DelegatingStub>) {
    let stub = Arc::new(DelegatingStub::default());
    let router = Router::new()
        .fallback(any(stub_chat))
        .with_state(Arc::clone(&stub));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stub");
    let addr = listener.local_addr().expect("stub addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}/v1"), stub)
}

// ── harness ─────────────────────────────────────────────────────────────────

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

struct BackgroundHarness {
    directory: Arc<LocalSessionDirectory>,
    stub: Arc<DelegatingStub>,
    shutdown: CancellationToken,
    idle_task: tokio::task::JoinHandle<()>,
    workspace: tempfile::TempDir,
}

async fn harness() -> BackgroundHarness {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let session_store = workspace.path().join("threads.db");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let factory = SessionFactory::per_activation(
        Arc::clone(&store),
        ActorServiceConfig {
            settings_json: Some(settings_json(&base_url)),
            session_store_path: Some(session_store),
            channel_capacity: 64,
            ..ActorServiceConfig::cluster_closed()
        },
        None,
    );
    let directory = LocalSessionDirectory::with_idle(
        factory,
        Arc::clone(&store),
        LocalOptions {
            idle_after: Some(IDLE),
            idle_retry: Duration::from_millis(100),
            retire_grace: Duration::from_secs(5),
            ..LocalOptions::default()
        },
    );
    let shutdown = CancellationToken::new();
    let idle_task = {
        let directory = Arc::clone(&directory);
        let token = shutdown.clone();
        tokio::spawn(async move {
            directory
                .run_idle_sessions(token)
                .await
                .expect("idle scheduler");
        })
    };
    BackgroundHarness {
        directory,
        stub,
        shutdown,
        idle_task,
        workspace,
    }
}

impl BackgroundHarness {
    async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.idle_task.await;
        self.directory
            .shutdown_all_and_settle(Duration::from_secs(5))
            .await;
    }
}

fn create_command(id: &LogicalId, cwd: &std::path::Path, input: &str) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: id.clone(),
        cwd: cwd.to_path_buf(),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: Some(input.to_owned()),
        initial_input_id: None,
        saved_agent: None,
        environment: EnvironmentKind::None,
        environment_id: None,
        vault_ids: peri_swarm::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

fn control_input(id: &str, text: &str) -> InputSubmission {
    InputSubmission {
        input_id: id.to_owned(),
        kind: InputKind::Control,
        mode: InputMode::Turn,
        text: Some(text.to_owned()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

fn logical_id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

async fn wait_retired(directory: &LocalSessionDirectory) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let stats = directory.stats();
        if stats.entries == 0 && stats.live == 0 {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the finished background task kept the generation alive: {stats:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// A real background subagent outlives the cancelled parent turn. Once it
/// finishes, the idle timer must retire the generation without any new input.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_subagent_lets_the_idle_session_retire() {
    let harness = harness().await;
    let id = logical_id("agent-background-idle");
    let cwd = harness.workspace.path().to_path_buf();
    let create = {
        let directory = Arc::clone(&harness.directory);
        let command = create_command(&id, &cwd, "delegate the work");
        tokio::spawn(async move { directory.create_session(command).await })
    };
    harness.stub.wait_child_started().await;

    // The turn cannot wait out the whole child; cancelling it leaves the reply
    // with the child still unsettled (the fork is independent and survives).
    harness
        .directory
        .accept_input(&id, control_input("cancel-1", "cancel"))
        .await
        .expect("the running turn is cancelled");
    let _ = create.await.expect("create join");
    assert!(harness.stub.calls() >= 1, "the model was asked to delegate");
    assert!(harness.stub.child_calls() >= 1, "the fork actually ran");
    assert!(
        !harness.stub.child_finished(),
        "the independent child survived the parent cancel"
    );
    assert_eq!(
        harness.directory.stats().entries,
        1,
        "the session stays live while the child runs"
    );

    // No further input. The child finishes in the host; the idle probe finds no
    // unsettled task and the generation retires.
    harness.stub.wait_child_finished().await;
    wait_retired(&harness.directory).await;
    assert_eq!(harness.directory.stats().generations, 1);

    harness.stop().await;
}
