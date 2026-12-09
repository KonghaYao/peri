//! Swarm 65 P4 slice D：Mini 空闲退役、身份恢复与关闭中的订阅。
//!
//! 这里用真实的进程内 ACP 宿主和模型 stub，装配与 `assemble_mini` 等价的目录：
//! `SessionFactory::per_activation`、`LocalSessionDirectory::with_idle` 与一个
//! 空闲任务。带真实宿主的用例不使用 `tokio::time::pause`，而是用一个短的墙钟
//! 空闲周期并轮询等待。
//!
//! ```sh
//! ulimit -n 4096
//! ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- swarm_p4_idle
//! ```

use std::collections::HashMap;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use peri_swarm::actor::service::{LocalOptions, LocalSessionDirectory, SessionFactory};
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{EventCursor, InputMode, ItemOrder, ItemsWindow};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{ProductionSwarmService, SessionCommands, SwarmService};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

use super::*;

const TOKEN: &str = "test-deployment-key";
/// Real ACP hosts cannot use paused time, so one idle period is a short wall
/// clock interval and every wait polls.
const IDLE: Duration = Duration::from_secs(1);

struct IdleHarness {
    directory: Arc<LocalSessionDirectory>,
    router: Router,
    stub: Arc<StubModel>,
    shutdown: CancellationToken,
    idle_task: tokio::task::JoinHandle<()>,
    workspace: tempfile::TempDir,
}

async fn harness() -> IdleHarness {
    harness_with_idle(IDLE).await
}

/// Mini assembly equivalent: one store, one factory, one keyed directory with
/// the idle scheduler, and the production HTTP surface over the same directory.
async fn harness_with_idle(idle_after: Duration) -> IdleHarness {
    clear_telemetry_env();
    let (base_url, stub) = start_stub().await;
    let workspace = tempfile::tempdir().expect("workspace");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let factory = SessionFactory::per_activation(
        Arc::clone(&store),
        service_config(&base_url, &workspace),
        None,
    );
    let directory = LocalSessionDirectory::with_idle(
        factory,
        Arc::clone(&store),
        LocalOptions {
            idle_after: Some(idle_after),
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
    let production = Arc::new(ProductionSwarmService::with_commands(
        Arc::clone(&store),
        None,
        Arc::clone(&directory),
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
    IdleHarness {
        directory,
        router: build_router(AppState::new(service, Arc::new(config))),
        stub,
        shutdown,
        idle_task,
        workspace,
    }
}

impl IdleHarness {
    fn cwd(&self) -> std::path::PathBuf {
        self.workspace.path().to_path_buf()
    }

    async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.idle_task.await;
        self.directory
            .shutdown_all_and_settle(Duration::from_secs(5))
            .await;
    }
}

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

/// Wait until the key's generation is gone (host closed, entry removed).
async fn wait_retired(directory: &LocalSessionDirectory) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let stats = directory.stats();
        if stats.entries == 0 && stats.live == 0 {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the idle generation was not retired: {stats:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn items(directory: &LocalSessionDirectory, logical: &LogicalId) -> Vec<(u64, String)> {
    directory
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

/// The first input after a retirement restores the same persisted identity and
/// does not replay the first turn's tools/items.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_session_is_retired_and_the_first_input_restores_its_identity() {
    let harness = harness().await;
    let logical = id("agent-p4-idle-restore");
    let cwd = harness.cwd();
    let created = harness
        .directory
        .create_session(create_command(&logical, &cwd, Some("hello")))
        .await
        .expect("create");
    assert!(created.created);
    assert_eq!(harness.stub.main_calls(), 1);
    let before = harness
        .directory
        .get_session(&logical)
        .await
        .expect("session view");
    let first_items = items(&harness.directory, &logical).await;
    assert!(!first_items.is_empty());
    let last_seq = first_items.last().expect("items").0;

    wait_retired(&harness.directory).await;
    let stats = harness.directory.stats();
    assert_eq!(stats.generations, 1, "retirement allocates no successor");
    assert_eq!(stats.armed_deadlines, 0, "the timer is gone with the entry");

    // A reconnecting subscription replays the persisted log from its cursor;
    // the resumed rows are strictly after it and never duplicated.
    let replay = harness
        .directory
        .subscribe(&logical, EventCursor::after(last_seq.saturating_sub(1)))
        .await
        .expect("subscribe after retirement");
    let replayed: Vec<u64> = replay
        .backlog()
        .iter()
        .filter_map(|event| event.item_seq())
        .collect();
    assert!(!replay.backlog().is_empty(), "the log survives retirement");
    assert!(
        replayed.iter().all(|seq| *seq > last_seq.saturating_sub(1)),
        "the replay starts after the cursor: {replayed:?}"
    );
    assert!(replayed.windows(2).all(|pair| pair[0] < pair[1]));
    drop(replay);

    let accepted = harness
        .directory
        .submit_input(&logical, user_input(&uuid(301), InputMode::Turn, "again"))
        .await
        .expect("the successor accepts the next turn");
    assert!(accepted.accepted);
    assert_eq!(harness.stub.main_calls(), 2, "one model call per turn");
    assert_eq!(
        harness.directory.stats().generations,
        2,
        "the reattach is a new generation"
    );

    let after = harness
        .directory
        .get_session(&logical)
        .await
        .expect("session view");
    assert_eq!(after.root_session_id, before.root_session_id);
    assert_eq!(after.cwd, before.cwd);
    assert_eq!(after.state, SessionState::Idle);

    // No tool/item replay: the first turn is still present exactly once.
    let second_items = items(&harness.directory, &logical).await;
    for (seq, item_id) in &first_items {
        assert_eq!(
            second_items
                .iter()
                .filter(|(candidate_seq, candidate_id)| {
                    candidate_seq == seq && candidate_id == item_id
                })
                .count(),
            1,
            "a persisted item was duplicated by the reattach"
        );
    }
    assert!(second_items.len() > first_items.len());

    harness.stop().await;
}

/// A turn that is already running wins over the due deadline: the host is not
/// closed mid-turn and the retirement happens after it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_turn_wins_over_the_due_deadline() {
    let harness = harness().await;
    let logical = id("agent-p4-idle-running");
    let cwd = harness.cwd();
    harness
        .directory
        .create_session(create_command(&logical, &cwd, None))
        .await
        .expect("create");
    harness.stub.set_delay(1_500);

    let submit = {
        let directory = Arc::clone(&harness.directory);
        let logical = logical.clone();
        let input = user_input(&uuid(310), InputMode::Turn, "long turn");
        tokio::spawn(async move { directory.submit_input(&logical, input).await })
    };
    // The 1s deadline elapses while the turn is still running.
    tokio::time::sleep(Duration::from_millis(1_300)).await;
    let stats = harness.directory.stats();
    assert_eq!(stats.entries, 1, "the running turn blocks the retirement");
    assert_eq!(stats.live, 1, "the host stayed up");

    let outcome = submit.await.expect("join").expect("turn");
    assert!(outcome.accepted);
    assert_eq!(harness.stub.main_calls(), 1);

    wait_retired(&harness.directory).await;
    harness.stop().await;
}

/// A subscriber blocks idle retirement; once it ends the host retires, and a
/// new subscription from a cursor still replays the persisted log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subscription_blocks_idle_until_it_ends() {
    let harness = harness().await;
    let logical = id("agent-p4-idle-subscription");
    let cwd = harness.cwd();
    harness
        .directory
        .create_session(create_command(&logical, &cwd, Some("keep alive")))
        .await
        .expect("create");

    let (status, content_type, body) = stream_call(
        &harness.router,
        &format!("/v1/agents/sessions/{}/events", logical.as_str()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{content_type}");

    // An idle period passes while the stream is attached: no retirement.
    tokio::time::sleep(IDLE + Duration::from_millis(400)).await;
    let stats = harness.directory.stats();
    assert_eq!(stats.entries, 1, "a subscription is a sleep blocker");
    assert_eq!(stats.live, 1);

    let persisted = items(&harness.directory, &logical).await;
    let last_seq = persisted.last().expect("items").0;
    drop(body);
    wait_retired(&harness.directory).await;

    // The persisted log survives; a cursor subscription reads it from a new
    // generation without starting a host.
    let replay = harness
        .directory
        .subscribe(&logical, EventCursor::after(last_seq.saturating_sub(1)))
        .await
        .expect("subscribe after retirement");
    let replayed: Vec<u64> = replay
        .backlog()
        .iter()
        .filter_map(|event| event.item_seq())
        .collect();
    assert!(!replay.backlog().is_empty());
    assert!(
        replayed.iter().all(|seq| *seq > last_seq.saturating_sub(1)),
        "the replay resumes at the cursor: {replayed:?}"
    );
    assert!(replayed.windows(2).all(|pair| pair[0] < pair[1]));
    drop(replay);
    assert_eq!(harness.stub.main_calls(), 1, "no replay called the model");

    harness.stop().await;
}

/// Delete closes the generation while a subscriber is attached: the stream
/// ends with one `gap(deleted)` and EOF instead of waiting for a dead writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delete_during_a_subscription_ends_with_gap_and_eof() {
    let harness = harness().await;
    let logical = id("agent-p4-idle-delete-stream");
    let cwd = harness.cwd();
    harness
        .directory
        .create_session(create_command(&logical, &cwd, Some("subscribe")))
        .await
        .expect("create");

    let (status, _content_type, body) = stream_call(
        &harness.router,
        &format!("/v1/agents/sessions/{}/events", logical.as_str()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    harness
        .directory
        .delete_session(&logical)
        .await
        .expect("delete");
    let text = read_to_end(body, Duration::from_secs(5)).await;
    let gaps: Vec<Value> = frames(&text)
        .into_iter()
        .filter(|(event, _)| event == "gap")
        .map(|(_, value)| value)
        .collect();
    assert_eq!(gaps.len(), 1, "exactly one terminal gap: {text}");
    assert_eq!(gaps[0]["reason"], Value::String("deleted".to_owned()));
    assert_eq!(harness.directory.stats().entries, 0);

    harness.stop().await;
}

/// A deleted key's rebuild is a new generation with a new ACP session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_then_recreate_uses_a_new_generation() {
    let harness = harness().await;
    let logical = id("agent-p4-idle-recreate");
    let cwd = harness.cwd();
    let first = harness
        .directory
        .create_session(create_command(&logical, &cwd, Some("one")))
        .await
        .expect("create");
    harness
        .directory
        .delete_session(&logical)
        .await
        .expect("delete");
    assert_eq!(harness.directory.stats().entries, 0);

    let second = harness
        .directory
        .create_session(create_command(&logical, &cwd, Some("two")))
        .await
        .expect("recreate");
    assert!(second.created, "the rebuild creates a new session");
    assert_ne!(
        second.session.root_session_id,
        first.session.root_session_id
    );
    assert_eq!(harness.directory.stats().generations, 2);
    assert_eq!(harness.stub.main_calls(), 2);

    harness.stop().await;
}

/// The real default period is 300s: kept for one manual acceptance run only.
#[ignore = "waits the real 300s default idle period"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_default_idle_timeout_retires_once() {
    let harness = harness_with_idle(Duration::from_secs(300)).await;
    let logical = id("agent-p4-idle-real");
    let cwd = harness.cwd();
    harness
        .directory
        .create_session(create_command(&logical, &cwd, Some("real timeout")))
        .await
        .expect("create");
    assert_eq!(harness.stub.main_calls(), 1);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(330);
    loop {
        if harness.directory.stats().entries == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the default 300s idle period did not retire the host"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(harness.directory.stats().live, 0);

    let accepted = harness
        .directory
        .submit_input(
            &logical,
            user_input(&uuid(320), InputMode::Turn, "after the real timeout"),
        )
        .await
        .expect("the successor accepts the next turn");
    assert!(accepted.accepted);
    assert_eq!(harness.stub.main_calls(), 2);
    harness.stop().await;
}

// ── HTTP SSE helpers ────────────────────────────────────────────────────────

fn request(method: Method, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .expect("request")
}

async fn stream_call(router: &Router, uri: &str) -> (StatusCode, String, Body) {
    let response = router
        .clone()
        .oneshot(request(Method::GET, uri))
        .await
        .expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    (status, content_type, response.into_body())
}

async fn read_to_end(body: Body, within: Duration) -> String {
    let mut stream = body.into_data_stream();
    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => collected.push_str(&String::from_utf8_lossy(&chunk)),
            Ok(Some(Err(error))) => panic!("sse read failed: {error}"),
            Ok(None) => return collected,
            Err(_) => panic!("the subscription did not end within {within:?}: {collected:?}"),
        }
    }
}

fn frames(text: &str) -> Vec<(String, Value)> {
    text.split("\n\n")
        .filter_map(|block| {
            let mut event = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(name) = line.strip_prefix("event: ") {
                    event = Some(name.to_owned());
                } else if let Some(payload) = line.strip_prefix("data: ") {
                    data.push_str(payload);
                }
            }
            let value = serde_json::from_str(&data).ok()?;
            Some((event?, value))
        })
        .collect()
}
