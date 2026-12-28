//! Swarm 65 P3 S1：受理与移交的验收用例。
//!
//! The executor owns every turn: HTTP returns only a receipt, and a same-key
//! replay never executes twice. These cases drive the real in-process ACP host
//! and the local model stub through the production HTTP router, with a
//! test-only store wrapper for the post-receipt fault points.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{InputState, TurnStatus};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{ProductionSwarmService, SwarmService};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use serde_json::{json, Value};
use tower::ServiceExt as _;

use super::*;
use crate::swarm_fixture::GatedStore;

const TOKEN: &str = "test-deployment-key";

struct P3Harness {
    router: Router,
    executor: Arc<AcpSwarmService>,
    store: Arc<GatedStore>,
    stub: Arc<StubModel>,
    base_url: String,
    workspace: tempfile::TempDir,
}

async fn harness(manual: bool) -> P3Harness {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let memory = Arc::new(MemorySwarmStore::new());
    let store = Arc::new(GatedStore::new(memory));
    let port = store.port();
    let executor = if manual {
        AcpSwarmService::new(port.clone(), service_config(&base_url, &workspace))
            .defer_turn_execution()
    } else {
        AcpSwarmService::new(port.clone(), service_config(&base_url, &workspace))
    };
    let executor = Arc::new(executor);
    let production = Arc::new(ProductionSwarmService::with_commands(
        port,
        None,
        Arc::clone(&executor),
    ));
    let service: Arc<dyn SwarmService> = production;
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config = SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config");
    P3Harness {
        router: build_router(AppState::new(service, Arc::new(config))),
        executor,
        store,
        stub,
        base_url,
        workspace,
    }
}

fn request(method: Method, uri: &str, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"));
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    builder
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .expect("request")
}

async fn call(
    router: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(request(method, uri, body))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

async fn create_session(harness: &P3Harness, logical_id: &str, initial: Option<&str>) {
    let mut body = json!({ "logicalId": logical_id });
    if let Some(text) = initial {
        body["input"] = json!([{ "type": "text", "text": text }]);
    }
    let (status, value) = call(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
}

async fn wait_turn(harness: &P3Harness, logical_id: &str, turn_id: &str, status: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(row) = harness
            .store
            .swarm_get_turn(logical_id, turn_id)
            .await
            .expect("turn read")
        {
            if row.status.as_str() == status {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "turn {turn_id} did not reach {status}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn user_item_count(harness: &P3Harness, logical_id: &str) -> usize {
    let page = harness
        .executor
        .list_items(
            &LogicalId::parse(logical_id).expect("logical id"),
            peri_swarm::domain::ItemsWindow {
                order: peri_swarm::domain::ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: peri_swarm::domain::ItemsWindow::MAX_LIMIT,
            },
        )
        .await
        .expect("items")
        .items;
    page.iter()
        .filter(|item| item.payload["role"] == json!("user"))
        .count()
}

/// `POST /events` answers `202` after the commit, before the model terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_events_returns_202_before_the_turn_terminal() {
    let harness = harness(false).await;
    harness.stub.set_delay(400);
    create_session(&harness, "agent-p3-async", None).await;
    let input_id = uuid(7001);
    let (status, value) = call(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-p3-async/events",
        Some(json!({ "inputId": input_id, "text": "slow prompt" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    assert_eq!(value["disposition"], json!("inserted"));
    assert_eq!(
        value["lastItemSeq"],
        json!(1),
        "the receipt names the persisted user item: {value}"
    );

    let turn_id = format!("turn_input_{input_id}");
    let row = harness
        .store
        .swarm_get_turn("agent-p3-async", &turn_id)
        .await
        .expect("turn read")
        .expect("the receipt reserved a turn");
    assert!(
        matches!(row.status, TurnStatus::Queued | TurnStatus::InProgress),
        "the 202 must precede the terminal: {:?}",
        row.status
    );
    wait_turn(&harness, "agent-p3-async", &turn_id, "completed").await;
    assert_eq!(harness.stub.main_calls(), 1);
}

/// Dropping the HTTP future after the receipt still completes the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropping_the_http_future_after_acceptance_still_completes() {
    let harness = harness(false).await;
    harness.stub.set_delay(300);
    create_session(&harness, "agent-p3-drop", None).await;
    let input_id = uuid(7002);
    // Hold the commit after the receipt and before the turn reservation, so
    // the HTTP future is aborted inside the irreversible window.
    let gate = harness.store.gate(
        crate::swarm_fixture::GateMethod::ReserveTurn,
        "agent-p3-drop",
    );
    let router = harness.router.clone();
    let handler = tokio::spawn(async move {
        router
            .oneshot(request(
                Method::POST,
                "/v1/agents/sessions/agent-p3-drop/events",
                Some(json!({ "inputId": input_id, "text": "drop me" })),
            ))
            .await
    });
    assert!(
        gate.entered(Duration::from_secs(10)).await,
        "the commit reached the reservation"
    );
    assert!(harness
        .store
        .swarm_get_input("agent-p3-drop", &uuid(7002))
        .await
        .expect("receipt read")
        .is_some());
    handler.abort();
    assert!(handler.await.unwrap_err().is_cancelled());
    gate.release();

    wait_turn(
        &harness,
        "agent-p3-drop",
        &format!("turn_input_{}", uuid(7002)),
        "completed",
    )
    .await;
    assert_eq!(harness.stub.main_calls(), 1, "the turn still ran once");
    assert_eq!(user_item_count(&harness, "agent-p3-drop").await, 1);
    let receipt = harness
        .store
        .swarm_get_input("agent-p3-drop", &uuid(7002))
        .await
        .expect("receipt read")
        .expect("receipt");
    assert_eq!(receipt.state, InputState::HandedOff);
}

/// The same key returns the original receipt and never executes twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_key_retry_does_not_execute_twice() {
    let harness = harness(false).await;
    harness.stub.set_delay(100);
    create_session(&harness, "agent-p3-replay", None).await;
    let input_id = uuid(7003);
    let body = json!({ "inputId": input_id, "text": "only once" });
    let (first, _) = call(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-p3-replay/events",
        Some(body.clone()),
    )
    .await;
    assert_eq!(first, StatusCode::ACCEPTED);
    let (second, value) = call(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-p3-replay/events",
        Some(body),
    )
    .await;
    assert_eq!(second, StatusCode::ACCEPTED, "{value}");
    assert_eq!(value["disposition"], json!("existing"));

    wait_turn(
        &harness,
        "agent-p3-replay",
        &format!("turn_input_{}", uuid(7003)),
        "completed",
    )
    .await;
    assert_eq!(harness.stub.main_calls(), 1, "one model turn");
    assert_eq!(user_item_count(&harness, "agent-p3-replay").await, 1);
}

/// A store failure after the receipt is a `503 queue_unavailable` and a
/// permanent `failed` receipt; the key is spent, not silently accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_after_the_receipt_is_503_and_records_a_failed_receipt() {
    let harness = harness(false).await;
    create_session(&harness, "agent-p3-fail", None).await;
    let input_id = uuid(7004);
    harness.store.fail_next_turn_reservations(3);
    let (status, value) = call(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-p3-fail/events",
        Some(json!({ "inputId": input_id, "text": "cannot reserve" })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("queue_unavailable"));
    assert_eq!(harness.stub.main_calls(), 0);

    let receipt = harness
        .store
        .swarm_get_input("agent-p3-fail", &input_id)
        .await
        .expect("receipt read")
        .expect("the receipt stays");
    assert_eq!(receipt.state, InputState::Failed);
    assert!(
        harness
            .store
            .swarm_get_turn("agent-p3-fail", &format!("turn_input_{input_id}"))
            .await
            .expect("turn read")
            .is_none(),
        "a failed reservation writes no turn row"
    );

    let (retry, value) = call(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-p3-fail/events",
        Some(json!({ "inputId": input_id, "text": "cannot reserve" })),
    )
    .await;
    assert_eq!(retry, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("queue_unavailable"));
}

/// The synchronous create still waits for the first turn terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn synchronous_create_waits_for_the_first_turn() {
    let harness = harness(false).await;
    harness.stub.set_delay(120);
    create_session(&harness, "agent-p3-sync", Some("first prompt")).await;
    let root = harness
        .executor
        .get_session(&LogicalId::parse("agent-p3-sync").expect("id"))
        .await
        .expect("session")
        .root_session_id;
    let turn = harness
        .store
        .swarm_get_turn("agent-p3-sync", &format!("turn_input_initial:{root}"))
        .await
        .expect("turn read")
        .expect("the first turn row");
    assert_eq!(
        turn.status,
        TurnStatus::Completed,
        "create returns only after the first terminal"
    );
    assert_eq!(harness.stub.main_calls(), 1);
}

/// A cancel before the first poll closes the queued turn as `cancelled`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_an_unstarted_turn_writes_cancelled_and_never_prompts() {
    let harness = harness(true).await;
    let logical = LogicalId::parse("agent-p3-cancel").expect("id");
    harness
        .executor
        .create_session(create_command(&logical, harness.workspace.path(), None))
        .await
        .expect("create");
    let input_id = uuid(7005);
    harness
        .executor
        .accept_input(&logical, user_input(&input_id, InputMode::Turn, "queued"))
        .await
        .expect("accept");
    assert_eq!(harness.executor.deferred_turns(), 1);

    let cancel_id = uuid(7006);
    harness
        .executor
        .accept_input(&logical, control_input(&cancel_id, "cancel"))
        .await
        .expect("cancel accepted");
    let turn_id = format!("turn_input_{input_id}");
    let row = harness
        .store
        .swarm_get_turn("agent-p3-cancel", &turn_id)
        .await
        .expect("turn read")
        .expect("turn row");
    assert_eq!(row.status, TurnStatus::Cancelled);

    // The queued runner sees `Finished(Cancelled)` and exits without a prompt.
    harness
        .executor
        .run_next_turn()
        .await
        .expect("a queued turn")
        .expect("the loser exits cleanly");
    assert_eq!(harness.stub.main_calls(), 0);
    let row = harness
        .store
        .swarm_get_turn("agent-p3-cancel", &turn_id)
        .await
        .expect("turn read")
        .expect("turn row");
    assert_eq!(row.status, TurnStatus::Cancelled, "one terminal only");
}

/// Prepare (before the receipt) is cancellable: a read fault leaves no trace.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prepare_failure_leaves_no_receipt_item_or_turn() {
    let harness = harness(false).await;
    let logical = LogicalId::parse("agent-p3-prepare").expect("id");
    harness
        .executor
        .create_session(create_command(&logical, harness.workspace.path(), None))
        .await
        .expect("create");
    let input_id = uuid(7007);
    harness.store.fail_next_input_reads(1);
    let error = harness
        .executor
        .accept_input(&logical, user_input(&input_id, InputMode::Turn, "prepare"))
        .await
        .expect_err("the read fault is reported");
    assert_eq!(
        error.code(),
        peri_swarm::domain::ErrorCode::UpstreamUnavailable
    );
    assert!(harness
        .store
        .swarm_get_input("agent-p3-prepare", &input_id)
        .await
        .expect("receipt read")
        .is_none());
    assert!(harness
        .store
        .swarm_get_turn("agent-p3-prepare", &format!("turn_input_{input_id}"))
        .await
        .expect("turn read")
        .is_none());
    assert_eq!(user_item_count(&harness, "agent-p3-prepare").await, 0);
}

/// Receipt inserted, item append failed: failed receipt, no turn row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_after_the_receipt_and_before_the_item_marks_the_receipt_failed() {
    let harness = harness(false).await;
    let logical = LogicalId::parse("agent-p3-item").expect("id");
    harness
        .executor
        .create_session(create_command(&logical, harness.workspace.path(), None))
        .await
        .expect("create");
    let input_id = uuid(7008);
    harness.store.fail_next_item_appends(1);
    let error = harness
        .executor
        .accept_input(&logical, user_input(&input_id, InputMode::Turn, "item"))
        .await
        .expect_err("the append fault is reported");
    assert_eq!(
        error.code(),
        peri_swarm::domain::ErrorCode::QueueUnavailable
    );
    let receipt = harness
        .store
        .swarm_get_input("agent-p3-item", &input_id)
        .await
        .expect("receipt read")
        .expect("the receipt stays");
    assert_eq!(receipt.state, InputState::Failed);
    assert!(harness
        .store
        .swarm_get_turn("agent-p3-item", &format!("turn_input_{input_id}"))
        .await
        .expect("turn read")
        .is_none());
    assert_eq!(user_item_count(&harness, "agent-p3-item").await, 0);
}

/// Turn reserved but not handed off: the next generation fails the queued row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reserved_but_unstarted_turn_is_failed_by_the_next_generation() {
    let harness = harness(true).await;
    let logical = LogicalId::parse("agent-p3-queued").expect("id");
    harness
        .executor
        .create_session(create_command(&logical, harness.workspace.path(), None))
        .await
        .expect("create");
    let input_id = uuid(7009);
    harness
        .executor
        .accept_input(&logical, user_input(&input_id, InputMode::Turn, "queued"))
        .await
        .expect("accept");
    let turn_id = format!("turn_input_{input_id}");
    assert_eq!(
        harness
            .store
            .swarm_get_turn("agent-p3-queued", &turn_id)
            .await
            .expect("turn read")
            .expect("turn row")
            .status,
        TurnStatus::Queued
    );
    // Drop the generation with its queued job still unclaimed.
    drop(harness.executor);

    let next = AcpSwarmService::new(
        harness.store.port(),
        service_config(&harness.base_url, &harness.workspace),
    )
    .defer_turn_execution();
    next.accept_input(
        &logical,
        user_input(&uuid(7010), InputMode::Turn, "new key"),
    )
    .await
    .expect("the next generation accepts a fresh key");
    assert_eq!(
        harness
            .store
            .swarm_get_turn("agent-p3-queued", &turn_id)
            .await
            .expect("turn read")
            .expect("turn row")
            .status,
        TurnStatus::Failed
    );
    assert_eq!(
        harness
            .store
            .swarm_get_input("agent-p3-queued", &input_id)
            .await
            .expect("receipt read")
            .expect("receipt")
            .state,
        InputState::Failed
    );
    assert_eq!(harness.stub.main_calls(), 0, "nothing replayed the input");
}

/// A terminal write that fails is retried by the next read; the turn is never
/// rescanned or re-executed, and the successful terminal is written once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_terminal_write_is_retried_by_the_next_read() {
    let harness = harness(true).await;
    let logical = LogicalId::parse("agent-p3-terminal").expect("id");
    harness
        .executor
        .create_session(create_command(&logical, harness.workspace.path(), None))
        .await
        .expect("create");
    let input_id = uuid(7011);
    harness
        .executor
        .accept_input(&logical, user_input(&input_id, InputMode::Turn, "terminal"))
        .await
        .expect("accept");
    harness.store.fail_next_terminal_writes(3);
    harness
        .executor
        .run_next_turn()
        .await
        .expect("a queued turn")
        .expect("the prompt completed");
    let turn_id = format!("turn_input_{input_id}");
    assert_eq!(
        harness
            .store
            .swarm_get_turn("agent-p3-terminal", &turn_id)
            .await
            .expect("turn read")
            .expect("turn row")
            .status,
        TurnStatus::InProgress,
        "the terminal write is retained while the store rejects it"
    );
    let retried = harness
        .executor
        .get_turn(&logical, &turn_id)
        .await
        .expect("the read retries the retained terminal");
    assert_eq!(retried.status, "completed");
    assert_eq!(harness.stub.main_calls(), 1);
    assert!(
        harness.executor.run_next_turn().await.is_none(),
        "a terminal turn is not handed off twice"
    );
}

/// A turn aborted after the first poll keeps `in_progress` until the host-loss
/// settlement; its input is never replayed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_aborted_running_turn_is_never_replayed() {
    let harness = harness(true).await;
    harness.stub.set_delay(400);
    let logical = LogicalId::parse("agent-p3-abort").expect("id");
    harness
        .executor
        .create_session(create_command(&logical, harness.workspace.path(), None))
        .await
        .expect("create");
    let input_id = uuid(7012);
    harness
        .executor
        .accept_input(&logical, user_input(&input_id, InputMode::Turn, "abort"))
        .await
        .expect("accept");
    let executor = Arc::clone(&harness.executor);
    let running = tokio::spawn(async move { executor.run_next_turn().await });
    assert!(
        wait_for_main_calls(&harness.stub, 1, Duration::from_secs(10)).await,
        "the turn reaches the model"
    );
    let turn_id = format!("turn_input_{input_id}");
    assert_eq!(
        harness
            .store
            .swarm_get_turn("agent-p3-abort", &turn_id)
            .await
            .expect("turn read")
            .expect("turn row")
            .status,
        TurnStatus::InProgress
    );
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    // D4: the lease keeps the open turn waiting for recovery; nothing replays it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let status = harness
            .store
            .swarm_get_turn("agent-p3-abort", &turn_id)
            .await
            .expect("turn read")
            .expect("turn row")
            .status;
        if status == TurnStatus::Waiting {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the aborted turn stayed {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(harness.stub.main_calls(), 1, "never re-sent");
}

/// The accepted response reads the item seq after the turn is reserved. If that
/// read fails, the reserved turn must be failed explicitly instead of staying
/// queued while a same-key retry reports `existing`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seq_read_failure_after_reservation_fails_the_turn() {
    let harness = harness(false).await;
    create_session(&harness, "agent-p3-seq", None).await;
    let input_id = uuid(7005);
    harness.store.fail_next_last_seq_after_turn(1);
    let (status, value) = call(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-p3-seq/events",
        Some(json!({ "inputId": input_id, "text": "cannot read the sequence" })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("queue_unavailable"));
    assert_eq!(harness.stub.main_calls(), 0, "the turn never starts");

    let turn_id = format!("turn_input_{input_id}");
    let turn = harness
        .store
        .swarm_get_turn("agent-p3-seq", &turn_id)
        .await
        .expect("turn read")
        .expect("the reserved turn stays");
    assert_eq!(
        turn.status,
        TurnStatus::Failed,
        "a reserved turn is closed explicitly, never left queued"
    );
    let receipt = harness
        .store
        .swarm_get_input("agent-p3-seq", &input_id)
        .await
        .expect("receipt read")
        .expect("the receipt stays");
    assert_eq!(receipt.state, InputState::Failed);

    let (retry, value) = call(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions/agent-p3-seq/events",
        Some(json!({ "inputId": input_id, "text": "cannot read the sequence" })),
    )
    .await;
    assert!(
        retry.is_success() || retry == StatusCode::SERVICE_UNAVAILABLE,
        "{value}"
    );
    let turn = harness
        .store
        .swarm_get_turn("agent-p3-seq", &turn_id)
        .await
        .expect("turn read")
        .expect("turn row");
    assert_eq!(turn.status, TurnStatus::Failed);
    assert_eq!(
        harness.stub.main_calls(),
        0,
        "a retry never starts the turn"
    );
}
