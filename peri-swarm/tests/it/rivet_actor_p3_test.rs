//! Swarm 65 P3 S5：Cluster 侧的受理移交、事件订阅与控制归属。
//!
//! 每个用例都跑在真实 Rivet engine 上，并验证 gateway 只持有 action 回执：
//! `Submit` 返回后 turn 仍由 actor 执行，客户端只能从事件流等到终态；旧取消
//! 重放不能命中后来的 turn；订阅预算按活动接收端计数。
//!
//! 进程级 deployment 是共享的，因此每个用例都必须单独运行：
//!
//! ```sh
//! ulimit -n 4096
//! ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- \
//!     --ignored --exact rivet_actor_test::p3_tests::<name> --nocapture
//! ```

use super::*;

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use peri_swarm::domain::{
    turn_id_for_input, EnvironmentKind, ErrorCode, EventCursor, InputKind, InputMode,
    InputSubmission, ItemOrder, ItemsWindow, LogicalId, TurnEvent, TurnsWindow,
};
use peri_swarm::service::CreateSessionCommand;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const P3_POOL: &str = "peri-swarm-p3";

/// A model stub that holds every main turn until the test releases it.
///
/// `entered` is signalled before the handler waits, so a test can prove the
/// turn reached the model through the actor and still has no terminal.
#[derive(Default)]
struct GateModel {
    calls: std::sync::atomic::AtomicUsize,
    entered: Notify,
    respond: Notify,
}

async fn gated_chat(State(gate): State<Arc<GateModel>>, body: Bytes) -> Response {
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if is_background_helper(&request) {
        return sse_response(&[format!("{TURN_PREFIX}helper")], 0, "helper");
    }
    let index = gate.calls.fetch_add(1, Ordering::SeqCst);
    gate.entered.notify_one();
    gate.respond.notified().await;
    sse_response(&[format!("{TURN_PREFIX}{index}")], index, "gated")
}

struct P3Harness {
    service: RivetSwarmService,
    gate: Arc<GateModel>,
    cwd: std::path::PathBuf,
    model: JoinHandle<()>,
    served: ServedRegistry,
    _tmp: tempfile::TempDir,
}

impl P3Harness {
    async fn shutdown(self) {
        let Self { model, served, .. } = self;
        served.shutdown().await;
        model.abort();
    }
}

async fn harness() -> P3Harness {
    clear_telemetry_env();
    let gate = Arc::new(GateModel::default());
    let router = Router::new()
        .fallback(any(gated_chat))
        .with_state(Arc::clone(&gate));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind model stub");
    let address = listener.local_addr().expect("model stub address");
    let model = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let tmp = tempfile::tempdir().expect("tempdir");
    let deployment = install_deployment(StaticDeployment::new(
        Arc::new(MemorySwarmStore::new()),
        ActorServiceConfig {
            settings_json: Some(settings_json(&format!("http://{address}/v1"))),
            session_store_path: Some(tmp.path().join("threads.db")),
            channel_capacity: 512,
            ..ActorServiceConfig::cluster_closed()
        },
    ));
    let served = ServedRegistry::start_in(P3_POOL, EngineSpawnMode::Always).await;
    let service = RivetSwarmService::new(
        served.client.clone(),
        deployment.store(),
        RivetServiceConfig::default(),
    );
    P3Harness {
        service,
        gate,
        cwd: tmp.path().to_path_buf(),
        model,
        served,
        _tmp: tmp,
    }
}

fn create_command(
    logical_id: &LogicalId,
    cwd: &Path,
    initial: Option<&str>,
) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: logical_id.clone(),
        cwd: cwd.to_path_buf(),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: initial.map(str::to_owned),
        initial_input_id: initial.map(|_| "p3-first-input".to_owned()),
        saved_agent: None,
        environment: EnvironmentKind::None,
        environment_id: None,
        vault_ids: Default::default(),
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

fn cancel_input(input_id: &str) -> InputSubmission {
    InputSubmission {
        input_id: input_id.to_owned(),
        kind: InputKind::Control,
        mode: InputMode::Turn,
        text: Some("cancel".to_owned()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

/// D7: the gateway action returns at the handoff point, not at the terminal.
///
/// The model stub holds the turn open after the actor dispatched it. If the
/// gateway still owned an execution handle, `submit_input` would wait for this
/// gate; the timeout below would fail. The terminal can only arrive through the
/// actor's event stream after the gate is released.
#[ignore = "requires a local Rivet engine; run individually with --exact --ignored"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submit_input_hands_off_before_the_terminal() {
    let harness = harness().await;
    let logical_id = LogicalId::parse("agent-p3-submit").expect("logical id");
    harness.served.wait_ready(logical_id.as_str()).await;
    harness
        .service
        .create_session(create_command(&logical_id, &harness.cwd, None))
        .await
        .expect("create session");
    let (_, mut live) = harness
        .service
        .subscribe(&logical_id, EventCursor::Tail)
        .await
        .expect("live subscription")
        .into_parts();

    let outcome = timeout(
        Duration::from_secs(10),
        harness
            .service
            .submit_input(&logical_id, user_input("p3-submit-1", "handoff")),
    )
    .await
    .expect("submit_input must return at the handoff, not wait for the model")
    .expect("submit");
    assert_eq!(outcome.disposition, Disposition::Inserted);

    // The durable half is complete before the reply: receipt, user item and a
    // queued/in-progress turn row. No execution state crosses the envelope.
    let turns = harness
        .service
        .list_turns(
            &logical_id,
            TurnsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("list turns");
    assert_eq!(turns.data.len(), 1);
    assert_eq!(turns.data[0].id, turn_id_for_input("p3-submit-1"));
    assert!(
        matches!(turns.data[0].status.as_str(), "queued" | "in_progress"),
        "the turn is registered but not terminal: {}",
        turns.data[0].status
    );

    timeout(Duration::from_secs(10), harness.gate.entered.notified())
        .await
        .expect("the actor dispatched the turn to the model");
    let running = harness
        .service
        .get_turn(&logical_id, &turns.data[0].id)
        .await
        .expect("turn view");
    assert!(
        !matches!(
            running.status.as_str(),
            "completed" | "failed" | "cancelled"
        ),
        "the terminal cannot exist while the model gate is closed: {}",
        running.status
    );

    harness.gate.respond.notify_waiters();
    let (items, terminal) = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(&terminal, Some(TurnEvent::Completed { stop_reason, .. }) if stop_reason == "end_turn"),
        "terminal from the actor stream: {terminal:?}"
    );
    assert!(!items.is_empty(), "the stream carried the turn items");
    assert_eq!(
        harness.gate.calls.load(Ordering::SeqCst),
        1,
        "one model call belongs to one accepted turn"
    );
    harness.shutdown().await;
}

/// A tail stream opened before the row exists reaches the same actor and
/// carries the first turn.
#[ignore = "requires a local Rivet engine; run individually with --exact --ignored"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pre_create_subscription_delivers_the_first_turn() {
    let harness = harness().await;
    let logical_id = LogicalId::parse("agent-p3-stream").expect("logical id");
    harness.served.wait_ready(logical_id.as_str()).await;

    let subscription = timeout(
        Duration::from_secs(20),
        harness.service.open_stream(&logical_id),
    )
    .await
    .expect("open_stream returns once the actor sent headers")
    .expect("pre-subscribe");
    let (backlog, mut live) = subscription.into_parts();
    assert!(
        backlog.is_empty(),
        "a tail subscription must not replay history"
    );

    let create = harness.service.create_session(create_command(
        &logical_id,
        &harness.cwd,
        Some("first turn"),
    ));
    let release = async {
        timeout(Duration::from_secs(10), harness.gate.entered.notified())
            .await
            .expect("the first turn reached the model");
        harness.gate.respond.notify_waiters();
    };
    let (created, ()) = tokio::join!(create, release);
    let created = created.expect("create session");
    assert!(created.created);

    let (items, terminal) = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(&terminal, Some(TurnEvent::Completed { stop_reason, .. }) if stop_reason == "end_turn"),
        "first turn terminal: {terminal:?}"
    );
    assert!(items.len() >= 2, "user and assistant items are persisted");
    assert!(
        is_strictly_increasing(&items),
        "the stream is ordered by persisted seq"
    );

    let page = harness
        .service
        .list_items(
            &logical_id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: ItemsWindow::MAX_LIMIT,
            },
        )
        .await
        .expect("list items");
    assert_eq!(
        created.session.last_item_seq, page.last_item_seq,
        "the stream and the persisted page agree on the tail"
    );
    harness.shutdown().await;
}

/// A cancel accepted against an older turn must not reach a later turn.
///
/// Replaying the same cancel key after the next turn started is an `existing`
/// receipt. Its remembered target is either the old request id or absent; it is
/// never the new turn, so the second turn completes instead of being cancelled.
#[ignore = "requires a local Rivet engine; run individually with --exact --ignored"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_bound_to_an_old_turn_does_not_stop_the_next_turn() {
    let harness = harness().await;
    let logical_id = LogicalId::parse("agent-p3-control").expect("logical id");
    harness.served.wait_ready(logical_id.as_str()).await;
    harness
        .service
        .create_session(create_command(&logical_id, &harness.cwd, None))
        .await
        .expect("create session");
    let (_, mut live) = harness
        .service
        .subscribe(&logical_id, EventCursor::Tail)
        .await
        .expect("live subscription")
        .into_parts();

    harness
        .service
        .submit_input(&logical_id, user_input("p3-control-1", "old turn"))
        .await
        .expect("first turn");
    timeout(Duration::from_secs(10), harness.gate.entered.notified())
        .await
        .expect("the first turn reached the model");

    // The cancel is accepted while the old turn owns the slot. Releasing the
    // gate concurrently keeps the test bounded whether the host settles the
    // cancel itself or the model reply wins the race.
    let release = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        harness.gate.respond.notify_waiters();
    };
    let (cancel, ()) = tokio::join!(
        harness
            .service
            .submit_input(&logical_id, cancel_input("p3-cancel-old")),
        release
    );
    let cancel = cancel.expect("cancel accepted");
    assert_eq!(cancel.disposition, Disposition::Inserted);
    let (_, first_terminal) = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(&first_terminal, Some(TurnEvent::Completed { .. })),
        "the first turn ends before the next one starts: {first_terminal:?}"
    );

    let second = harness
        .service
        .submit_input(&logical_id, user_input("p3-control-2", "next turn"))
        .await
        .expect("second turn");
    assert_eq!(second.disposition, Disposition::Inserted);
    timeout(Duration::from_secs(10), harness.gate.entered.notified())
        .await
        .expect("the second turn reached the model");

    let replay = harness
        .service
        .submit_input(&logical_id, cancel_input("p3-cancel-old"))
        .await
        .expect("the old cancel receipt is still readable");
    assert_eq!(
        replay.disposition,
        Disposition::Existing,
        "the cancel key is a replay, not a new control command"
    );

    harness.gate.respond.notify_waiters();
    let (_, second_terminal) = collect_until_terminal(&mut live, Duration::from_secs(30)).await;
    assert!(
        matches!(&second_terminal, Some(TurnEvent::Completed { stop_reason, .. }) if stop_reason == "end_turn"),
        "an old cancel must not stop the next turn: {second_terminal:?}"
    );
    assert_eq!(
        harness.gate.calls.load(Ordering::SeqCst),
        2,
        "each accepted turn reached the model exactly once"
    );

    let turns = harness
        .service
        .list_turns(
            &logical_id,
            TurnsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
            },
        )
        .await
        .expect("list turns");
    assert_eq!(turns.data.len(), 2);
    let next = turns
        .data
        .iter()
        .find(|turn| turn.id == turn_id_for_input("p3-control-2"))
        .expect("second turn row");
    assert_eq!(next.status, "completed");
    harness.shutdown().await;
}

/// The per-session budget counts live receivers, not callback starts.
///
/// A tail subscription before create is enough to hold a slot: 32 sequential
/// opens are accepted, the 33rd is a retryable 503, and dropping one releases
/// the slot for the next registration.
#[ignore = "requires a local Rivet engine; run individually with --exact --ignored"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_per_session_budget_rejects_the_thirty_third_live_stream() {
    let harness = harness().await;
    let logical_id = LogicalId::parse("agent-p3-budget").expect("logical id");
    harness.served.wait_ready(logical_id.as_str()).await;

    let mut live = Vec::new();
    for index in 0..32 {
        let subscription = timeout(
            Duration::from_secs(20),
            harness.service.open_stream(&logical_id),
        )
        .await
        .unwrap_or_else(|_| panic!("subscription {index} must return headers"))
        .unwrap_or_else(|error| panic!("subscription {index}: {error}"));
        live.push(subscription);
    }
    let error = harness
        .service
        .open_stream(&logical_id)
        .await
        .expect_err("the 33rd live subscription exceeds the per-session budget");
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(error.details()["reason"], "subscription_budget_exhausted");

    drop(live.pop());
    // The receiver is released synchronously; the next registration fits again.
    let _replacement = timeout(
        Duration::from_secs(20),
        harness.service.open_stream(&logical_id),
    )
    .await
    .expect("a released slot is reusable")
    .expect("subscription after the drop");
    harness.shutdown().await;
}
