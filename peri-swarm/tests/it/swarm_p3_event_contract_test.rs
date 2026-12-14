//! Swarm 65 P3 S3：统一事件管道的对外契约。
//!
//! 回放与实时只拼接一次（`stream.rs`）：显式 cursor 固定起点、按持久
//! `item.seq` 去重、滞后/删除以带原因的 `gap` 结束、未知内层帧原样透传。
//! 审批快照的**实时补发**需要活动宿主（`actor::service::service_test::
//! a_reconnect_after_the_pending_row_still_receives_the_current_snapshot`）；
//! 这里覆盖同一契约中不依赖模型宿主的半边：冷启动激活会结算孤儿审批，游标
//! 越过审批行也不会把已结算的动作重新广播成当前动作。
//!
//! ```sh
//! ulimit -n 4096
//! ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- \
//!     swarm_p3_event_contract
//! ```

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use futures::StreamExt as _;
use peri_swarm::actor::service::{ActorServiceConfig, LocalSessionDirectory, SessionFactory};
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{EventCursor, LogicalId, RawFrame, StreamEvent};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{
    InMemorySwarmService, ProductionSwarmService, ServiceConfig, SwarmService,
};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use serde_json::{json, Value};
use tower::ServiceExt as _;

use crate::swarm_fixture::ApprovalSeed;

const TOKEN: &str = "test-deployment-key";

struct Harness {
    router: Router,
    service: Arc<InMemorySwarmService>,
    _workspace: tempfile::TempDir,
}

fn harness(service_config: ServiceConfig) -> Harness {
    let workspace = tempfile::tempdir().expect("workspace");
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config = SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config");
    let service = Arc::new(InMemorySwarmService::in_memory(service_config));
    let router = build_router(AppState::new(service.clone(), Arc::new(config)));
    Harness {
        router,
        service,
        _workspace: workspace,
    }
}

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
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
    harness: &Harness,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let response = harness
        .router
        .clone()
        .oneshot(request(method, uri, body))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn json_call(
    harness: &Harness,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, text) = call(harness, method, uri, body).await;
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn stream_call(harness: &Harness, uri: &str) -> (StatusCode, String, Body) {
    let response = harness
        .router
        .clone()
        .oneshot(request(Method::GET, uri, None))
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

async fn create_session(harness: &Harness, logical_id: &str) {
    let (status, value) = json_call(
        harness,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": logical_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
}

async fn submit(harness: &Harness, logical_id: &str, text: &str) -> StatusCode {
    let (status, value) = json_call(
        harness,
        Method::POST,
        &format!("/v1/agents/sessions/{logical_id}/events"),
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": text })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    status
}

async fn item_seqs(harness: &Harness, logical_id: &str) -> Vec<u64> {
    let (status, page) = json_call(
        harness,
        Method::GET,
        &format!("/v1/agents/sessions/{logical_id}/items?order=asc&limit=100"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    page["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["seq"].as_u64())
        .collect()
}

/// A stateful SSE reader that keeps the body alive while the test drives it.
struct SseReader {
    stream: axum::body::BodyDataStream,
    text: String,
}

impl SseReader {
    fn new(body: Body) -> Self {
        Self {
            stream: body.into_data_stream(),
            text: String::new(),
        }
    }

    /// Read until `count` item frames were seen (or fail).
    async fn read_items(&mut self, count: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while item_seqs_of(&self.text).len() < count {
            let next = tokio::time::timeout_at(deadline, self.stream.next())
                .await
                .unwrap_or_else(|_| panic!("sse timeout at {count} items: {}", self.text))
                .unwrap_or_else(|| panic!("sse ended at {count} items: {}", self.text))
                .expect("sse chunk");
            self.text.push_str(&String::from_utf8_lossy(&next));
        }
    }

    /// Read until the named event appears (or fail).
    async fn read_until(&mut self, needle: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !self.text.contains(needle) {
            let next = tokio::time::timeout_at(deadline, self.stream.next())
                .await
                .unwrap_or_else(|_| panic!("sse timeout before {needle:?}: {}", self.text))
                .unwrap_or_else(|| panic!("sse ended before {needle:?}: {}", self.text))
                .expect("sse chunk");
            self.text.push_str(&String::from_utf8_lossy(&next));
        }
    }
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

/// Decode `(event name, data)` pairs from one SSE body.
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

fn item_seqs_of(text: &str) -> Vec<u64> {
    frames(text)
        .into_iter()
        .filter(|(event, _)| event == "item")
        .filter_map(|(_, value)| value["seq"].as_u64())
        .collect()
}

fn gaps(text: &str) -> Vec<Value> {
    frames(text)
        .into_iter()
        .filter(|(event, _)| event == "gap")
        .map(|(_, value)| value)
        .collect()
}

/// 显式 cursor 先回放持久行，再无缝接上实时事件：起点不被尾部覆盖，没有重复、
/// 没有缺口、没有 gap。
#[tokio::test]
async fn a_cursor_replays_the_backlog_then_joins_live_without_a_gap() {
    let harness = harness(ServiceConfig::default());
    create_session(&harness, "agent-p3-cursor").await;
    submit(&harness, "agent-p3-cursor", "first").await;
    let replayed = item_seqs(&harness, "agent-p3-cursor").await;
    assert!(!replayed.is_empty(), "the first turn persisted items");

    // Start before the first row: the whole log is a backlog, then live.
    let (status, content_type, body) = stream_call(
        &harness,
        "/v1/agents/sessions/agent-p3-cursor/events?afterSeq=0",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{content_type}");
    assert!(content_type.starts_with("text/event-stream"));
    let mut reader = SseReader::new(body);
    reader.read_items(replayed.len()).await;
    assert_eq!(
        item_seqs_of(&reader.text),
        replayed,
        "the replayed rows are exactly the persisted log"
    );

    // The live phase continues from the same cursor.
    let ((), status) = tokio::join!(
        reader.read_items(replayed.len() + 1),
        submit(&harness, "agent-p3-cursor", "second")
    );
    assert_eq!(status, StatusCode::ACCEPTED);
    let live = item_seqs_of(&reader.text);
    assert!(
        live.len() > replayed.len(),
        "the live turn followed the backlog: {live:?}"
    );
    assert_eq!(
        &live[..replayed.len()],
        replayed.as_slice(),
        "live delivery does not repeat the backlog"
    );
    let mut seen = live.clone();
    seen.dedup();
    assert_eq!(seen, live, "every item seq is delivered once: {live:?}");
    assert!(
        live.windows(2).all(|pair| pair[0] < pair[1]),
        "items stay in persisted order across the splice: {live:?}"
    );
    assert_eq!(
        live[replayed.len()],
        replayed.last().expect("backlog") + 1,
        "the live phase starts at the next persisted row"
    );
    assert!(
        gaps(&reader.text).is_empty(),
        "the splice has no gap: {}",
        reader.text
    );
}

/// 分页与回放是同一份投影：逐页读出的 item seq 序列等于同一 cursor 的 SSE 回放。
#[tokio::test]
async fn pagination_and_replay_agree_on_the_same_cursor() {
    let harness = harness(ServiceConfig::default());
    create_session(&harness, "agent-p3-pages").await;
    submit(&harness, "agent-p3-pages", "first").await;
    submit(&harness, "agent-p3-pages", "second").await;
    let all = item_seqs(&harness, "agent-p3-pages").await;
    assert!(all.len() >= 2, "two turns persisted rows: {all:?}");

    // Page through the items route two rows at a time.
    let mut paged = Vec::new();
    let mut after = 0;
    loop {
        let (status, page) = json_call(
            &harness,
            Method::GET,
            &format!("/v1/agents/sessions/agent-p3-pages/items?order=asc&limit=2&afterSeq={after}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let items = page["items"].as_array().expect("items").clone();
        if items.is_empty() {
            break;
        }
        for item in &items {
            paged.push(item["seq"].as_u64().expect("seq"));
        }
        after = paged.last().copied().expect("cursor");
        if page["hasMore"] == json!(false) {
            break;
        }
    }
    assert_eq!(paged, all, "pagination covers the log once, in order");

    // The same cursor replayed through SSE yields the same sequence.
    let (status, _, body) = stream_call(
        &harness,
        "/v1/agents/sessions/agent-p3-pages/events?afterSeq=0",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut reader = SseReader::new(body);
    reader.read_items(all.len()).await;
    assert_eq!(
        item_seqs_of(&reader.text),
        paged,
        "replay and pagination agree: {}",
        reader.text
    );
}

/// 删除会话时订阅收到明确的终止 gap（reason=deleted），随后 EOF；不是静默空流。
#[tokio::test]
async fn deleting_a_session_ends_the_stream_with_a_deleted_gap() {
    let harness = harness(ServiceConfig::default());
    create_session(&harness, "agent-p3-gap-delete").await;

    let (status, _, body) =
        stream_call(&harness, "/v1/agents/sessions/agent-p3-gap-delete/events").await;
    assert_eq!(status, StatusCode::OK);

    let (delete_status, deleted) = json_call(
        &harness,
        Method::DELETE,
        "/v1/agents/sessions/agent-p3-gap-delete",
        None,
    )
    .await;
    assert!(delete_status.is_success(), "{deleted}");

    let tail = read_to_end(body, Duration::from_secs(5)).await;
    let gaps = gaps(&tail);
    assert_eq!(gaps.len(), 1, "exactly one terminal gap: {tail}");
    assert_eq!(
        gaps[0]["reason"], "deleted",
        "the gap names the deletion: {tail}"
    );
    assert!(
        frames(&tail).iter().all(|(event, _)| event != "item"),
        "a delete does not replay the deleted log: {tail}"
    );
}

/// 慢读者只影响自己：收到一帧 gap（reason=lag）后结束；另一个读者收全 turn。
#[tokio::test]
async fn a_lagging_reader_gets_one_lag_gap_then_eof() {
    let harness = harness(ServiceConfig {
        // One turn (13 events) fits but three do not: the drained reader stays
        // current, the unpolled one lags by the third turn.
        channel_capacity: 32,
        max_subscriptions: 2,
        ..ServiceConfig::default()
    });
    create_session(&harness, "agent-p3-gap-lag").await;

    let (status, _, fast_body) =
        stream_call(&harness, "/v1/agents/sessions/agent-p3-gap-lag/events").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, slow_body) =
        stream_call(&harness, "/v1/agents/sessions/agent-p3-gap-lag/events").await;
    assert_eq!(status, StatusCode::OK);

    let mut fast = SseReader::new(fast_body);
    for turn in 0..3 {
        let text = format!("turn {turn}");
        let ((), status) = tokio::join!(
            fast.read_until("agent.session.idle"),
            submit(&harness, "agent-p3-gap-lag", &text)
        );
        assert_eq!(status, StatusCode::ACCEPTED);
    }
    assert!(
        fast.text.contains("event: item"),
        "the drained reader receives the turn: {}",
        fast.text
    );

    let slow_text = read_to_end(slow_body, Duration::from_secs(5)).await;
    let gaps = gaps(&slow_text);
    assert_eq!(gaps.len(), 1, "one gap for the lagging reader: {slow_text}");
    assert_eq!(gaps[0]["reason"], "lag", "{slow_text}");
    assert!(
        frames(&slow_text).iter().all(|(event, _)| event != "item"),
        "the lagging reader loses the dropped rows: {slow_text}"
    );
}

/// 未知内层帧经公共 SSE 原样到达；它不推进游标，也不终止流。
#[tokio::test]
async fn an_unknown_inner_frame_reaches_the_public_stream_verbatim() {
    let harness = harness(ServiceConfig::default());
    create_session(&harness, "agent-p3-raw").await;

    let (status, _, body) = stream_call(&harness, "/v1/agents/sessions/agent-p3-raw/events").await;
    assert_eq!(status, StatusCode::OK);
    let mut reader = SseReader::new(body);

    harness.service.broadcast_event(
        "agent-p3-raw",
        StreamEvent::Raw(RawFrame {
            event: "agent.session.future".to_owned(),
            id: Some(42),
            data: "{\"type\":\"agent.session.future\",\"payload\":true}".to_owned(),
        }),
    );
    reader.read_until("event: agent.session.future").await;
    let raw = reader
        .text
        .split("\n\n")
        .find(|block| block.contains("event: agent.session.future"))
        .expect("raw frame")
        .to_owned();
    assert!(
        raw.contains("data: {\"type\":\"agent.session.future\",\"payload\":true}"),
        "the payload is unchanged: {raw}"
    );
    assert!(raw.contains("id: 42"), "the frame keeps its id: {raw}");

    // The stream is still alive and still dedupes/advances on persisted rows.
    let ((), status) = tokio::join!(
        reader.read_items(1),
        submit(&harness, "agent-p3-raw", "after raw")
    );
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(item_seqs_of(&reader.text), vec![1], "{}", reader.text);
    assert!(gaps(&reader.text).is_empty(), "a raw frame is not a gap");
}

/// 冷启动激活会结算孤儿审批；从一个越过审批行的 cursor 重连，不会把它重新
/// 广播成当前动作。活动宿主的实时快照补发由 lib 用例覆盖（见文件头）。
#[tokio::test]
async fn a_cursor_after_an_approval_row_does_not_resurrect_the_action() {
    let logical = "agent-p3-approval";
    let root_session_id = "0192f0c5-0000-7000-8000-00000000dd01";
    let tmp = tempfile::tempdir().expect("tempdir");
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let seed = ApprovalSeed::new(logical, root_session_id, tmp.path());
    seed.apply(store.as_ref()).await.expect("approval seed");
    assert_eq!(
        store.swarm_last_seq(logical).await.expect("last seq"),
        1,
        "the opening approval row is the persisted tail"
    );

    let factory = SessionFactory::per_activation(
        Arc::clone(&store),
        ActorServiceConfig {
            settings_json: Some("{}".to_owned()),
            session_store_path: Some(tmp.path().join("threads.db")),
            ..ActorServiceConfig::cluster_closed()
        },
        None,
    );
    let directory = Arc::new(LocalSessionDirectory::new(factory, Arc::clone(&store)));
    let service = ProductionSwarmService::with_commands(Arc::clone(&store), None, directory);
    let logical_id = id(logical);

    // The cursor already passed the opening row: replay alone carries nothing.
    let subscription = service
        .subscribe(&logical_id, EventCursor::after(1))
        .await
        .expect("subscribe after the approval row");
    // Replay may reconstruct a `requires_action` frame from the settlement row,
    // but the current snapshot must be empty: no cursor position resurrects a
    // settled action.
    for event in subscription.backlog() {
        if let StreamEvent::Official(peri_swarm::domain::OfficialEvent::RequiresAction {
            session,
            ..
        }) = event
        {
            assert!(
                session.required_actions.is_empty(),
                "a cold generation has no answerable action to re-announce: {event:?}"
            );
        }
    }

    // The restart path settled the orphan before the replay window was read.
    let view = service
        .get_session(&logical_id)
        .await
        .expect("session view");
    assert!(
        view.required_actions.is_empty(),
        "the orphan action is not current: {:?}",
        view.required_actions
    );
    let settled = store
        .swarm_items_after(logical, 1, 10)
        .await
        .expect("items after the approval")
        .into_iter()
        .find(|row| row.payload["requestId"] == seed.request_id);
    assert_eq!(
        settled.expect("settlement row").payload["state"],
        "settled",
        "the orphan approval is settled before any reconnect"
    );
}
