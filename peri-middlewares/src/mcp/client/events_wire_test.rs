//! MCP Events 扩展的线路级回归（生产 client + 行级假 server）。
//!
//! 覆盖 `docs/reference/mcp-ecosystem.md` §5.6 的线路语义：
//! 1. poll 端到端：`events/list` 发现 → 两轮 `events/poll`（第二轮带上一轮 cursor）
//!    → 事件进入会话 inbox、重复 `eventId` 只投一次、状态文件 cursor 前进；
//! 2. stream 端到端：`active` / `event` / `heartbeat` 按 `_meta.subscriptionId`
//!    分流到该流（含「注册前到达」竞态）、最终结果按优雅结束处理；
//! 3. 不越界：server 未声明 events 时整个会话零 `events/*` 请求；
//! 4. 停止点：`stop_events` 收口循环任务后不再产生新的 poll 请求。

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::task::JoinHandle;

use super::events::state::{EventCursorState, EventStateKey, McpEventStateStore};
use super::events::EVENTS_EXTENSION_ID;
use super::McpClientPool;
use super::McpServiceWrapper;
use crate::mcp::client;
use crate::mcp::task_scope::McpTaskOwner;
use crate::mcp::transport::TransportKind;
use peri_acp_types::mcp::McpSubscriptionPort;
use peri_acp_types::plugin::{
    McpEventDelivery, McpEventSubscriptionConfig, McpEventsConfig, McpServerConfig,
};
use peri_acp_types::session::{MessageQueue, QueuedPayload, SessionInbox};

const SERVER: &str = "inbox";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);

// ─── 假 server ────────────────────────────────────────────────────────────────

#[derive(Clone, Default)]
struct Script {
    /// `server/discover` 的 `capabilities.extensions`；`None` = 未声明任何扩展。
    extensions: Option<Value>,
    /// `events/list` 的 descriptor 数组（单页）。
    descriptors: Vec<Value>,
    /// `events/poll` 的响应脚本；用完后重复最后一条。
    poll_results: Vec<Value>,
    /// `events/stream` 的响应脚本：先写这些通知，再写最终结果。
    stream_frames: Vec<Value>,
    /// 第二次及以后 `events/stream` 的通知脚本；缺省复用 `stream_frames`。
    stream_frames_followup: Option<Vec<Value>>,
    /// 首次 `events/stream` 以 JSON-RPC error 结束（模拟断流），之后正常返回结果。
    stream_error_on_first: bool,
    /// 保持 `events/stream` 打开（不回最终结果），用于停止点 / 取消断言。
    stream_hold: bool,
}

#[derive(Default)]
struct ServerLog {
    /// 收到的 `(method, params)`，按到达顺序。
    requests: Vec<(String, Value)>,
    /// 收到的 `(method, id)`；用于把取消通知与长请求对应起来。
    request_ids: Vec<(String, Value)>,
    /// 无顶层 `id` 的通知（例如 `notifications/cancelled`）。
    notifications: Vec<(String, Value)>,
}

impl ServerLog {
    fn methods(&self, prefix: &str) -> Vec<String> {
        self.requests
            .iter()
            .filter(|(method, _)| method.starts_with(prefix))
            .map(|(method, _)| method.clone())
            .collect()
    }

    fn poll_params(&self) -> Vec<Value> {
        self.requests
            .iter()
            .filter(|(method, _)| method == "events/poll")
            .map(|(_, params)| params.clone())
            .collect()
    }

    fn stream_params(&self) -> Vec<Value> {
        self.requests
            .iter()
            .filter(|(method, _)| method == "events/stream")
            .map(|(_, params)| params.clone())
            .collect()
    }

    fn stream_id(&self) -> Option<Value> {
        self.request_ids
            .iter()
            .find(|(method, _)| method == "events/stream")
            .map(|(_, id)| id.clone())
    }

    fn cancelled_request_ids(&self) -> Vec<Value> {
        self.notifications
            .iter()
            .filter(|(method, _)| method == "notifications/cancelled")
            .map(|(_, params)| params["requestId"].clone())
            .collect()
    }
}

#[derive(Default)]
struct Drained {
    poll: Vec<Value>,
    stream: Vec<Value>,
    diagnostics: Vec<String>,
}

fn spawn_fake_server(
    server_io: DuplexStream,
    script: Script,
    log: Arc<Mutex<ServerLog>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut lines = BufReader::new(read).lines();
        let mut poll_index = 0usize;
        let mut stream_index = 0usize;
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let method = request["method"].as_str().unwrap_or_default().to_string();
            let params = request.get("params").cloned().unwrap_or(Value::Null);
            let Some(id) = request.get("id").cloned() else {
                log.lock().notifications.push((method, params));
                continue;
            };
            log.lock().requests.push((method.clone(), params));
            log.lock().request_ids.push((method.clone(), id.clone()));
            let mut frames: Vec<Value> = Vec::new();
            let mut delay_before_response = false;
            let response: Option<Value> = match method.as_str() {
                "server/discover" => {
                    let mut capabilities = json!({"tools": {}});
                    if let Some(extensions) = script.extensions.clone() {
                        capabilities["extensions"] = extensions;
                    }
                    Some(json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": {
                            "resultType": "complete",
                            "supportedVersions": ["2026-07-28"],
                            "capabilities": capabilities,
                            "serverInfo": {"name": "events-fixture", "version": "1"},
                            "ttlMs": 0,
                            "cacheScope": "private"
                        }
                    }))
                }
                "events/list" => Some(json!({
                    "jsonrpc": "2.0", "id": id,
                    "result": {"resultType": "complete", "events": script.descriptors}
                })),
                "events/poll" => {
                    let result = script
                        .poll_results
                        .get(poll_index)
                        .or_else(|| script.poll_results.last())
                        .cloned()
                        .unwrap_or_else(|| json!({"events": [], "cursor": null, "truncated": false, "hasMore": false}));
                    poll_index += 1;
                    let mut result = result;
                    result["resultType"] = json!("complete");
                    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
                }
                "events/stream" => {
                    let first = stream_index == 0;
                    stream_index += 1;
                    let frames_source = if first {
                        script.stream_frames.clone()
                    } else {
                        script
                            .stream_frames_followup
                            .clone()
                            .unwrap_or_else(|| script.stream_frames.clone())
                    };
                    for frame in &frames_source {
                        let mut frame = frame.clone();
                        // 每条通知都带父请求 id（规范的相关性键）。
                        frame["params"]["_meta"] =
                            json!({"io.modelcontextprotocol/subscriptionId": id});
                        frames.push(frame);
                    }
                    if script.stream_hold {
                        None
                    } else if first && script.stream_error_on_first {
                        // 让已写出的通知先被 client 分发，再结束会话：否则「断流时
                        // cursor 已推进」这一前提取决于响应与通知的调度顺序。
                        delay_before_response = true;
                        Some(json!({
                            "jsonrpc": "2.0", "id": id,
                            "error": {"code": -32603, "message": "stream lost"}
                        }))
                    } else {
                        Some(json!({
                            "jsonrpc": "2.0", "id": id,
                            "result": {"resultType": "complete"}
                        }))
                    }
                }
                _ => Some(json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "method not found"}
                })),
            };
            for frame in frames {
                if write
                    .write_all(format!("{frame}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
            if let Some(response) = response {
                if delay_before_response {
                    peri_time::sleep(Duration::from_millis(150)).await;
                }
                if write
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    })
}

fn descriptor(name: &str) -> Value {
    json!({
        "name": name,
        "description": format!("{name} fixture"),
        "delivery": ["poll", "push"],
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        "payloadSchema": {"type": "object"}
    })
}

fn occurrence(event_id: &str, name: &str, cursor: Option<&str>) -> Value {
    json!({
        "eventId": event_id,
        "name": name,
        "timestamp": "2026-02-19T15:30:00Z",
        "data": {"subject": format!("payload-{event_id}")},
        "cursor": cursor,
    })
}

// ─── 客户端夹具 ───────────────────────────────────────────────────────────────

struct Fixture {
    pool: Arc<McpClientPool>,
    service: McpServiceWrapper,
    inbox: SessionInbox,
    log: Arc<Mutex<ServerLog>>,
    server_task: JoinHandle<()>,
    // 任务所有者必须活得比 pool 长：pool 只持 Weak。
    _owner: McpTaskOwner,
}

impl Fixture {
    async fn connect(script: Script) -> Self {
        let (client_io, server_io) = tokio::io::duplex(32 * 1024);
        let log = Arc::new(Mutex::new(ServerLog::default()));
        let server_task = spawn_fake_server(server_io, script, Arc::clone(&log));

        let (owner, spawner) = McpTaskOwner::new();
        let mut pool = McpClientPool::new_pending_with_spawner(spawner);
        // 隔离状态目录：绝不落到真实 `~/.peri`。
        pool.events_state = McpEventStateStore::isolated_for_test();
        pool.configs.write().insert(
            SERVER.to_string(),
            McpServerConfig {
                events: None,
                command: Some("inbox-mcp".to_string()),
                args: None,
                env: None,
                url: None,
                headers: None,
                oauth: None,
                disabled: None,
                dynamic: false,
                subscriptions: None,
                system_mcp: None,
                system_mcp_tools: None,
                system_mcp_timeout: None,
                defer_loading: None,
                workspace_path: None,
                x_registry: None,
                source: None,
                allowed_tools: None,
            },
        );
        let pool = Arc::new(pool);
        let inbox = SessionInbox::new(Arc::new(MessageQueue::new()));
        pool.register_inbox("session", inbox.handle());
        let service =
            client::serve_client_auto_for_server(client_io, &pool, SERVER, HANDSHAKE_TIMEOUT)
                .await
                .expect("握手不得超时")
                .expect("握手不得失败");
        Self {
            pool,
            service,
            inbox,
            log,
            server_task,
            _owner: owner,
        }
    }

    async fn setup(&self, config: &McpEventsConfig, kind: TransportKind) {
        client::setup_events(&self.pool, &self.service, SERVER, config, kind).await;
    }

    /// 一次取空 inbox，按投递方式分组；诊断（无 `delivery` 元数据）单列。
    fn drain_classified(&self) -> Drained {
        let mut drained = Drained::default();
        for message in self.inbox.queue_for_test().drain_all_sync() {
            let QueuedPayload::SystemReminder(reminder) = &message.payload else {
                continue;
            };
            let reminder = reminder.as_reminder();
            let entry = json!({
                "kind": reminder.kind,
                "event": reminder.metadata["event"],
                "event_id": reminder.metadata["event_id"],
                "body": reminder.body,
            });
            // 只有事件投递带 `delivery` 分流语义；缺口 / 终止 / 跳过都是诊断。
            let is_occurrence = reminder.kind == "mcp_event_occurrence";
            match reminder.metadata["delivery"].as_str() {
                Some("poll") if is_occurrence => drained.poll.push(entry),
                Some("stream") if is_occurrence => drained.stream.push(entry),
                _ => drained.diagnostics.push(reminder.kind.clone()),
            }
        }
        drained
    }

    fn state(&self, event: &str, arguments: Option<&Value>) -> Option<EventCursorState> {
        // 与 `transport_identity` 一致：stdio 的 command + argv 以 JSON 编码。
        let key = EventStateKey::new(SERVER, "stdio:[\"inbox-mcp\",[]]", event, arguments);
        self.pool.events_state.load(&key)
    }

    async fn close(mut self) {
        self.pool.stop_events(SERVER).await;
        let _ = self.service.close_with_timeout(CLOSE_TIMEOUT).await;
        let _ = self.server_task.await;
    }
}

fn subscription(name: &str, delivery: McpEventDelivery) -> McpEventSubscriptionConfig {
    McpEventSubscriptionConfig {
        name: name.to_string(),
        arguments: None,
        delivery,
        max_events: Some(5),
        min_poll_interval_ms: Some(100),
        max_age_ms: Some(60_000),
        kind: None,
    }
}

fn events_config(subscriptions: Vec<McpEventSubscriptionConfig>) -> McpEventsConfig {
    McpEventsConfig { subscriptions }
}

fn events_extensions() -> Value {
    json!({EVENTS_EXTENSION_ID: {"listChanged": false}})
}

/// 轮询等待某个条件成立（真实时钟），超时即失败。
async fn wait_for<F: FnMut() -> bool>(mut condition: F, timeout: Duration, what: &str) {
    let deadline = peri_time::Instant::now() + timeout;
    while peri_time::Instant::now() < deadline {
        if condition() {
            return;
        }
        peri_time::sleep(Duration::from_millis(20)).await;
    }
    panic!("等待超时: {what}");
}

// ─── T1：poll + stream 端到端 ────────────────────────────────────────────────

#[tokio::test]
async fn poll_and_stream_deliver_events_and_advance_cursors() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("email.received"), descriptor("incident.created")],
        poll_results: vec![
            json!({
                "events": [occurrence("evt_1", "email.received", Some("c1"))],
                "cursor": "c1",
                "truncated": false,
                "hasMore": true,
                "nextPollMs": 60_000
            }),
            json!({
                "events": [
                    occurrence("evt_2", "email.received", Some("c2")),
                    occurrence("evt_1", "email.received", Some("c2"))
                ],
                "cursor": "c2",
                "truncated": false,
                "hasMore": false,
                "nextPollMs": 600_000
            }),
        ],
        stream_frames: vec![
            json!({"jsonrpc": "2.0", "method": "notifications/events/active",
                   "params": {"cursor": "s1", "truncated": false, "heartbeatMs": 15_000}}),
            json!({"jsonrpc": "2.0", "method": "notifications/events/event",
                   "params": occurrence("evt_s1", "incident.created", Some("s2"))}),
            json!({"jsonrpc": "2.0", "method": "notifications/events/heartbeat",
                   "params": {"cursor": "s3"}}),
            // `error` 只表示单条事件失败：流保持，不得据此重连或结束订阅。
            json!({"jsonrpc": "2.0", "method": "notifications/events/error",
                   "params": {"error": {"code": -32603, "message": "UpstreamError"}}}),
        ],
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    fixture
        .setup(
            &events_config(vec![
                subscription("email.received", McpEventDelivery::Poll),
                subscription("incident.created", McpEventDelivery::Stream),
            ]),
            TransportKind::Stdio,
        )
        .await;

    wait_for(
        || fixture.log.lock().poll_params().len() >= 2,
        Duration::from_secs(3),
        "第二轮 events/poll",
    )
    .await;

    let poll_params = fixture.log.lock().poll_params();
    assert_eq!(
        poll_params[0].get("cursor"),
        None,
        "首轮不得带 cursor（缺失 ≡ null）"
    );
    assert_eq!(poll_params[0]["name"], "email.received");
    assert_eq!(poll_params[0]["maxEvents"], 5);
    assert_eq!(poll_params[0]["maxAgeMs"], 60_000);
    assert_eq!(
        poll_params[1]["cursor"], "c1",
        "第二轮必须带上上一轮响应给出的 cursor"
    );

    // 状态落盘严格晚于投递：等两个 cursor 到位再一次性取空 inbox，
    // 避免等待循环把另一条订阅刚投递的消息提前丢弃。
    wait_for(
        || {
            fixture
                .state("email.received", None)
                .and_then(|state| state.cursor)
                .as_deref()
                == Some("c2")
        },
        Duration::from_secs(3),
        "poll cursor 前进到 c2",
    )
    .await;
    wait_for(
        || {
            fixture
                .state("incident.created", None)
                .and_then(|state| state.cursor)
                .as_deref()
                == Some("s3")
        },
        Duration::from_secs(3),
        "stream heartbeat cursor 前进到 s3",
    )
    .await;

    let drained = fixture.drain_classified();
    assert_eq!(
        drained.poll.len(),
        2,
        "两轮 poll 共两条新事件（重复 id 不投）"
    );
    assert_eq!(drained.poll[0]["event_id"], "evt_1");
    assert_eq!(drained.poll[1]["event_id"], "evt_2");
    // stream 通知可能早于 register 到达：路由器必须先缓存再收养。
    assert_eq!(drained.stream.len(), 1, "stream 只投递一条事件");
    assert_eq!(drained.stream[0]["event_id"], "evt_s1");
    assert!(
        drained.stream[0]["body"]
            .as_str()
            .unwrap()
            .contains("外部不可信数据"),
        "payload 必须标注为不可信数据"
    );
    assert_eq!(
        fixture.log.lock().methods("events/stream").len(),
        1,
        "通知 error 不得触发重连，最终结果按优雅结束"
    );
    assert!(
        !drained
            .diagnostics
            .iter()
            .any(|kind| kind == "mcp_events_terminated"),
        "error 不是 terminated：{:?}",
        drained.diagnostics
    );

    let poll_state = fixture
        .state("email.received", None)
        .expect("poll cursor 必须落盘");
    assert!(poll_state.recent.contains("evt_1"));
    assert!(poll_state.recent.contains("evt_2"));

    fixture.close().await;
}

// ─── T2：不声明扩展 ⇒ 零 events 请求 ────────────────────────────────────────

#[tokio::test]
async fn server_without_events_extension_never_sees_events_requests() {
    let script = Script {
        extensions: None,
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    fixture
        .setup(
            &events_config(vec![subscription("email.received", McpEventDelivery::Poll)]),
            TransportKind::Stdio,
        )
        .await;
    peri_time::sleep(Duration::from_millis(200)).await;

    assert!(
        fixture.log.lock().methods("events/").is_empty(),
        "未声明扩展时 MUST NOT 发 events/*：{:?}",
        fixture.log.lock().requests
    );
    let drained = fixture.drain_classified();
    assert!(drained.poll.is_empty());
    assert!(drained.stream.is_empty());
    assert_eq!(
        drained.diagnostics,
        vec!["mcp_events_skipped".to_string()],
        "必须有且只有一条跳过诊断"
    );

    fixture.close().await;
}

// ─── T3：HTTP 传输与空配置都不发请求 ────────────────────────────────────────

#[tokio::test]
async fn http_transport_and_empty_configuration_are_skipped_without_requests() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("email.received")],
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;

    fixture
        .setup(
            &events_config(vec![subscription("email.received", McpEventDelivery::Poll)]),
            TransportKind::Http,
        )
        .await;
    peri_time::sleep(Duration::from_millis(100)).await;
    assert!(
        fixture.log.lock().methods("events/").is_empty(),
        "HTTP 上缺 Mcp-Name 头，v1 不得发任何 events/*"
    );

    fixture
        .setup(&events_config(Vec::new()), TransportKind::Stdio)
        .await;
    peri_time::sleep(Duration::from_millis(100)).await;
    assert!(
        fixture.log.lock().methods("events/").is_empty(),
        "空配置零请求"
    );

    fixture.close().await;
}

// ─── T4：停止点收口循环任务 ─────────────────────────────────────────────────

#[tokio::test]
async fn stop_events_halts_the_poll_loop() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("email.received")],
        // 永远 hasMore ⇒ 循环每 100ms 续拉一次，便于观察停止。
        poll_results: vec![json!({
            "events": [],
            "cursor": "c",
            "truncated": false,
            "hasMore": true
        })],
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    fixture
        .setup(
            &events_config(vec![subscription("email.received", McpEventDelivery::Poll)]),
            TransportKind::Stdio,
        )
        .await;
    wait_for(
        || fixture.log.lock().poll_params().len() >= 2,
        Duration::from_secs(3),
        "poll 循环起步",
    )
    .await;

    fixture.pool.stop_events(SERVER).await;
    let stopped_at = fixture.log.lock().poll_params().len();
    peri_time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        fixture.log.lock().poll_params().len(),
        stopped_at,
        "stop_events 之后不得再产生 poll 请求"
    );

    fixture.close().await;
}

// ─── T5：订阅终止通知不重连 ─────────────────────────────────────────────────

#[tokio::test]
async fn terminated_stream_is_not_reconnected() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("incident.created")],
        stream_frames: vec![
            json!({"jsonrpc": "2.0", "method": "notifications/events/active",
                   "params": {"cursor": null, "truncated": true, "heartbeatMs": 15_000}}),
            json!({"jsonrpc": "2.0", "method": "notifications/events/terminated",
                   "params": {"error": {"code": -32024, "message": "Forbidden"}}}),
        ],
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    fixture
        .setup(
            &events_config(vec![subscription(
                "incident.created",
                McpEventDelivery::Stream,
            )]),
            TransportKind::Stdio,
        )
        .await;
    peri_time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        fixture.log.lock().methods("events/stream").len(),
        1,
        "terminated 之后不得重连"
    );
    let drained = fixture.drain_classified();
    assert!(drained.stream.is_empty(), "terminated 前没有事件");
    assert!(
        drained
            .diagnostics
            .iter()
            .any(|kind| kind == "mcp_events_truncated"),
        "active.truncated 必须给出缺口诊断: {:?}",
        drained.diagnostics
    );
    assert!(
        drained
            .diagnostics
            .iter()
            .any(|kind| kind == "mcp_events_terminated"),
        "terminated 必须给出终止诊断: {:?}",
        drained.diagnostics
    );
    assert_eq!(
        fixture.inbox.queue_for_test().drain_all_sync().len(),
        0,
        "不再产生事件"
    );

    fixture.close().await;
}

// ─── T6：停止路径显式取消长请求 ─────────────────────────────────────────────

#[tokio::test]
async fn stream_stop_sends_cancellation_for_the_long_request() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("incident.created")],
        stream_frames: vec![json!({
            "jsonrpc": "2.0", "method": "notifications/events/active",
            "params": {"cursor": "s1", "truncated": false, "heartbeatMs": 30_000}
        })],
        // 不回最终结果：长请求保持打开，停止时必须显式取消。
        stream_hold: true,
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    fixture
        .setup(
            &events_config(vec![subscription(
                "incident.created",
                McpEventDelivery::Stream,
            )]),
            TransportKind::Stdio,
        )
        .await;
    wait_for(
        || !fixture.log.lock().stream_params().is_empty(),
        Duration::from_secs(3),
        "events/stream 打开",
    )
    .await;
    let stream_id = fixture
        .log
        .lock()
        .stream_id()
        .expect("必须记录 stream 请求 id");

    // 生命周期停止点先清路由（与 `stop_events` 同一信号）：流任务观察到接收端
    // 关闭后必须显式发 `notifications/cancelled`（drop 不会发）。
    fixture.pool.events_router.clear_server(SERVER);
    wait_for(
        || {
            fixture
                .log
                .lock()
                .cancelled_request_ids()
                .contains(&stream_id)
        },
        Duration::from_secs(2),
        "notifications/cancelled 携带 events/stream 的请求 id",
    )
    .await;

    fixture.close().await;
}

// ─── T7：断流后用最后 cursor 重连 ───────────────────────────────────────────

#[tokio::test]
async fn dead_stream_reconnects_with_the_last_cursor() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("incident.created")],
        stream_frames: vec![
            json!({"jsonrpc": "2.0", "method": "notifications/events/active",
                   "params": {"cursor": "s1", "truncated": false, "heartbeatMs": 15_000}}),
            json!({"jsonrpc": "2.0", "method": "notifications/events/heartbeat",
                   "params": {"cursor": "s2"}}),
        ],
        stream_frames_followup: Some(vec![json!({
            "jsonrpc": "2.0", "method": "notifications/events/active",
            "params": {"cursor": "s2", "truncated": false, "heartbeatMs": 15_000}
        })]),
        // 首次以 JSON-RPC error 结束 ⇒ 断流；重连沿用最后 cursor。
        stream_error_on_first: true,
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    fixture
        .setup(
            &events_config(vec![subscription(
                "incident.created",
                McpEventDelivery::Stream,
            )]),
            TransportKind::Stdio,
        )
        .await;
    wait_for(
        || fixture.log.lock().stream_params().len() >= 2,
        Duration::from_secs(5),
        "断流后第二次 events/stream",
    )
    .await;

    let opens = fixture.log.lock().stream_params();
    assert!(
        opens[0].get("cursor").is_none(),
        "首次不得带 cursor（缺失 ≡ null）"
    );
    assert_eq!(opens[1]["cursor"], "s2", "重连必须带上最后观察到的 cursor");
    let stream_id = fixture
        .log
        .lock()
        .stream_id()
        .expect("必须记录 stream 请求 id");
    let cancelled = fixture.log.lock().cancelled_request_ids();
    assert!(
        cancelled.contains(&stream_id),
        "断流后旧长请求同样要显式取消: {cancelled:?}"
    );

    fixture.close().await;
}

// ─── T8：cursor:null 不持久化、后续不再带 cursor ────────────────────────────

#[tokio::test]
async fn null_poll_cursor_is_never_persisted_or_replayed() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("email.received")],
        poll_results: vec![
            json!({
                "events": [],
                "cursor": null,
                "truncated": false,
                "hasMore": true,
                "nextPollMs": 60_000
            }),
            json!({
                "events": [occurrence("evt_n1", "email.received", None)],
                "cursor": null,
                "truncated": false,
                "hasMore": true,
                "nextPollMs": 60_000
            }),
        ],
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    fixture
        .setup(
            &events_config(vec![subscription("email.received", McpEventDelivery::Poll)]),
            TransportKind::Stdio,
        )
        .await;
    wait_for(
        || fixture.log.lock().poll_params().len() >= 2,
        Duration::from_secs(3),
        "两轮 events/poll",
    )
    .await;

    let params = fixture.log.lock().poll_params();
    assert!(params[0].get("cursor").is_none());
    assert!(
        params[1].get("cursor").is_none(),
        "响应 cursor:null ⇒ 不得持久化/重放，后续请求不带 cursor: {:?}",
        params[1]
    );
    wait_for(
        || {
            fixture
                .state("email.received", None)
                .is_some_and(|state| state.recent.contains("evt_n1"))
        },
        Duration::from_secs(3),
        "无 cursor 的事件仍按 eventId 去重持久化",
    )
    .await;
    assert!(
        fixture
            .state("email.received", None)
            .is_some_and(|state| state.cursor.is_none()),
        "cursor:null 不得落盘"
    );

    fixture.close().await;
}

// ─── T9：cursor 未变时仍持久化去重环 ─────────────────────────────────────────

#[tokio::test]
async fn stream_persists_dedup_even_when_the_cursor_is_unchanged() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("incident.created")],
        stream_frames: vec![
            json!({"jsonrpc": "2.0", "method": "notifications/events/active",
                   "params": {"cursor": "s1", "truncated": false, "heartbeatMs": 15_000}}),
            // 事件 cursor 与 `active` 相同：去重环变化但 cursor 不变。
            json!({"jsonrpc": "2.0", "method": "notifications/events/event",
                   "params": occurrence("evt_same_cursor", "incident.created", Some("s1"))}),
        ],
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    fixture
        .setup(
            &events_config(vec![subscription(
                "incident.created",
                McpEventDelivery::Stream,
            )]),
            TransportKind::Stdio,
        )
        .await;

    wait_for(
        || {
            fixture
                .state("incident.created", None)
                .is_some_and(|state| {
                    state.cursor.as_deref() == Some("s1")
                        && state.recent.contains("evt_same_cursor")
                })
        },
        Duration::from_secs(3),
        "cursor 未变时事件去重环仍须落盘（重启后不得重放）",
    )
    .await;
    assert_eq!(fixture.drain_classified().stream.len(), 1);

    fixture.close().await;
}

// ─── T10：停止后晚到的 setup 不得复活事件任务 ───────────────────────────────

#[tokio::test]
async fn stopped_server_does_not_register_late_event_tasks() {
    let script = Script {
        extensions: Some(events_extensions()),
        descriptors: vec![descriptor("email.received")],
        ..Script::default()
    };
    let fixture = Fixture::connect(script).await;
    // 模拟 `remove_server` / `close_server_connection` 已置 stopped 的状态；
    // `setup_events` 的发现阶段仍在 await，准入步骤必须重查并放弃登记。
    fixture
        .pool
        .server_slot(SERVER)
        .stopped
        .store(true, std::sync::atomic::Ordering::Release);

    fixture
        .setup(
            &events_config(vec![subscription("email.received", McpEventDelivery::Poll)]),
            TransportKind::Stdio,
        )
        .await;
    peri_time::sleep(Duration::from_millis(200)).await;

    assert!(
        fixture.pool.event_catalogs.read().get(SERVER).is_none(),
        "已停止的 server 不得恢复事件目录"
    );
    assert!(
        fixture.log.lock().methods("events/poll").is_empty(),
        "已停止的 server 不得启动 poll 任务: {:?}",
        fixture.log.lock().requests
    );

    fixture.close().await;
}
