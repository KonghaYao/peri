//! Process-isolated Board terminal notification log contract.
//!
//! This is a single integration target with one process-global tracing
//! subscriber. It runs in its own binary, so DEBUG/WARN capture does not touch
//! the shared `peri-acp --lib` test binary or its thread-local callsite cache.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use peri_acp::BoardConsumerTestHandle;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::identity::AttemptId;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport};
use peri_acp_types::session::{
    ExecutionBinding, MessageKind, MessageQueue, MessageSource, MqReceivePurpose, MqReceiveStatus,
    QueuedMessage, QueuedPayload, SessionInbox, TurnId,
};
use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult, Usage};
use serde_json::{json, Value};

const BODY_MARKER: &str = "body-marker-must-not-log";
const PROOF_MARKER: &str = "private-proof";

fn grant() -> Value {
    json!({
        "task": {
            "channel": "work",
            "text": "check files",
            "id": "7",
            "version": 6,
            "createdAt": "2026-12-20T00:00:00Z",
            "labels": {"kind": "research"},
            "task": {
                "epoch": 1,
                "state": "claimed",
                "claim": {
                    "actor": "local:user:test+peri",
                    "until": "2099-01-01T00:00:00Z"
                }
            }
        },
        "proof": PROOF_MARKER
    })
}

fn blocked_root(id: &str, version: u64, reason: &str) -> Value {
    json!({
        "id": id,
        "channel": "work",
        "version": version,
        "createdAt": "2026-12-20T00:00:00Z",
        "text": "check files",
        "labels": {"kind": "research"},
        "task": {
            "epoch": 1,
            "state": "blocked",
            "blocked": {"reason": reason},
            "result": Value::Null
        }
    })
}

#[derive(Clone)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Default for LogBuffer {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }
}

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl LogBuffer {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

fn install_logger(buffer: LogBuffer) {
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(buffer)
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .expect("isolated log target has a single global subscriber");
}

fn find_line<'a>(logs: &'a str, needles: &[&str]) -> Option<&'a str> {
    logs.lines()
        .find(|line| needles.iter().all(|needle| line.contains(needle)))
}

async fn until_log(buffer: &LogBuffer, needles: &[&str]) -> String {
    for _ in 0..500 {
        let logs = buffer.text();
        if let Some(line) = find_line(&logs, needles) {
            return line.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("missing log {needles:?}: {}", buffer.text());
}

fn log_line<'a>(logs: &'a str, needles: &[&str]) -> &'a str {
    find_line(logs, needles).unwrap_or_else(|| panic!("missing log {needles:?}: {logs}"))
}

fn assert_level(line: &str, level: &str) {
    let prefix = match level {
        "DEBUG" => "DEBUG ",
        "INFO" => " INFO ",
        "WARN" => " WARN ",
        _ => panic!("unsupported level {level}"),
    };
    assert!(
        line.starts_with(prefix),
        "expected {level} level log, got: {line}"
    );
}

fn assert_no_sensitive(logs: &str) {
    assert!(
        !logs.contains(BODY_MARKER),
        "task body leaked into logs: {logs}"
    );
    assert!(
        !logs.contains(PROOF_MARKER),
        "task proof leaked into logs: {logs}"
    );
}

fn field_value(line: &str, prefix: &str) -> String {
    line.split_whitespace()
        .find_map(|field| field.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("missing {prefix} in {line}"))
        .to_owned()
}

fn assert_board_update(message: &QueuedMessage, expected_delivery: &str, body_needle: &str) {
    assert_eq!(message.kind, MessageKind::Defer);
    assert_eq!(message.source, MessageSource::McpNotification);
    assert!(message.delivery_id.is_some());
    assert!(message.enqueued_at.is_some());
    let QueuedPayload::SystemReminder(reminder) = &message.payload else {
        panic!("expected a system reminder");
    };
    let reminder = reminder.as_reminder();
    assert!(reminder.validate().is_ok());
    assert_eq!(reminder.kind, "update");
    assert_eq!(reminder.summary.as_deref(), Some("Board update"));
    assert_eq!(
        reminder.metadata["board_delivery_id"].as_str(),
        Some(expected_delivery)
    );
    assert!(
        reminder.body.contains(body_needle),
        "missing {body_needle:?} in reminder body: {}",
        reminder.body
    );
}

async fn hand_off_to_history(queue: &MessageQueue) {
    let permit = queue.owner().begin_receive(
        MqReceivePurpose::ModelLoop,
        ExecutionBinding {
            turn_id: TurnId::new(),
            attempt_id: AttemptId::new(),
        },
    );
    let items = queue.owner().select_for_receive(&permit).await.unwrap();
    assert_eq!(items.len(), 1);
    let outcome = queue.owner().receive(permit, items).await.unwrap();
    assert_eq!(outcome.items[0].status, MqReceiveStatus::Committed);
    assert_eq!(queue.len().await.unwrap(), 0);
}

#[derive(Default)]
struct Wire {
    calls: Mutex<Vec<(String, Value)>>,
    grant: Mutex<Option<Value>>,
    root: Mutex<Option<Value>>,
    queued_events: Mutex<VecDeque<Value>>,
    next_cursor: AtomicUsize,
    read_error: Mutex<Option<String>>,
    read_payload: Mutex<Option<Value>>,
}

impl Wire {
    fn current_root(&self) -> Value {
        self.root
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| grant()["task"].clone())
    }

    fn push_event(&self, event: Value) {
        self.queued_events.lock().unwrap().push_back(event);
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

    async fn reconnect_board(self: Arc<Self>) -> Result<(), String> {
        Ok(())
    }

    async fn call_board_tool(&self, tool: &str, args: Value) -> Result<String, String> {
        self.calls
            .lock()
            .unwrap()
            .push((tool.to_owned(), args.clone()));
        let value = match tool {
            "channels" => json!({"cursor": "0"}),
            "task_claim_ready" => {
                assert_eq!(args["channel"], "work");
                match self.grant.lock().unwrap().take() {
                    Some(grant) => {
                        if !grant["task"].is_null() {
                            *self.root.lock().unwrap() = Some(grant["task"].clone());
                        }
                        grant
                    }
                    None => json!({"task": null}),
                }
            }
            "events" => {
                tokio::time::sleep(Duration::from_millis(10)).await;
                let event = self.queued_events.lock().unwrap().pop_front();
                let cursor = self.next_cursor.fetch_add(1, Ordering::SeqCst) + 1;
                json!({
                    "events": event.into_iter().collect::<Vec<_>>(),
                    "cursor": cursor.to_string()
                })
            }
            "read" => {
                let read_error = self.read_error.lock().unwrap().clone();
                if let Some(error) = read_error {
                    return Err(error);
                }
                let read_payload = self.read_payload.lock().unwrap().clone();
                if let Some(payload) = read_payload {
                    return Ok(payload.to_string());
                }
                return Ok(json!({"message": self.current_root()}).to_string());
            }
            "task_complete" | "task_block" | "task_fail" | "task_release" => {
                let mut root = self.current_root();
                match tool {
                    "task_complete" => {
                        root["task"]["state"] = json!("completed");
                        root["task"]["result"] = args["result"].clone();
                        root["task"]["blocked"] = Value::Null;
                    }
                    "task_block" => {
                        root["task"]["state"] = json!("blocked");
                        root["task"]["result"] = Value::Null;
                        root["task"]["blocked"] = json!({"reason": args["reason"].clone()});
                    }
                    "task_fail" => {
                        root["task"]["state"] = json!("failed");
                        root["task"]["result"] = Value::Null;
                        root["task"]["reason"] = args["reason"].clone();
                    }
                    "task_release" => {
                        root["task"]["state"] = json!("ready");
                        root["task"]["claim"] = Value::Null;
                    }
                    _ => unreachable!(),
                }
                root["version"] = json!(root["version"].as_u64().unwrap_or(0) + 1);
                *self.root.lock().unwrap() = Some(root.clone());
                json!({"task": root})
            }
            "task_renew" => grant(),
            "reply" => json!({"message": {"id": "8"}}),
            _ => panic!("unknown host tool {tool}"),
        };
        Ok(value.to_string())
    }
}

struct Agent {
    output: Mutex<String>,
}

#[async_trait]
impl AgentExecutor for Agent {
    async fn execute(&self, _: AgentRunParams) -> AgentRunResult {
        AgentRunResult::Ok {
            output: json!(self.output.lock().unwrap().clone()),
            usage: Usage { output_tokens: 1 },
            model: None,
            tool_count: None,
            token_count: None,
            phase: None,
            duration_ms: None,
        }
    }

    fn forget_run(&self, _: &str) {}
}

struct Fixture {
    wire: Arc<Wire>,
    agent: Arc<Agent>,
    mode: Arc<CoordinatorMode>,
    queue: Arc<MessageQueue>,
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new(with_grant: bool, output: &str) -> Self {
        let wire = Arc::new(Wire::default());
        if with_grant {
            *wire.grant.lock().unwrap() = Some(grant());
        }
        Self {
            wire,
            agent: Arc::new(Agent {
                output: Mutex::new(output.to_owned()),
            }),
            mode: Arc::new(CoordinatorMode::new(true)),
            queue: Arc::new(MessageQueue::new()),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    async fn start(&self) -> BoardConsumerTestHandle {
        BoardConsumerTestHandle::start(
            self.wire.clone(),
            self.dir.path().to_path_buf(),
            self.agent.clone(),
            SessionInbox::new(self.queue.clone()).handle(),
            self.mode.clone(),
            "../../session".into(),
        )
        .await
        .unwrap()
    }
}

async fn blocked_flow_dispositions(logs: &LogBuffer) {
    logs.clear();
    let f = Fixture::new(true, &format!("BLOCKED: {BODY_MARKER}"));
    f.mode.track_board_task("7", 1);
    let consumer = f.start().await;

    let delivered = until_log(
        logs,
        &[
            "Board terminal notification delivered",
            "task_id=7",
            "tracked_version=1",
            "epoch=1",
            "root_state=\"blocked\"",
            "root_version=7",
            "delivery_id=work:7:1:blocked:7",
            "tracking_cleared=true",
        ],
    )
    .await;
    assert_level(&delivered, "INFO");
    let logs_text = logs.text();
    let skipped = log_line(
        &logs_text,
        &[
            "Board terminal notification skipped",
            "task_id=7",
            "tracked_version=1",
            "root_state=\"claimed\"",
            "root_version=6",
            "skip_reason=\"non_terminal\"",
        ],
    );
    assert_level(skipped, "DEBUG");
    let inserted = log_line(
        &logs_text,
        &[
            "AsyncRouter: routed board delivery to inbox",
            "board_delivery_id=work:7:1:blocked:7",
            "message_id=",
            "disposition=\"inserted\"",
        ],
    );
    assert_level(inserted, "DEBUG");
    let first_enqueued_at = field_value(inserted, "enqueued_at=");
    assert!(!first_enqueued_at.is_empty());
    assert!(!f.mode.has_board_task("7"));
    let messages = f.queue.snapshot().await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_board_update(&messages[0], "work:7:1:blocked:7", BODY_MARKER);
    assert_no_sensitive(&logs_text);

    f.wire
        .push_event(json!({"type": "task.blocked", "message": blocked_root("7", 7, BODY_MARKER)}));
    let untracked = until_log(
        logs,
        &[
            "Board terminal notification skipped",
            "task_id=7",
            "skip_reason=\"untracked\"",
        ],
    )
    .await;
    assert_level(&untracked, "DEBUG");
    assert_eq!(f.queue.len().await.unwrap(), 1);

    f.mode.track_board_task("7", 1);
    let existing = until_log(
        logs,
        &[
            "AsyncRouter: routed board delivery to inbox",
            "board_delivery_id=work:7:1:blocked:7",
            "disposition=\"existing\"",
        ],
    )
    .await;
    assert_level(&existing, "DEBUG");
    assert!(existing.contains(&format!("enqueued_at={first_enqueued_at}")));
    for _ in 0..500 {
        if !f.mode.has_board_task("7") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 1);
    assert_no_sensitive(&logs.text());

    hand_off_to_history(&f.queue).await;

    f.mode.track_board_task("7", 1);
    let handed_off = until_log(
        logs,
        &[
            "AsyncRouter: routed board delivery to inbox",
            "board_delivery_id=work:7:1:blocked:7",
            "disposition=\"already_handed_off\"",
        ],
    )
    .await;
    assert_level(&handed_off, "DEBUG");
    assert!(handed_off.contains("message_id="));
    assert!(
        !handed_off.contains("enqueued_at="),
        "already_handed_off must not log a persisted enqueue time: {handed_off}"
    );
    for _ in 0..500 {
        if !f.mode.has_board_task("7") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 0);

    f.mode.track_board_task("7", 8);
    let stale = until_log(
        logs,
        &[
            "Board terminal notification skipped",
            "task_id=7",
            "tracked_version=8",
            "latest_version=8",
            "root_state=\"blocked\"",
            "root_version=7",
            "skip_reason=\"stale_version\"",
        ],
    )
    .await;
    assert_level(&stale, "DEBUG");
    assert!(f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 0);
    f.mode.forget_board_task("7", 8);

    let mut unmatched = blocked_root("7", 7, BODY_MARKER);
    unmatched["task"]["state"] = Value::Null;
    *f.wire.read_payload.lock().unwrap() = Some(json!({"message": unmatched}));
    f.mode.track_board_task("7", 1);
    let unmatched_log = until_log(
        logs,
        &[
            "Board terminal notification skipped",
            "task_id=7",
            "tracked_version=1",
            "root_state=\"missing\"",
            "root_version=7",
            "skip_reason=\"unmatched_state\"",
        ],
    )
    .await;
    assert_level(&unmatched_log, "DEBUG");
    assert!(f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 0);
    f.mode.forget_board_task("7", 1);
    consumer.stop().await;
    assert_no_sensitive(&logs.text());
}

async fn missing_delivery_success_and_failure(logs: &LogBuffer) {
    logs.clear();
    let f = Fixture::new(false, "done");
    *f.wire.read_error.lock().unwrap() = Some(json!({"code": "message_not_found"}).to_string());
    f.mode.track_board_task("7", 1);
    let consumer = f.start().await;

    let delivered = until_log(
        logs,
        &[
            "Board terminal notification delivered",
            "task_id=7",
            "tracked_version=1",
            "root_state=\"missing\"",
            "delivery_id=work:7:missing",
            "tracking_cleared=true",
        ],
    )
    .await;
    assert_level(&delivered, "INFO");
    let inserted = until_log(
        logs,
        &[
            "AsyncRouter: routed board delivery to inbox",
            "board_delivery_id=work:7:missing",
            "message_id=",
            "disposition=\"inserted\"",
        ],
    )
    .await;
    assert_level(&inserted, "DEBUG");
    assert!(!f.mode.has_board_task("7"));
    let messages = f.queue.snapshot().await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_board_update(
        &messages[0],
        "work:7:missing",
        "Board task #7 is no longer available.",
    );
    assert_no_sensitive(&logs.text());

    f.queue.close_admission();
    f.mode.track_board_task("7", 1);
    let failed = until_log(
        logs,
        &[
            "Board terminal notification delivery failed",
            "task_id=7",
            "tracked_version=1",
            "root_state=\"missing\"",
            "delivery_id=work:7:missing",
        ],
    )
    .await;
    assert_level(&failed, "WARN");
    let logs_text = logs.text();
    let router_failed = log_line(
        &logs_text,
        &[
            "AsyncRouter: board delivery enqueue failed",
            "board_delivery_id=work:7:missing",
        ],
    );
    assert_level(router_failed, "WARN");
    assert!(f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 1);
    consumer.stop().await;
    assert_no_sensitive(&logs.text());
}

async fn read_failure_warns_without_leaking_peer_text(logs: &LogBuffer) {
    logs.clear();
    let f = Fixture::new(false, "done");
    *f.wire.read_error.lock().unwrap() = Some(format!("{BODY_MARKER} and {PROOF_MARKER}"));
    f.mode.track_board_task("7", 1);
    let consumer = f.start().await;

    let warning = until_log(
        logs,
        &[
            "Board terminal notification read failed",
            "task_id=7",
            "tracked_version=1",
            "read transport unavailable",
        ],
    )
    .await;
    assert_level(&warning, "WARN");
    assert!(f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 0);
    consumer.stop().await;
    assert_no_sensitive(&logs.text());
}

async fn mismatched_thread_warns_without_leaking_payload(logs: &LogBuffer) {
    logs.clear();
    let f = Fixture::new(false, "done");
    let mut root = blocked_root("8", 7, BODY_MARKER);
    root["task"]["proof"] = json!(PROOF_MARKER);
    *f.wire.read_payload.lock().unwrap() = Some(json!({"message": root}));
    f.mode.track_board_task("7", 1);
    let consumer = f.start().await;

    let warning = until_log(
        logs,
        &[
            "Board terminal notification rejected mismatched thread",
            "task_id=7",
            "tracked_version=1",
            "root_id=String(\"8\")",
        ],
    )
    .await;
    assert_level(&warning, "WARN");
    assert!(f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 0);
    consumer.stop().await;
    assert_no_sensitive(&logs.text());
}

async fn route_failure_warns_in_router_and_consumer(logs: &LogBuffer) {
    logs.clear();
    let f = Fixture::new(true, &format!("BLOCKED: {BODY_MARKER}"));
    f.queue.close_admission();
    f.mode.track_board_task("7", 1);
    let consumer = f.start().await;

    let failed = until_log(
        logs,
        &[
            "Board terminal notification delivery failed",
            "task_id=7",
            "tracked_version=1",
            "epoch=1",
            "root_state=\"blocked\"",
            "root_version=7",
            "delivery_id=work:7:1:blocked:7",
        ],
    )
    .await;
    assert_level(&failed, "WARN");
    let logs_text = logs.text();
    let router_failed = log_line(
        &logs_text,
        &[
            "AsyncRouter: board delivery enqueue failed",
            "board_delivery_id=work:7:1:blocked:7",
        ],
    );
    assert_level(router_failed, "WARN");
    assert!(f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 0);
    consumer.stop().await;
    assert_no_sensitive(&logs.text());
}

#[test]
fn board_consumer_terminal_notification_logging() {
    let logs = LogBuffer::default();
    install_logger(logs.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        blocked_flow_dispositions(&logs).await;
        missing_delivery_success_and_failure(&logs).await;
        read_failure_warns_without_leaking_peer_text(&logs).await;
        mismatched_thread_warns_without_leaking_payload(&logs).await;
        route_failure_warns_in_router_and_consumer(&logs).await;
    });
}
