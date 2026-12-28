//! S4 end-to-end: in-process ACP host + local OpenAI-compatible model stub.
//!
//! The test drives [`AcpSwarmService`] directly (no Rivet, no HTTP listener):
//! `session/new` with the reserved root session id → first turn → follow-up
//! turn → steering inside a running turn → cancel isolation → reconnect from
//! persisted history → item and ACP-history paging.
//!
//! The stub records every `/chat/completions` request and answers with a
//! deterministic SSE stream, so the assertions cover real host behavior while
//! the model itself stays a fake (`design §7.3`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use futures::StreamExt as _;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::time::timeout;

use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::domain::{
    ActorKey, ContentBlock, Disposition, EnvironmentKind, EnvironmentRef, ErrorCode, ErrorKind,
    EventCursor, InputKind, InputMode, InputSubmission, ItemKind, ItemOrder, ItemsWindow,
    LogicalId, OfficialEvent, SessionState, StreamEvent, TurnEvent, TurnsWindow,
};
use peri_swarm::service::{
    CreateSessionCommand, ProductionSwarmService, SessionCommands, SessionUpdateCommand,
    SubscriptionStream, UpdateField,
};
use peri_swarm::store::{
    MemorySwarmStore, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
};

/// One chunk of assistant output; the stub splits it in two SSE frames.
const TURN_PREFIX: &str = "stub-";

// ── model stub ──────────────────────────────────────────────────────────────

struct StubModel {
    calls: AtomicUsize,
    main_calls: AtomicUsize,
    delay_ms: AtomicU64,
    /// Pause between the first content frame and the rest of a turn's answer.
    chunk_gap_ms: AtomicU64,
    bodies: Mutex<Vec<Value>>,
}

impl StubModel {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            main_calls: AtomicUsize::new(0),
            delay_ms: AtomicU64::new(0),
            chunk_gap_ms: AtomicU64::new(0),
            bodies: Mutex::new(Vec::new()),
        }
    }

    /// Every `/chat/completions` request, including Peri's background helpers.
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Requests that belong to a turn (background prediction helpers excluded).
    fn main_calls(&self) -> usize {
        self.main_calls.load(Ordering::SeqCst)
    }

    /// Delay main-turn model responses only; background helpers answer immediately.
    fn set_delay(&self, millis: u64) {
        self.delay_ms.store(millis, Ordering::SeqCst);
    }

    /// Send the first content frame, then hold the stream open for `millis`.
    ///
    /// A test that resumes mid-turn needs a chunk that is *consumed* while the
    /// turn is still running; a whole-response delay only proves the request
    /// arrived.
    fn set_chunk_gap(&self, millis: u64) {
        self.chunk_gap_ms.store(millis, Ordering::SeqCst);
    }

    fn requests(&self) -> Vec<Value> {
        self.bodies.lock().clone()
    }

    /// Last user message text seen in any recorded request.
    fn delivered_user_texts(&self) -> Vec<String> {
        let bodies = self.bodies.lock();
        let mut texts = Vec::new();
        for body in bodies.iter() {
            let Some(messages) = body.get("messages").and_then(Value::as_array) else {
                continue;
            };
            for message in messages {
                if message.get("role").and_then(Value::as_str) == Some("user") {
                    let text = message
                        .get("content")
                        .map(message_content_text)
                        .unwrap_or_default();
                    if !text.is_empty() {
                        texts.push(text);
                    }
                }
            }
        }
        texts
    }
}

fn message_content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        other => other.to_string(),
    }
}

async fn start_stub() -> (String, Arc<StubModel>) {
    let stub = Arc::new(StubModel::new());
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

async fn stub_chat(State(stub): State<Arc<StubModel>>, body: Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    stub.calls.fetch_add(1, Ordering::SeqCst);
    if crate::state_store_support::is_background_helper(&request) {
        // Peri's prediction/title helper runs beside the turn; it must not
        // shift the deterministic turn text or the recorded request counts.
        // `set_delay` simulates main-turn model latency only: helpers answer
        // immediately so they cannot outlive the host shutdown budget.
        return sse_response(&[format!("{TURN_PREFIX}helper")], 0, "helper");
    }
    // Record the request before sleeping: `main_calls` is the in-flight
    // signal the steer assertions wait for, and it must flip while the model
    // is still "thinking" rather than after the answer was produced.
    let index = stub.main_calls.fetch_add(1, Ordering::SeqCst);
    stub.bodies.lock().push(request);
    let delay = stub.delay_ms.load(Ordering::SeqCst);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    let text = format!("{TURN_PREFIX}{index}");
    let gap = stub.chunk_gap_ms.load(Ordering::SeqCst);
    if gap > 0 {
        return streaming_sse_response(&text, index, &format!("main-{index}"), gap);
    }
    sse_response(&[text], index, &format!("main-{index}"))
}

fn sse_response(texts: &[String], index: usize, tag: &str) -> Response {
    let mut sse = String::new();
    for text in texts {
        for frame in sse_frames(text, index, tag) {
            sse.push_str(&frame);
        }
    }
    sse.push_str("data: [DONE]\n\n");
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        sse,
    )
        .into_response()
}

/// One text chunk's SSE frames, in the wire shape Peri's OpenAI client expects.
fn sse_frames(text: &str, index: usize, tag: &str) -> Vec<String> {
    let (head, tail) = text.split_at(text.len().min(5));
    let frames = [
        json!({
            "id": format!("chatcmpl-stub-{tag}-{index}"),
            "object": "chat.completion.chunk",
            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": head } }],
        }),
        json!({
            "id": format!("chatcmpl-stub-{tag}-{index}"),
            "object": "chat.completion.chunk",
            "choices": [{ "index": 0, "delta": { "content": tail } }],
        }),
        json!({
            "id": format!("chatcmpl-stub-{tag}-{index}"),
            "object": "chat.completion.chunk",
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
        }),
    ];
    frames
        .into_iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect()
}

/// First content frame now, the rest after `gap_ms`.
///
/// The pause sits between the two content frames, so the host ingests and
/// projects a chunk while the turn is still in flight.
fn streaming_sse_response(text: &str, index: usize, tag: &str, gap_ms: u64) -> Response {
    let mut frames = sse_frames(text, index, tag);
    frames.push("data: [DONE]\n\n".to_owned());
    let body = Body::from_stream(futures::stream::iter(frames.into_iter().enumerate()).then(
        move |(position, frame)| async move {
            if position == 1 {
                tokio::time::sleep(Duration::from_millis(gap_ms)).await;
            }
            Ok::<_, std::io::Error>(Bytes::from(frame))
        },
    ));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(body)
        .expect("streaming SSE response")
}

// ── harness ─────────────────────────────────────────────────────────────────

fn settings_json(base_url: &str) -> String {
    json!({
        "config": {
            "active_alias": "sonnet",
            "providers": [{
                "id": "local-stub",
                "type": "openai",
                "apiKey": "test-key-not-a-credential",
                "baseUrl": base_url,
            }],
            "profiles": {
                "sonnet": { "provider": "local-stub", "model": "stub-model" }
            }
        }
    })
    .to_string()
}

fn session_store_path(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("threads.db")
}

/// Keep the run hermetic: the ACP host enables Langfuse whenever the deployment
/// sees both keys, so an inherited developer environment would make
/// `shutdown()` depend on a real endpoint (and ship this test's traffic there).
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

fn user_input(id: &str, mode: InputMode, text: &str) -> InputSubmission {
    InputSubmission {
        input_id: id.to_owned(),
        kind: InputKind::User,
        mode,
        text: Some(text.to_owned()),
        attachments: Vec::<ContentBlock>::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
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

fn uuid(index: u64) -> String {
    format!("0192f0c5-0000-7000-8000-{:012}", index)
}

async fn next_event(receiver: &mut SubscriptionStream, within: Duration) -> Option<StreamEvent> {
    timeout(within, receiver.recv()).await.ok()?.ok()
}

#[derive(Default)]
struct TurnEvents {
    items: Vec<peri_swarm::domain::ItemView>,
    turns: Vec<TurnEvent>,
    terminal: Option<TurnEvent>,
}

async fn collect_until_terminal(receiver: &mut SubscriptionStream, within: Duration) -> TurnEvents {
    let mut events = TurnEvents::default();
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        let Some(event) = next_event(receiver, Duration::from_secs(5)).await else {
            continue;
        };
        match event {
            StreamEvent::Item(item) => events.items.push(item),
            // Live-only chunk: it has no `seq` and no row, so the item list
            // stays the persisted view of the turn.
            StreamEvent::Delta(_) => {}
            StreamEvent::Turn(turn) => {
                let terminal =
                    matches!(turn, TurnEvent::Completed { .. } | TurnEvent::Failed { .. });
                events.turns.push(turn.clone());
                if terminal {
                    events.terminal = Some(turn);
                    return events;
                }
            }
            StreamEvent::Gap { .. } => {}
            StreamEvent::Official(_) | StreamEvent::Raw(_) => {}
        }
    }
    events
}

async fn wait_for_main_calls(stub: &StubModel, at_least: usize, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        if stub.main_calls() >= at_least {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

fn completed_text(events: &TurnEvents) -> Vec<(String, String)> {
    events
        .items
        .iter()
        .filter(|item| item.kind == ItemKind::Message && item.payload["complete"] == true)
        .map(|item| {
            (
                item.item_id.clone(),
                item.payload["text"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

// ── tests ───────────────────────────────────────────────────────────────────

#[path = "actor_runtime/messaging.rs"]
mod messaging;

#[path = "swarm_p3_host_replacement_test.rs"]
mod swarm_p3_host_replacement_test;

// Mini's idle scheduler over the production keyed directory.
#[path = "swarm_p4_idle_test.rs"]
mod swarm_p4_idle;

// P5 S3: lifecycle counters and the runtime snapshot baseline.
#[path = "swarm_p5_stats_test.rs"]
mod swarm_p5_stats;

// ── interrupted create: the row is written before the Peri session ─────────

/// Poll `turns.list` until the host's terminal is visible.
///
/// `_peri/attempt` can answer before the terminal notification is ingested,
/// so the terminal is asynchronous from the caller's point of view.
async fn wait_turn(
    service: &AcpSwarmService,
    logical: &LogicalId,
    turn_id: &str,
    status: &str,
) -> peri_swarm::domain::OfficialTurn {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let turns = service
            .list_turns(
                logical,
                TurnsWindow {
                    order: ItemOrder::Desc,
                    after: None,
                    limit: 10,
                },
            )
            .await
            .expect("turns");
        if let Some(turn) = turns.data.iter().find(|turn| turn.id == turn_id) {
            if turn.status == status {
                return turn.clone();
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "turn {turn_id} did not reach {status}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn service_config(base_url: &str, tmp: &tempfile::TempDir) -> ActorServiceConfig {
    ActorServiceConfig {
        settings_json: Some(settings_json(base_url)),
        session_store_path: Some(session_store_path(tmp)),
        channel_capacity: 64,
        ..ActorServiceConfig::cluster_closed()
    }
}

fn create_command(
    logical: &LogicalId,
    cwd: &std::path::Path,
    initial_input: Option<&str>,
) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: logical.clone(),
        cwd: cwd.to_path_buf(),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: initial_input.map(str::to_owned),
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

/// A row a killed process left behind: identity persisted, no host ever live.
fn creating_row(logical: &LogicalId, cwd: &std::path::Path, root: &str) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: logical.as_str().to_owned(),
        root_session_id: root.to_owned(),
        actor_key: ActorKey::new(logical.clone()).storage_key(),
        cwd: cwd.to_string_lossy().into_owned(),
        state: SessionState::Creating,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: peri_swarm::domain::SessionAgentAttributes::default(),
        metadata: Default::default(),
        prompt_cache_options: None,
        environment: EnvironmentRef {
            kind: EnvironmentKind::None,
            id: Some(logical.as_str().to_owned()),
        },
        created_at: "2026-11-20T00:00:00.000000Z".to_owned(),
        last_activity_at: "2026-11-20T00:00:00.000000Z".to_owned(),
        last_item_seq: 0,
    }
}

async fn items_of(service: &AcpSwarmService, logical: &LogicalId) -> Vec<(u64, String)> {
    service
        .list_items(
            logical,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: ItemsWindow::MAX_LIMIT,
            },
        )
        .await
        .expect("items")
        .items
        .into_iter()
        .map(|item| (item.seq, item.item_id))
        .collect()
}

/// Wait until the turn terminal is persisted.
///
/// `create_session` with an initial input returns once the prompt reply is in;
/// the reader may still be appending the completion item and writing `idle`.
async fn wait_idle(service: &AcpSwarmService, logical: &LogicalId) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let state = service
            .get_session(logical)
            .await
            .expect("session view")
            .state;
        if state == SessionState::Idle {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session did not settle to idle: {state:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[path = "actor_runtime/delivery.rs"]
mod delivery;

#[path = "actor_runtime/creation.rs"]
mod creation;

#[path = "actor_runtime/settlement.rs"]
mod settlement;

#[path = "swarm_p3_acceptance_test.rs"]
mod swarm_p3_acceptance;

/// The actor `GET /events` sequence for `POST /sessions?stream=true`:
/// `open_stream` (no row yet) → `replay_after(Tail)` → `create_session` runs the
/// first turn. The tail replay must not read the session row: doing so answered
/// `503 unknown_agent` and the create response lost every first-turn event
/// (pre-existing since `05d93fe1e`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tail_subscription_before_the_row_keeps_the_first_turn() {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = tmp.path().to_path_buf();
    let service = AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()),
        service_config(&base_url, &tmp),
    );
    let logical = LogicalId::parse("agent-create-stream").expect("logical id");

    // No row exists yet: a tail subscription still gets an empty backlog.
    let backlog = service
        .replay_after(&logical, EventCursor::Tail)
        .await
        .expect("a tail replay must not require the session row");
    assert!(backlog.is_empty());
    // An explicit cursor still needs a known session.
    let error = service
        .replay_after(&logical, EventCursor::START)
        .await
        .expect_err("cursor replay requires the row");
    assert_eq!(error.code(), ErrorCode::UnknownAgent);

    // The actor endpoint registers the live receiver before replaying.
    let (_, mut live) = service
        .open_stream(&logical)
        .await
        .expect("pre-subscribe")
        .into_parts();
    let backlog = service
        .replay_after(&logical, EventCursor::Tail)
        .await
        .expect("tail replay after subscribing");
    assert!(backlog.is_empty());

    service
        .create_session(create_command(&logical, &cwd, Some("hello")))
        .await
        .expect("create session");
    let first = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(&first.terminal, Some(TurnEvent::Completed { .. })),
        "first turn terminal: {:?}",
        first.terminal
    );
    assert!(
        first
            .items
            .iter()
            .any(|item| item.payload["role"] == "user"),
        "the accepted input reached the stream: {:?}",
        first.items
    );
    assert_eq!(
        completed_text(&first)
            .first()
            .map(|(_, text)| text.as_str()),
        Some(format!("{TURN_PREFIX}0").as_str())
    );
    assert_eq!(stub.main_calls(), 1, "one model call for the first turn");
}

// ── official session resources on the real in-process host ─────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turns_update_and_delete_round_trip_through_the_actor_service() {
    clear_telemetry_env();
    let (base_url, _stub) = start_stub().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(MemorySwarmStore::new());
    let store_port: Arc<dyn SwarmStore> = Arc::clone(&store) as Arc<dyn SwarmStore>;
    let service = AcpSwarmService::new(store_port, service_config(&base_url, &tmp));
    let logical = LogicalId::parse("agent-resources").expect("logical id");
    let created = service
        .create_session(create_command(&logical, tmp.path(), None))
        .await
        .expect("create");
    assert!(created.created);
    let first_root = created.session.root_session_id.clone();

    service
        .submit_input(
            &logical,
            user_input(
                "0192f0c5-0000-7000-8000-0000000000a1",
                InputMode::Turn,
                "hello",
            ),
        )
        .await
        .expect("turn");

    // `_peri/attempt` may answer before the host's terminal notification, so
    // wait for the reader to close the turn instead of assuming the reply is
    // the terminal.
    let turn_id = "turn_input_0192f0c5-0000-7000-8000-0000000000a1";
    wait_turn(&service, &logical, turn_id, "completed").await;
    let turns = service
        .list_turns(
            &logical,
            TurnsWindow {
                order: ItemOrder::Desc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("turns");
    assert_eq!(turns.data.len(), 1, "{turns:?}");
    let turn = &turns.data[0];
    assert_eq!(turn.id, "turn_input_0192f0c5-0000-7000-8000-0000000000a1");
    assert_eq!(turn.status, "completed", "{turns:?}");
    assert!(turn.started_at.is_some());
    assert!(turn.completed_at.is_some());
    // The stub host reports one `usage_update`; `token_stats` is negotiated, so
    // the turn carries its normalized, cumulative usage.
    // The stub's SSE carries no provider usage, so the host sends a call receipt
    // (`usage_update` with `tokensReported=false`) instead of a 0-valued sample.
    // The turn records that the call happened (`model_calls`/`coverage`) while
    // every token counter stays absent: a missing count must not read as free.
    let usage = turn.usage.as_ref().expect("turn usage");
    assert_eq!(
        usage,
        &json!({
            "model": "stub-model",
            "request_id": "chatcmpl-stub-main-0-0",
            "model_calls": 1,
            "request_ids": ["chatcmpl-stub-main-0-0"],
            "coverage": "none",
        }),
        "a usage-less call is a receipt, not a zero sample: {turn:?}"
    );
    for key in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_creation_tokens",
        "total_tokens",
        "calls",
        "context_used",
        "context_size",
    ] {
        assert!(
            usage.get(key).is_none(),
            "a receipt must not fabricate `{key}`: {usage:?}"
        );
    }
    assert_eq!(turn.subagent_id, None);

    let updated = service
        .update_session(
            &logical,
            SessionUpdateCommand {
                model: None,
                mcp_tools: None,
                vault_ids: peri_swarm::vaults::session::VaultIds::Keep,
                metadata: peri_swarm::service::UpdateField::Set(
                    [("team".to_owned(), "swarm".to_owned())]
                        .into_iter()
                        .collect(),
                ),
                prompt_cache_options: peri_swarm::service::UpdateField::Set(
                    peri_swarm::domain::PromptCacheOptions::new(
                        peri_swarm::domain::PromptCacheTtl::TwelveHours,
                    ),
                ),
            },
        )
        .await
        .expect("update");
    assert_eq!(
        updated.metadata.get("team").map(String::as_str),
        Some("swarm")
    );
    assert_eq!(
        updated.prompt_cache_options.map(|options| options.ttl),
        Some(peri_swarm::domain::PromptCacheTtl::TwelveHours)
    );

    service.delete_session(&logical).await.expect("delete");
    assert!(!service.is_live(&logical), "the live host must be stopped");
    let missing = service
        .get_turn(&logical, &turn.id)
        .await
        .expect_err("deleted session");
    assert_eq!(missing.code(), ErrorCode::UnknownAgent);

    // Recreate with the same logical id: the actor memory and every store row
    // were invalidated, so this is a genuinely fresh session.
    let recreated = service
        .create_session(create_command(&logical, tmp.path(), None))
        .await
        .expect("recreate");
    assert!(recreated.created);
    assert_ne!(recreated.session.root_session_id, first_root);
    assert!(service
        .list_items(
            &logical,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            }
        )
        .await
        .expect("items")
        .items
        .is_empty());
    assert!(service
        .list_turns(
            &logical,
            TurnsWindow {
                order: ItemOrder::Desc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("turns")
        .data
        .is_empty());

    service.shutdown_all().await;
}

#[tokio::test]
async fn a_persisted_unfinished_turn_refuses_update_and_delete_without_a_runtime() {
    let workspace = tempfile::tempdir().expect("workspace");
    let store = Arc::new(MemorySwarmStore::new());
    let store_port: Arc<dyn SwarmStore> = Arc::clone(&store) as Arc<dyn SwarmStore>;
    let service = AcpSwarmService::new(store_port, ActorServiceConfig::cluster_closed());

    // `running` is the ordinary crash window; an `idle` row with an open turn
    // row is the case the session state alone cannot see.
    for (index, (logical, state)) in [
        ("agent-stale-running", SessionState::Running),
        ("agent-stale-idle", SessionState::Idle),
    ]
    .into_iter()
    .enumerate()
    {
        let logical = LogicalId::parse(logical).expect("logical id");
        let mut row = creating_row(
            &logical,
            workspace.path(),
            &format!("0192f0c5-0000-7000-8000-0000000000c{index}"),
        );
        row.state = state;
        store.swarm_upsert_session(row).await.expect("session");
        let turn_id = format!("turn_input_stale_{index}");
        store
            .swarm_upsert_turn(SwarmTurnRow {
                logical_id: logical.as_str().to_owned(),
                turn_id: turn_id.clone(),
                status: peri_swarm::domain::TurnStatus::InProgress,
                created_at: 100,
                started_at: Some(100),
                completed_at: None,
                error: None,
                usage: None,
                subagent_id: None,
            })
            .await
            .expect("turn");

        let update = service
            .update_session(
                &logical,
                SessionUpdateCommand {
                    vault_ids: peri_swarm::vaults::session::VaultIds::Keep,
                    metadata: UpdateField::Set(
                        [("attempt".to_owned(), "mutated".to_owned())]
                            .into_iter()
                            .collect(),
                    ),
                    ..SessionUpdateCommand::default()
                },
            )
            .await
            .expect_err("a persisted open turn is not updated");
        assert_eq!(update.code(), ErrorCode::UpstreamUnavailable);
        assert_eq!(update.kind(), ErrorKind::BadGateway);
        assert_eq!(
            update.details()["operation"],
            json!("session_resume_required")
        );

        let delete = service
            .delete_session(&logical)
            .await
            .expect_err("a persisted open turn is not deleted");
        assert_eq!(delete.code(), ErrorCode::UpstreamUnavailable);
        assert_eq!(delete.kind(), ErrorKind::BadGateway);
        assert_eq!(
            delete.details()["operation"],
            json!("session_resume_required")
        );

        // Neither refusal may mutate the row first: metadata is unchanged and
        // the turn is still open (not closed as `failed` by this path).
        let row = store
            .swarm_get_session(logical.as_str())
            .await
            .expect("read session")
            .expect("session");
        assert_eq!(row.state, state);
        assert!(row.metadata.is_empty());
        let turn = store
            .swarm_get_turn(logical.as_str(), &turn_id)
            .await
            .expect("read turn")
            .expect("turn");
        assert_eq!(turn.status, peri_swarm::domain::TurnStatus::InProgress);
    }
}

#[path = "actor_runtime/interrupted.rs"]
mod interrupted;

#[path = "actor_runtime/lifecycle.rs"]
mod lifecycle;
