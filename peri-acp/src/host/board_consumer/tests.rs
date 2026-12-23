use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport};
use peri_acp_types::session::{
    MessageKind, MessageQueue, MessageSource, QueuedMessage, QueuedPayload, SessionInbox,
};
use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult, Usage};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::execution::Execution;
use super::protocol::Client;
use super::BoardTaskConsumer;

fn grant() -> Value {
    json!({
        "task":{"channel":"work","text":"check files","id":"7","version":6,"createdAt":"2026-12-20T00:00:00Z","labels":{"kind":"research"},
            "task":{"epoch":1,"state":"claimed","claim":{"actor":"local:user:test+peri","until":"2099-01-01T00:00:00Z"}}},
        "proof":"private-proof"
    })
}

struct SettlementGate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl SettlementGate {
    fn new() -> Self {
        Self {
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }
}

#[derive(Default)]
struct Wire {
    calls: Mutex<Vec<(String, Value)>>,
    grant: Mutex<Option<Value>>,
    renewed: Mutex<Option<Value>>,
    renewal_error: Mutex<Option<String>>,
    root: Mutex<Option<Value>>,
    queued_events: Mutex<VecDeque<Value>>,
    next_cursor: AtomicUsize,
    settlement_gate: Mutex<Option<Arc<SettlementGate>>>,
    settled: AtomicBool,
    disconnected: AtomicBool,
    reconnects: AtomicUsize,
    canceled: AtomicBool,
}

impl Wire {
    fn args(&self, name: &str) -> Vec<Value> {
        self.calls
            .lock()
            .iter()
            .filter(|(tool, _)| tool == name)
            .map(|(_, a)| a.clone())
            .collect()
    }

    fn current_root(&self) -> Value {
        self.root
            .lock()
            .clone()
            .unwrap_or_else(|| grant()["task"].clone())
    }

    fn push_event(&self, event: Value) {
        self.queued_events.lock().push_back(event);
    }

    fn pending_events(&self) -> usize {
        self.queued_events.lock().len()
    }

    fn hold_task_block(&self) -> Arc<SettlementGate> {
        let gate = Arc::new(SettlementGate::new());
        *self.settlement_gate.lock() = Some(gate.clone());
        gate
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
        self.reconnects.fetch_add(1, Ordering::SeqCst);
        self.disconnected.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn call_board_tool(&self, tool: &str, args: Value) -> Result<String, String> {
        self.calls.lock().push((tool.to_owned(), args.clone()));
        let value = match tool {
            "channels" => json!({"cursor":"42"}),
            "task_claim_ready" => {
                assert_eq!(args["channel"], "work");
                match self.grant.lock().take() {
                    Some(grant) => {
                        if !grant["task"].is_null() {
                            *self.root.lock() = Some(grant["task"].clone());
                        }
                        grant
                    }
                    None => json!({"task":null}),
                }
            }
            "events" => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if self.disconnected.load(Ordering::SeqCst) {
                    return Err("transport".into());
                }
                let event = self.queued_events.lock().pop_front().or_else(|| {
                    self.canceled.swap(false, Ordering::SeqCst).then(|| {
                        let mut root = self.current_root();
                        root["task"]["state"] = json!("canceled");
                        json!({"type":"task.canceled","message":root})
                    })
                });
                let cursor = self.next_cursor.fetch_add(1, Ordering::SeqCst) + 43;
                json!({
                    "events": event.into_iter().collect::<Vec<_>>(),
                    "cursor": cursor.to_string()
                })
            }
            "read" => json!({"message": self.current_root()}),
            "task_complete" | "task_block" | "task_fail" | "task_release" => {
                if tool == "task_block" {
                    let gate = self.settlement_gate.lock().take();
                    if let Some(gate) = gate {
                        gate.entered.notify_one();
                        gate.release.notified().await;
                    }
                }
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
                *self.root.lock() = Some(root.clone());
                if tool != "task_release" {
                    self.settled.store(true, Ordering::SeqCst);
                }
                json!({"task": root})
            }
            "task_renew" => {
                if let Some(error) = self.renewal_error.lock().take() {
                    return Err(error);
                }
                self.renewed.lock().clone().unwrap_or_else(grant)
            }
            "reply" => json!({"message":{"id":"8"}}),
            _ => panic!("unknown host tool {tool}"),
        };
        Ok(value.to_string())
    }
}

#[derive(Default)]
struct Agent {
    calls: Mutex<Vec<AgentRunParams>>,
    forgotten: AtomicUsize,
    wait: AtomicBool,
    output: Mutex<String>,
}

#[async_trait]
impl AgentExecutor for Agent {
    async fn execute(&self, params: AgentRunParams) -> AgentRunResult {
        self.calls.lock().push(params);
        if self.wait.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        AgentRunResult::Ok {
            output: json!(self.output.lock().clone()),
            usage: Usage { output_tokens: 1 },
            model: None,
            tool_count: None,
            token_count: None,
            phase: None,
            duration_ms: None,
        }
    }
    fn forget_run(&self, _: &str) {
        self.forgotten.fetch_add(1, Ordering::SeqCst);
    }
}

fn board_update(messages: &[QueuedMessage]) -> (String, String) {
    assert_eq!(messages.len(), 1, "expected one Board update");
    let message = &messages[0];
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
    (
        reminder.body.clone(),
        reminder.metadata["board_delivery_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

struct Fixture {
    wire: Arc<Wire>,
    agent: Arc<Agent>,
    mode: Arc<CoordinatorMode>,
    queue: Arc<MessageQueue>,
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let wire = Arc::new(Wire::default());
        *wire.grant.lock() = Some(grant());
        let agent = Arc::new(Agent::default());
        *agent.output.lock() = "done".into();
        Self {
            wire,
            agent,
            mode: Arc::new(CoordinatorMode::new(true)),
            queue: Arc::new(MessageQueue::new()),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    async fn start(&self, wire: Arc<Wire>) -> BoardTaskConsumer {
        BoardTaskConsumer::start(
            wire,
            self.dir.path().to_owned(),
            self.agent.clone(),
            SessionInbox::new(self.queue.clone()).handle(),
            self.mode.clone(),
            "../../session".into(),
            Weak::new(),
        )
        .await
        .unwrap()
    }

    fn execution(&self) -> Execution {
        Execution {
            client: Client(self.wire.clone()),
            executor: self.agent.clone(),
            shutdown: CancellationToken::new(),
            dir: self.dir.path().to_owned(),
            parent: "owner".into(),
            progress: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

async fn until(condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn late_publication_ack_recovers_terminal_event_without_exposing_proof() {
    let f = Fixture::new();
    let consumer = f.start(f.wire.clone()).await;
    until(|| f.wire.settled.load(Ordering::SeqCst)).await;
    f.mode.track_board_task("7", 1);
    until(|| !f.mode.board_pending()).await;
    assert_eq!(f.queue.len().await.unwrap(), 1);
    consumer.stop().await;
    let args = f.wire.args("task_complete");
    assert_eq!(args, vec![json!({"proof":"private-proof","result":"done"})]);
    let calls = f.agent.calls.lock();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].prompt.contains("private-proof"));
    assert!(calls[0].allowed_tools.is_some());
}

#[tokio::test]
async fn observer_takes_over_only_after_owner_drains() {
    let f = Fixture::new();
    f.agent.wait.store(true, Ordering::SeqCst);
    let owner = f.start(f.wire.clone()).await;
    until(|| !f.agent.calls.lock().is_empty()).await;
    let wire = Arc::new(Wire::default());
    let observer = f.start(wire.clone()).await;
    until(|| wire.args("events").len() > 1).await;
    assert!(wire.args("task_claim_ready").is_empty());
    assert!(!observer.ready());
    owner.stop().await;
    assert_eq!(f.wire.args("task_block").len(), 1);
    until(|| !wire.args("task_claim_ready").is_empty()).await;
    assert!(observer.ready());
    observer.stop().await;
    assert_eq!(f.agent.calls.lock().len(), 1);
}

#[tokio::test]
async fn reconnect_uses_saved_cursor_and_cancellation_fences_active_run() {
    let f = Fixture::new();
    f.agent.wait.store(true, Ordering::SeqCst);
    let consumer = f.start(f.wire.clone()).await;
    until(|| f.wire.args("events").len() > 1).await;
    f.wire.disconnected.store(true, Ordering::SeqCst);
    until(|| f.wire.reconnects.load(Ordering::SeqCst) > 0).await;
    f.wire.canceled.store(true, Ordering::SeqCst);
    until(|| f.agent.forgotten.load(Ordering::SeqCst) > 0).await;
    consumer.stop().await;
    assert_eq!(f.wire.args("channels").len(), 1);
    assert_eq!(f.wire.args("events")[1]["after"], "43");
    assert_eq!(f.agent.calls.lock().len(), 1);
    assert!(!f.wire.settled.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn changed_lease_epoch_stops_execution_without_settlement() {
    let f = Fixture::new();
    let work = f.execution();
    let held = work.client.claim().await.unwrap().unwrap();
    let mut next = grant();
    next["task"]["task"]["epoch"] = json!(2);
    *f.wire.renewed.lock() = Some(next);
    f.agent.wait.store(true, Ordering::SeqCst);
    let result = work.run(held, CancellationToken::new()).await;
    assert!(result.is_err());
    assert_eq!(f.wire.args("task_renew").len(), 1);
    assert_eq!(f.agent.forgotten.load(Ordering::SeqCst), 1);
    assert!(!f.wire.settled.load(Ordering::SeqCst));
}

#[tokio::test]
async fn malformed_or_foreign_grants_never_authorize_a_worker() {
    let f = Fixture::new();
    for (path, bad) in [
        ("/task/channel", json!("other")),
        ("/task/task/epoch", json!(0)),
        ("/task/task/state", json!("completed")),
        ("/task/task/claim/actor", json!("other")),
        ("/task/task/claim/until", json!("2020-01-01T00:00:00Z")),
        ("/proof", json!("")),
        ("/task/text", Value::Null),
    ] {
        let mut invalid = grant();
        *invalid.pointer_mut(path).unwrap() = bad;
        *f.wire.grant.lock() = Some(invalid);
        assert!(f.execution().client.claim().await.is_err());
    }
}

#[tokio::test]
async fn long_evidence_uses_unicode_safe_replies_and_latest_renewed_proof() {
    let f = Fixture::new();
    let work = f.execution();
    let held = work.client.claim().await.unwrap().unwrap();
    let output = format!("{}{}", "a".repeat(9799), "😊".repeat(8000));
    *f.agent.output.lock() = output.clone();
    let mut fresh = grant();
    fresh["proof"] = json!("new-proof");
    *f.wire.renewed.lock() = Some(fresh);
    work.run(held, CancellationToken::new()).await.unwrap();
    let parts = f.wire.args("reply");
    assert_eq!(parts.len(), 3);
    let mut actual = String::new();
    for part in parts {
        let text = part["text"].as_str().unwrap();
        assert!(text.encode_utf16().count() <= 10_000);
        actual.push_str(text.split_once('\n').unwrap().1);
    }
    assert_eq!(actual, output);
    assert_eq!(f.wire.args("task_complete")[0]["proof"], "new-proof");
    assert!(
        f.wire.args("task_complete")[0]["result"]
            .as_str()
            .unwrap()
            .encode_utf16()
            .count()
            <= 1000
    );
}

#[tokio::test(start_paused = true)]
async fn a_transient_renewal_lapse_reuses_the_same_proof_but_claim_lost_is_final() {
    let f = Fixture::new();
    let work = f.execution();
    let mut held = work.client.claim().await.unwrap().unwrap();
    *f.wire.renewal_error.lock() = Some("disconnected".into());
    work.client.renew(&mut held).await.unwrap();
    let renewals = f.wire.args("task_renew");
    assert_eq!(renewals.len(), 2);
    assert_eq!(renewals[0], renewals[1]);
    *f.wire.renewal_error.lock() =
        Some(json!({"code":"claim_lost","message":held.proof}).to_string());
    let error = work.client.renew(&mut held).await.unwrap_err();
    assert!(!error.contains(&held.proof));
    assert!(error.contains("claim_lost"));
    assert_eq!(f.wire.args("task_renew").len(), 3);
}

#[tokio::test]
async fn dropped_worker_forgets_run_without_publishing_success() {
    let f = Fixture::new();
    let work = f.execution();
    let held = work.client.claim().await.unwrap().unwrap();
    f.agent.wait.store(true, Ordering::SeqCst);
    let runner = tokio::spawn(async move { work.run(held, CancellationToken::new()).await });
    until(|| !f.agent.calls.lock().is_empty()).await;
    runner.abort();
    assert!(runner.await.unwrap_err().is_cancelled());
    assert_eq!(f.agent.forgotten.load(Ordering::SeqCst), 1);
    assert!(!f.wire.settled.load(Ordering::SeqCst));
}

#[tokio::test]
async fn review_requires_an_affirmative_verdict_with_evidence_before_unlocking_dependencies() {
    for (answer, tool) in [
        ("Defect found", "task_block"),
        ("PASS ", "task_block"),
        ("PASS tests passed", "task_complete"),
    ] {
        let f = Fixture::new();
        *f.agent.output.lock() = answer.into();
        let mut review = grant();
        review["task"]["labels"]["kind"] = json!("review");
        *f.wire.grant.lock() = Some(review);
        let work = f.execution();
        let held = work.client.claim().await.unwrap().unwrap();
        work.run(held, CancellationToken::new()).await.unwrap();
        assert_eq!(f.wire.args(tool).len(), 1);
    }
}

#[tokio::test]
async fn stale_terminal_cannot_clear_a_newer_waiter() {
    let f = Fixture::new();
    f.mode.track_board_task("7", 8);
    let consumer = f.start(f.wire.clone()).await;
    until(|| f.wire.settled.load(Ordering::SeqCst) && f.wire.args("read").len() > 2).await;
    consumer.stop().await;
    assert!(f.mode.has_board_task("7"));
    assert_eq!(f.queue.len().await.unwrap(), 0);
}

#[tokio::test]
async fn wake_lock_is_scoped_to_board_and_session_and_survives_peer_drop() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let lock = super::ownership::acquire;
    let owner = lock(first.path(), "../shared").await.unwrap().unwrap();
    assert!(lock(first.path(), "../shared").await.unwrap().is_none());
    assert!(lock(second.path(), "../shared").await.unwrap().is_some());
    assert!(lock(first.path(), "other").await.unwrap().is_some());
    assert!(lock(first.path(), "../shared").await.unwrap().is_none());
    drop(owner);
    assert!(lock(first.path(), "../shared").await.unwrap().is_some());
}

#[tokio::test]
async fn attachment_only_native_claim_is_blocked_without_invoking_an_agent() {
    let f = Fixture::new();
    let mut native = grant();
    native["task"]["text"] = json!("");
    *f.wire.grant.lock() = Some(native);
    let work = f.execution();
    let held = work.client.claim().await.unwrap().unwrap();
    work.run(held, CancellationToken::new()).await.unwrap();
    assert_eq!(f.wire.args("task_block").len(), 1);
    assert!(f.agent.calls.lock().is_empty());
}

#[tokio::test]
async fn task_binding_survives_drain_handoff_and_stale_claims() {
    use super::continuity::{lookup, prepare};
    let f = Fixture::new();
    let dir = f.dir.path();
    let mut held = f.execution().client.claim().await.unwrap().unwrap();
    let first = prepare(dir, "first", &held, Arc::new(|_| {}))
        .await
        .unwrap();
    let thread = first.thread_id.clone();
    assert!(!first.resume);
    let drain = first.guard.clone();
    drop(first);
    held.epoch += 1;
    assert!(prepare(dir, "second", &held, Arc::new(|_| {}))
        .await
        .is_err());
    drop(drain);
    let retry = prepare(dir, "second", &held, Arc::new(|_| {}))
        .await
        .unwrap();
    assert_eq!(retry.thread_id, thread);
    assert!(!retry.resume);
    (retry.on_created)("second").unwrap();
    assert!((retry.on_created)("first").is_err());
    drop(retry);
    let record = lookup(dir, &held.id).unwrap();
    assert!(record.initialized && record.finished_at.is_some());
    assert_eq!(record.parent_id, "second");
    assert!(prepare(dir, "third", &held, Arc::new(|_| {}))
        .await
        .is_err());
    held.epoch += 1;
    let revision = prepare(dir, "third", &held, Arc::new(|_| {}))
        .await
        .unwrap();
    assert!(revision.resume);
    assert_eq!(revision.thread_id, thread);
    assert_eq!(revision.original_parent_id, "second");
    held.id = "8".into();
    let review = prepare(dir, "second", &held, Arc::new(|_| {}))
        .await
        .unwrap();
    assert_ne!(review.thread_id, thread);
}

#[tokio::test]
async fn recycled_identity_and_broken_bindings_never_silently_fork_a_session() {
    use super::continuity::prepare;
    let f = Fixture::new();
    let dir = f.dir.path();
    let mut held = f.execution().client.claim().await.unwrap().unwrap();
    drop(
        prepare(dir, "first", &held, Arc::new(|_| {}))
            .await
            .unwrap(),
    );
    held.epoch += 1;
    held.created_at.push('x');
    assert!(prepare(dir, "first", &held, Arc::new(|_| {}))
        .await
        .is_err());
    held.created_at.pop();
    std::fs::write(dir.join("workers/7.json"), b"broken").unwrap();
    assert!(prepare(dir, "first", &held, Arc::new(|_| {}))
        .await
        .is_err());
    held.id = "../7".into();
    assert!(prepare(dir, "first", &held, Arc::new(|_| {}))
        .await
        .is_err());
}

#[tokio::test]
async fn assignment_excerpts_are_bounded_and_only_include_public_text_from_this_attempt() {
    let f = Fixture::new();
    let held = f.execution().client.claim().await.unwrap().unwrap();
    let mut thread = json!({"message":grant()["task"], "replies":[
        {"re":"7","channel":"work","text":"keep","proof":"secret"},
        {"re":"8","channel":"work","text":"unrelated"},
        {"re":"7","channel":"work","text":"hidden","deleted":true},
        {"re":"7","channel":"work","text":"📝".repeat(1300)}
    ]});
    let mut prompt = String::new();
    super::execution::append_notes(&mut prompt, &held, &thread);
    assert!(prompt.contains("keep") && prompt.contains('…'));
    assert_eq!(prompt.matches('📝').count(), 1200);
    for private in ["secret", "unrelated", "hidden", "private-proof"] {
        assert!(!prompt.contains(private));
    }
    thread["message"]["task"]["epoch"] = json!(22);
    let mut changed = String::new();
    super::execution::append_notes(&mut changed, &held, &thread);
    assert!(changed.is_empty());
}

#[tokio::test]
async fn board_resource_serializes_different_tasks_and_releases_on_cancellation() {
    let f = Fixture::new();
    let work = f.execution();
    let mut first = work.client.claim().await.unwrap().unwrap();
    first.resource = Some("checkout".into());
    let live = CancellationToken::new();
    let lock = work
        .resource_lock(&mut first, &live)
        .await
        .unwrap()
        .unwrap();
    first.id = "8".into();
    let canceled = CancellationToken::new();
    {
        let waiter = work.resource_lock(&mut first, &canceled);
        tokio::pin!(waiter);
        tokio::select! {
            _= &mut waiter=>panic!("second task ran concurrently"),
            _=tokio::time::sleep(Duration::from_millis(60))=>canceled.cancel(),
        }
        assert!(waiter.await.unwrap().is_none());
    }
    first.resource = Some("other".into());
    assert!(work
        .resource_lock(&mut first, &live)
        .await
        .unwrap()
        .is_some());
    drop(lock);
    first.resource = Some("checkout".into());
    assert!(tokio::time::timeout(
        Duration::from_secs(2),
        work.resource_lock(&mut first, &live)
    )
    .await
    .unwrap()
    .unwrap()
    .is_some());
}

#[tokio::test]
async fn board_wrong_dependency_cannot_be_substituted_and_never_starts_agent() {
    let f = Fixture::new();
    let work = f.execution();
    let mut held = work.client.claim().await.unwrap().unwrap();
    // The fixture's read returns #7, not prerequisite #32.
    held.needs = vec!["32".into()];
    work.run(held, CancellationToken::new()).await.unwrap();
    assert!(f.agent.calls.lock().is_empty());
    let blocked = f.wire.args("task_block");
    assert_eq!(blocked.len(), 1);
    assert!(blocked[0]["reason"].as_str().unwrap().contains("#32"));
    assert!(!blocked[0]["reason"]
        .as_str()
        .unwrap()
        .contains("private-proof"));
}

#[tokio::test]
async fn blocked_terminal_notifies_once_with_reason_and_clears_tracking() {
    let f = Fixture::new();
    *f.agent.output.lock() = "BLOCKED: waiting for approval".into();
    f.mode.track_board_task("7", 1);
    let consumer = f.start(f.wire.clone()).await;
    until(|| f.wire.settled.load(Ordering::SeqCst) && !f.mode.has_board_task("7")).await;

    let root = f.wire.current_root();
    assert_eq!(root["task"]["state"], "blocked");
    assert_eq!(root["version"], 7);
    assert_eq!(
        root["task"]["blocked"]["reason"],
        "BLOCKED: waiting for approval"
    );
    assert!(root["task"]["result"].is_null());
    assert_eq!(
        f.wire.args("task_block"),
        vec![json!({
            "proof": "private-proof",
            "reason": "BLOCKED: waiting for approval"
        })]
    );
    assert!(f.wire.args("task_complete").is_empty());

    let messages = f.queue.snapshot().await.unwrap();
    let (body, delivery_id) = board_update(&messages);
    assert_eq!(delivery_id, "work:7:1:blocked:7");
    assert!(body.contains("Board task #7 blocked. BLOCKED: waiting for approval"));
    assert!(!body.contains("done"));
    assert!(!body.contains("private-proof"));

    let pages = f.wire.args("events").len();
    f.wire
        .push_event(json!({"type":"task.blocked","message":root.clone()}));
    until(|| f.wire.pending_events() == 0 && f.wire.args("events").len() >= pages + 2).await;
    assert_eq!(f.queue.len().await.unwrap(), 1);
    assert!(!f.mode.has_board_task("7"));

    f.mode.track_board_task("7", 1);
    until(|| !f.mode.has_board_task("7")).await;
    let messages = f.queue.snapshot().await.unwrap();
    assert_eq!(board_update(&messages).0, body);
    consumer.stop().await;
    assert!(!f.mode.board_pending());
}

#[tokio::test]
async fn stale_blocked_terminal_keeps_newer_tracking_without_notifying() {
    let f = Fixture::new();
    *f.agent.output.lock() = "BLOCKED: waiting".into();
    let consumer = f.start(f.wire.clone()).await;
    until(|| f.wire.settled.load(Ordering::SeqCst)).await;
    f.mode.track_board_task("7", 8);
    let reads = f.wire.args("read").len();
    until(|| f.wire.args("read").len() > reads + 1).await;
    assert_eq!(f.mode.board_task_version("7"), Some(8));
    assert_eq!(f.queue.len().await.unwrap(), 0);
    consumer.stop().await;
    assert_eq!(f.mode.board_task_version("7"), Some(8));
}

#[tokio::test]
async fn long_blocked_evidence_replies_precede_task_block_and_notify_after_state_write() {
    let f = Fixture::new();
    let output = format!("BLOCKED: {}{}", "a".repeat(9799), "😊".repeat(8000));
    *f.agent.output.lock() = output.clone();
    f.mode.track_board_task("7", 1);
    let gate = f.wire.hold_task_block();
    let consumer = f.start(f.wire.clone()).await;
    gate.entered.notified().await;

    let root = f.wire.current_root();
    assert_eq!(root["task"]["state"], "claimed");
    assert_eq!(root["version"], 6);
    assert_eq!(f.queue.len().await.unwrap(), 0);
    assert!(f.mode.has_board_task("7"));

    let calls = f.wire.calls.lock().clone();
    let mut reply_indices = Vec::new();
    let mut actual = String::new();
    for (index, (tool, args)) in calls.iter().enumerate() {
        if tool != "reply" {
            continue;
        }
        reply_indices.push(index);
        let text = args["text"].as_str().unwrap();
        assert!(text.encode_utf16().count() <= 10_000);
        actual.push_str(text.split_once('\n').unwrap().1);
    }
    assert_eq!(reply_indices.len(), 3);
    assert_eq!(actual, output);
    let block_index = calls
        .iter()
        .position(|(tool, _)| tool == "task_block")
        .unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(tool, _)| tool == "task_block")
            .count(),
        1
    );
    assert!(reply_indices.iter().all(|index| *index < block_index));
    assert_eq!(f.wire.args("task_block")[0]["proof"], "private-proof");

    gate.release.notify_one();
    until(|| f.wire.settled.load(Ordering::SeqCst) && !f.mode.has_board_task("7")).await;

    let root = f.wire.current_root();
    assert_eq!(root["task"]["state"], "blocked");
    assert_eq!(root["version"], 7);
    let reason = root["task"]["blocked"]["reason"].as_str().unwrap();
    assert!(reason.starts_with("BLOCKED:"));
    assert!(reason.contains("Full evidence in 3 thread replies for attempt 1."));
    assert!(reason.encode_utf16().count() <= 1000);
    assert!(root["task"]["result"].is_null());

    let messages = f.queue.snapshot().await.unwrap();
    let (body, delivery_id) = board_update(&messages);
    assert_eq!(delivery_id, "work:7:1:blocked:7");
    assert!(body.contains(reason));
    assert!(!body.contains("done"));
    assert!(!body.contains("private-proof"));
    consumer.stop().await;
}
