//! Swarm 65 P3 S2：可失败预订阅与每会话订阅预算。
//!
//! 预订阅在 `create_session` 之前注册；它失败时必须返回 JSON（503），create
//! 不得运行，也不得交出一个“200 但立即关闭”的空流。预算按会话计数：第 N+1
//! 个订阅被拒绝，drop/半关闭/删除/慢读者结束都会归还名额，重连从游标补齐且
//! 不重复。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use futures::StreamExt as _;
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{LogicalId, SessionState};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, SwarmService};
use serde_json::{json, Value};
use tower::ServiceExt as _;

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

/// A JSON/text call: the whole response body is read before returning.
async fn call(
    harness: &Harness,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String, String) {
    let response = harness
        .router
        .clone()
        .oneshot(request(method, uri, body))
        .await
        .expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        content_type,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn json_call(
    harness: &Harness,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _content_type, text) = call(harness, method, uri, body).await;
    let value = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, value)
}

/// An SSE call: the body stays lazy so the test controls when it is polled.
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

async fn submit(harness: &Harness, logical_id: &str, text: &str) -> (StatusCode, Value) {
    json_call(
        harness,
        Method::POST,
        &format!("/v1/agents/sessions/{logical_id}/events"),
        Some(json!({ "inputId": uuid::Uuid::now_v7().to_string(), "text": text })),
    )
    .await
}

/// A stateful SSE reader: it keeps the body alive across turns and only
/// consumes chunks until the requested event name appears.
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

    async fn read_until(&mut self, needle: &str) {
        let start = self.text.len();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !self.text[start..].contains(needle) {
            let next = tokio::time::timeout_at(deadline, self.stream.next())
                .await
                .unwrap_or_else(|_| panic!("sse timeout before {needle:?}: {}", self.text))
                .unwrap_or_else(|| panic!("sse ended before {needle:?}: {}", self.text))
                .expect("sse chunk");
            self.text.push_str(&String::from_utf8_lossy(&next));
        }
    }

    async fn read_until_item(&mut self, seq: u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !item_seqs(&self.text).contains(&seq) {
            let next = tokio::time::timeout_at(deadline, self.stream.next())
                .await
                .unwrap_or_else(|_| panic!("sse timeout before item {seq}: {}", self.text))
                .unwrap_or_else(|| panic!("sse ended before item {seq}: {}", self.text))
                .expect("sse chunk");
            self.text.push_str(&String::from_utf8_lossy(&next));
        }
    }
}

/// Read an SSE body to its end; a stream that never ends fails the test.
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

fn item_seqs(text: &str) -> Vec<u64> {
    frames(text)
        .into_iter()
        .filter(|(event, _)| event == "item")
        .filter_map(|(_, value)| value["seq"].as_u64())
        .collect()
}

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

/// 预订阅失败：503 JSON、无 SSE 头、create 未运行；失败不占预算，重试可用。
#[tokio::test]
async fn a_failed_pre_subscribe_answers_503_json_and_never_creates() {
    let harness = harness(ServiceConfig {
        max_subscriptions: 1,
        ..ServiceConfig::default()
    });
    let logical = id("agent-p3-pre-subscribe");
    let held = harness
        .service
        .open_stream(&logical)
        .await
        .expect("the session budget holds one slot");

    let (status, content_type, text) = call(
        &harness,
        Method::POST,
        "/v1/agents/sessions",
        Some(json!({ "logicalId": "agent-p3-pre-subscribe", "stream": true })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert!(
        content_type.starts_with("application/json"),
        "a failed pre-subscribe is JSON, not SSE: {content_type:?}"
    );
    let value: Value = serde_json::from_str(&text).expect("json body");
    assert_eq!(value["error"]["code"], "upstream_unavailable");
    assert_eq!(
        value["error"]["details"]["reason"],
        "subscription_budget_exhausted"
    );

    // The create really did not run: no session row exists.
    let (get_status, _) = json_call(
        &harness,
        Method::GET,
        "/v1/agents/sessions/agent-p3-pre-subscribe",
        None,
    )
    .await;
    assert_eq!(get_status, StatusCode::NOT_FOUND);

    // The rejected registration owns no channel: one free slot is enough.
    drop(held);
    let retry = harness
        .router
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/agents/sessions",
            Some(json!({ "logicalId": "agent-p3-pre-subscribe", "stream": true })),
        ))
        .await
        .expect("response");
    assert_eq!(
        retry.status(),
        StatusCode::OK,
        "the retry registers and creates"
    );
}

/// 预算按会话计数：第 N+1 个 503，drop 一个后成功，另一个会话不受影响。
#[tokio::test]
async fn the_budget_is_per_session_and_a_drop_releases_the_slot() {
    let harness = harness(ServiceConfig {
        max_subscriptions: 2,
        ..ServiceConfig::default()
    });
    create_session(&harness, "agent-p3-budget-a").await;
    create_session(&harness, "agent-p3-budget-b").await;
    let a = id("agent-p3-budget-a");
    let b = id("agent-p3-budget-b");

    let first = harness.service.open_stream(&a).await.expect("first");
    let second = harness.service.open_stream(&a).await.expect("second");
    let error = harness
        .service
        .open_stream(&a)
        .await
        .expect_err("the third registration exceeds the budget");
    assert_eq!(
        error.details()["reason"],
        json!("subscription_budget_exhausted")
    );
    // Per session: another key still has its own budget.
    harness
        .service
        .open_stream(&b)
        .await
        .expect("another session's budget is independent");

    // The HTTP subscribe path reports the same 503 before sending SSE headers.
    let (status, content_type, text) = call(
        &harness,
        Method::GET,
        "/v1/agents/sessions/agent-p3-budget-a/events",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert!(content_type.starts_with("application/json"));

    drop(first);
    let replacement = harness
        .service
        .open_stream(&a)
        .await
        .expect("dropping a subscription returns its slot");
    drop((second, replacement));
    harness
        .service
        .open_stream(&a)
        .await
        .expect("both slots are free again");
}

/// 慢读者只影响自己：收到一帧 gap 后结束；另一个读者收全，turn 继续完成。
///
/// 每个 turn 的事件数（13）小于通道容量（32），大于 1/3 容量，所以按 turn
/// 轮询的读者不会落后，而完全不再轮询的读者在第三个 turn 后必然 Lagged。
#[tokio::test]
async fn a_slow_reader_gets_one_gap_and_ends_while_the_turn_completes() {
    let harness = harness(ServiceConfig {
        channel_capacity: 32,
        max_subscriptions: 2,
        ..ServiceConfig::default()
    });
    create_session(&harness, "agent-p3-slow").await;

    let (status, content_type, fast_body) =
        stream_call(&harness, "/v1/agents/sessions/agent-p3-slow/events").await;
    assert_eq!(status, StatusCode::OK, "{content_type}");
    assert!(content_type.starts_with("text/event-stream"));
    let (status, content_type, slow) =
        stream_call(&harness, "/v1/agents/sessions/agent-p3-slow/events").await;
    assert_eq!(status, StatusCode::OK, "{content_type}");

    // The fast reader is drained between turns; the slow one is never polled.
    let mut fast = SseReader::new(fast_body);
    for turn in 0..3 {
        let text = format!("turn {turn}");
        let ((), (submit_status, submit_value)) = tokio::join!(
            fast.read_until("agent.session.idle"),
            submit(&harness, "agent-p3-slow", &text)
        );
        assert_eq!(submit_status, StatusCode::ACCEPTED, "{submit_value}");
    }
    assert!(
        fast.text.contains("event: item"),
        "the polled reader receives items: {}",
        fast.text
    );
    assert_eq!(
        fast.text.matches("event: agent.session.idle").count(),
        3,
        "the polled reader sees every turn terminal: {}",
        fast.text
    );

    let slow_text = read_to_end(slow, Duration::from_secs(5)).await;
    let slow_frames = frames(&slow_text);
    assert_eq!(
        slow_frames
            .iter()
            .filter(|(event, _)| event == "gap")
            .count(),
        1,
        "a lagging reader receives exactly one gap: {slow_text}"
    );
    assert!(
        slow_frames.iter().all(|(event, _)| event != "item"),
        "the lagging reader loses the dropped items: {slow_text}"
    );

    // The turn is unaffected: it completed and the session is idle.
    let view = harness
        .service
        .get_session(&id("agent-p3-slow"))
        .await
        .expect("session view");
    assert_eq!(view.state, SessionState::Idle);

    // Both streams ended on their own; their budget slots are free.
    harness
        .service
        .open_stream(&id("agent-p3-slow"))
        .await
        .expect("slow stream released its slot");
    harness
        .service
        .open_stream(&id("agent-p3-slow"))
        .await
        .expect("fast stream released its slot");
}

/// 客户端丢弃 SSE body（半关闭/订阅取消）后名额立即归还，无遗留接收端。
#[tokio::test]
async fn dropping_the_sse_body_releases_the_subscription_slot() {
    let harness = harness(ServiceConfig {
        max_subscriptions: 1,
        ..ServiceConfig::default()
    });
    create_session(&harness, "agent-p3-half-close").await;

    let (status, _, first) =
        stream_call(&harness, "/v1/agents/sessions/agent-p3-half-close/events").await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, text) = call(
        &harness,
        Method::GET,
        "/v1/agents/sessions/agent-p3-half-close/events",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");

    drop(first);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        tokio::task::yield_now().await;
        let (status, _content_type, body) =
            stream_call(&harness, "/v1/agents/sessions/agent-p3-half-close/events").await;
        if status == StatusCode::OK {
            drop(body);
            break;
        }
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "unexpected subscribe response"
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "a dropped SSE body must release its slot"
        );
    }
}

/// 删除会话会明确结束订阅（EOF），并归还预算；重连得到 404。
#[tokio::test]
async fn deleting_a_session_ends_the_stream_and_a_reconnect_is_unknown() {
    let harness = harness(ServiceConfig {
        max_subscriptions: 1,
        ..ServiceConfig::default()
    });
    create_session(&harness, "agent-p3-delete").await;

    let (status, _, body) =
        stream_call(&harness, "/v1/agents/sessions/agent-p3-delete/events").await;
    assert_eq!(status, StatusCode::OK);

    let (delete_status, deleted) = json_call(
        &harness,
        Method::DELETE,
        "/v1/agents/sessions/agent-p3-delete",
        None,
    )
    .await;
    assert!(delete_status.is_success(), "{deleted}");

    let tail = read_to_end(body, Duration::from_secs(5)).await;
    assert!(
        tail.is_empty() || frames(&tail).iter().all(|(event, _)| event != "item"),
        "delete ends the stream, it does not replay items: {tail}"
    );

    let (status, _) = json_call(
        &harness,
        Method::GET,
        "/v1/agents/sessions/agent-p3-delete/events",
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a reconnect sees an unknown session"
    );
    // The deleted generation released its slot (a pre-subscribe allocates a new one).
    harness
        .service
        .open_stream(&id("agent-p3-delete"))
        .await
        .expect("delete released the subscription budget");
}

/// 重连从游标补齐：只收到游标之后的新 item，没有重复。
#[tokio::test]
async fn a_reconnect_from_a_cursor_replays_without_duplicates() {
    let harness = harness(ServiceConfig {
        max_subscriptions: 1,
        ..ServiceConfig::default()
    });
    create_session(&harness, "agent-p3-reconnect").await;
    let (status, value) = submit(&harness, "agent-p3-reconnect", "first").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    let (items_status, page) = json_call(
        &harness,
        Method::GET,
        "/v1/agents/sessions/agent-p3-reconnect/items?order=asc",
        None,
    )
    .await;
    assert_eq!(items_status, StatusCode::OK, "{page}");
    let cursor = page["items"]
        .as_array()
        .and_then(|items| items.last())
        .and_then(|item| item["seq"].as_u64())
        .expect("the first turn persisted one item");

    let (status, _, body) = stream_call(
        &harness,
        &format!("/v1/agents/sessions/agent-p3-reconnect/events?afterSeq={cursor}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut reader = SseReader::new(body);
    let ((), (status, value)) = tokio::join!(
        reader.read_until_item(cursor + 1),
        submit(&harness, "agent-p3-reconnect", "second")
    );
    assert_eq!(status, StatusCode::ACCEPTED, "{value}");
    assert_eq!(
        item_seqs(&reader.text),
        vec![cursor + 1],
        "the reconnect starts after the cursor and does not repeat it: {}",
        reader.text
    );
    drop(reader);
    harness
        .service
        .open_stream(&id("agent-p3-reconnect"))
        .await
        .expect("the reconnect stream released its slot");
}
