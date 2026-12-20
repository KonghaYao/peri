use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport, McpResourceSubscription};
use peri_acp_types::session::{MessageQueue, MessageSource, SessionInbox};
use peri_acp_types::tools::{BaseTool, ToolContext, ToolOutput};
use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult, Usage};
use peri_agent::session::async_router::AsyncRouter;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::execution::Execution;
use super::protocol::{Assignment, Client};
use super::BoardTaskConsumer;
use crate::host::interaction_router::SessionInteractionRouter;
use crate::transport::types::{AcpError, IncomingMessage, RequestId};
use crate::transport::AcpTransport;

#[derive(Default)]
struct Wire {
    calls: Mutex<Vec<(String, Value)>>,
    updates: Mutex<Option<tokio::sync::mpsc::Sender<String>>>,
    page: Mutex<Value>,
    grant: Mutex<Value>,
    grants: Mutex<HashMap<String, Value>>,
    lose_claim: AtomicBool,
    lose_lease: AtomicBool,
    lose_result: AtomicBool,
    lose_ack: AtomicBool,
    fail_listen: AtomicBool,
    hold_poll: AtomicBool,
    poll_entered: tokio::sync::Notify,
    poll_release: tokio::sync::Notify,
    result_error: Mutex<Option<String>>,
    renew_reply: Mutex<Option<Value>>,
}

impl Wire {
    fn ready() -> Self {
        Self {
            grant: Mutex::new(json!({
                "taskId":"7","epoch":3,"actor":"inspector","employment":"employee",
                "kind":"review","prompt":"verify docs","leaseSeconds":120
            })),
            page: Mutex::new(json!({
                "active":true,"tasks":[{"id":"7","kind":"review","actor":"inspector"}],
                "deliveries":[],"leases":[]
            })),
            ..Self::default()
        }
    }

    fn arguments(&self, name: &str) -> Vec<Value> {
        self.calls
            .lock()
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, args)| args.clone())
            .collect()
    }

    fn signal(&self) {
        self.updates
            .lock()
            .as_ref()
            .unwrap()
            .try_send("board://changes".to_string())
            .unwrap();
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

    async fn subscribe_instance_resource(
        &self,
        instance: &str,
        uri: &str,
    ) -> Result<McpResourceSubscription, String> {
        assert_eq!(instance, "board");
        assert_eq!(uri, "board://changes");
        self.calls.lock().push(("subscribe".to_owned(), json!({})));
        if self.fail_listen.load(Ordering::SeqCst) {
            return Err("subscription unavailable".into());
        }
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        *self.updates.lock() = Some(tx);
        Ok(McpResourceSubscription::new(rx, CancellationToken::new()))
    }

    async fn call_instance_tool(
        &self,
        instance: &str,
        tool: &str,
        args: Value,
        meta: Option<Value>,
    ) -> Result<String, String> {
        assert_eq!(instance, "board");
        assert_eq!(meta, Some(json!({"peri/boardConsumer":"secret"})));
        assert!(!args.to_string().contains("secret"));
        self.calls.lock().push((tool.to_owned(), args.clone()));
        let result = match tool {
            "BoardClose" => json!({}),
            "BoardPoll" => {
                let page = self.page.lock().clone();
                if self.hold_poll.swap(false, Ordering::SeqCst) {
                    self.poll_entered.notify_one();
                    self.poll_release.notified().await;
                }
                page
            }
            "BoardClaim" => {
                // Connected session views claim without a readiness or
                // generation handshake; scope checks live in the board crate.
                let task_id = args["taskId"].as_str().expect("task id").to_owned();
                let grant = if task_id == "7" {
                    self.grant.lock().clone()
                } else {
                    self.grants
                        .lock()
                        .get(&task_id)
                        .cloned()
                        .expect("missing grant fixture")
                };
                assert_eq!(grant["taskId"], task_id);
                let epoch = grant["epoch"].as_u64().expect("epoch");
                {
                    let mut page = self.page.lock();
                    if let Some(tasks) = page["tasks"].as_array_mut() {
                        tasks.retain(|task| task["id"] != task_id);
                    }
                    if !page["leases"]
                        .as_array()
                        .is_some_and(|leases| leases.iter().any(|lease| lease["taskId"] == task_id))
                    {
                        page["leases"]
                            .as_array_mut()
                            .expect("leases array")
                            .push(json!({"taskId":task_id,"epoch":epoch}));
                    }
                }
                if self.lose_claim.swap(false, Ordering::SeqCst) {
                    return Err("lost grant reply".into());
                }
                grant
            }
            "BoardRenew" => {
                if self.lose_lease.load(Ordering::SeqCst) {
                    return Err("claim_lost".into());
                }
                if let Some(reply) = self.renew_reply.lock().clone() {
                    return Ok(reply.to_string());
                }
                let task_id = args["taskId"].clone();
                let epoch = args["epoch"].clone();
                json!({"taskId":task_id,"epoch":epoch,"active":true,"until":0})
            }
            "BoardResult" => {
                if let Some(error) = self.result_error.lock().take() {
                    return Err(error);
                }
                if self.lose_result.swap(false, Ordering::SeqCst) {
                    return Err("connection resetting".to_string());
                }
                *self.page.lock() = json!({"active":false,"tasks":[],"leases":[],"deliveries":[{"id":"done","text":"inspect the result"}]});
                json!({})
            }
            "BoardDeliveryAck" => {
                if self.lose_ack.swap(false, Ordering::SeqCst) {
                    return Err("missing ACK".into());
                }
                self.page.lock()["deliveries"] = json!([]);
                json!({})
            }
            _ => return Err(format!("unexpected {tool}")),
        };
        Ok(result.to_string())
    }
}

struct Model {
    params: Mutex<Vec<AgentRunParams>>,
    answer: Value,
    outcome: Mutex<Option<AgentRunResult>>,
    wait: AtomicBool,
    forgotten: AtomicBool,
    injected: Mutex<Vec<Vec<String>>>,
    submit_inputs: Vec<Value>,
    outputs: Mutex<Vec<ToolOutput>>,
}

#[async_trait]
impl AgentExecutor for Model {
    fn forget_run(&self, _run_id: &str) {
        self.forgotten.store(true, Ordering::SeqCst);
    }

    async fn execute(&self, params: AgentRunParams) -> AgentRunResult {
        self.params.lock().push(params);
        self.finish().await
    }

    async fn execute_with_tools(
        &self,
        params: AgentRunParams,
        tools: Vec<Box<dyn BaseTool>>,
    ) -> AgentRunResult {
        self.params.lock().push(params);
        self.injected
            .lock()
            .push(tools.iter().map(|tool| tool.name().to_string()).collect());
        for input in &self.submit_inputs {
            let tool = tools
                .iter()
                .find(|tool| tool.name() == "BoardSubmit")
                .expect("BoardSubmit must be injected into board runs");
            let output = tool
                .invoke_output(input.clone(), ToolContext::new(&[], ""))
                .await
                .expect("BoardSubmit must return a typed output");
            self.outputs.lock().push(output);
        }
        self.finish().await
    }
}

impl Model {
    async fn finish(&self) -> AgentRunResult {
        if self.wait.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if let Some(outcome) = self.outcome.lock().clone() {
            return outcome;
        }
        AgentRunResult::Ok {
            output: self.answer.clone(),
            usage: Usage { output_tokens: 1 },
            model: None,
            tool_count: None,
            token_count: None,
            phase: None,
            duration_ms: None,
        }
    }
}

struct Fixture {
    wire: Arc<Wire>,
    model: Arc<Model>,
    queue: Arc<MessageQueue>,
    mode: Arc<CoordinatorMode>,
}

impl Fixture {
    fn new(answer: Value) -> Self {
        Self::with_submits(answer, Vec::new())
    }

    fn with_submits(answer: Value, submit_inputs: Vec<Value>) -> Self {
        Self {
            wire: Arc::new(Wire::ready()),
            model: Arc::new(Model {
                params: Mutex::new(Vec::new()),
                answer,
                outcome: Mutex::new(None),
                wait: AtomicBool::new(false),
                forgotten: AtomicBool::new(false),
                injected: Mutex::new(Vec::new()),
                submit_inputs,
                outputs: Mutex::new(Vec::new()),
            }),
            queue: Arc::new(MessageQueue::new()),
            mode: Arc::new(CoordinatorMode::new(true)),
        }
    }

    async fn start(&self) -> Result<BoardTaskConsumer, String> {
        self.start_with_ui(Weak::new()).await
    }

    async fn start_with_ui(
        &self,
        ui: Weak<SessionInteractionRouter>,
    ) -> Result<BoardTaskConsumer, String> {
        BoardTaskConsumer::start(
            self.wire.clone(),
            "secret".to_owned(),
            self.model.clone(),
            SessionInbox::new(self.queue.clone()).handle(),
            self.mode.clone(),
            "session".into(),
            ui,
        )
        .await
    }
}

#[derive(Default)]
struct RecordingTransport {
    notifications: Mutex<Vec<(String, Value)>>,
}

#[async_trait]
impl AcpTransport for RecordingTransport {
    async fn send_request(&self, _method: &str, _params: Value) -> Result<Value, AcpError> {
        Ok(Value::Null)
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<(), AcpError> {
        self.notifications.lock().push((method.to_owned(), params));
        Ok(())
    }

    async fn recv(&self) -> Option<IncomingMessage> {
        None
    }

    async fn send_response(
        &self,
        _id: RequestId,
        _result: Result<Value, AcpError>,
    ) -> Result<(), AcpError> {
        Ok(())
    }
}

async fn eventually(condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Board consumer did not reach expected state");
}

#[tokio::test]
async fn failed_subscribe_never_admits_work() {
    let f = Fixture::new(json!("ignored"));
    f.wire.fail_listen.store(true, Ordering::SeqCst);
    assert!(f.start().await.is_err());
    {
        let calls = f.wire.calls.lock();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "subscribe");
    }
    assert!(f.wire.arguments("BoardConsumerReady").is_empty());
    assert!(f.model.params.lock().is_empty());
}

#[tokio::test]
async fn claim_needs_no_ready_handshake_or_generation_ownership() {
    let f = Fixture::new(json!("ignored"));
    let args = json!({"taskId":"7","claimId":"gate"});
    let meta = Some(json!({"peri/boardConsumer":"secret"}));
    let grant = f
        .wire
        .call_instance_tool("board", "BoardClaim", args, meta)
        .await
        .expect("connected view claims without BoardConsumerReady");
    let grant: Value = serde_json::from_str(&grant).expect("JSON grant");
    assert_eq!(grant["taskId"], "7");
    assert!(f.wire.arguments("BoardConsumerReady").is_empty());
}

#[tokio::test]
async fn baseline_claim_succeeds_without_ready_handshake() {
    let f = Fixture::new(json!("done"));
    let consumer = f.start().await.unwrap();
    eventually(|| f.model.params.lock().len() == 1).await;
    {
        let calls = f.wire.calls.lock();
        assert_eq!(calls[0].0, "subscribe");
        assert_eq!(calls[1].0, "BoardPoll");
        assert!(
            calls.iter().all(|(name, _)| name != "BoardConsumerReady"),
            "readiness handshake is removed: {calls:?}"
        );
        let claim = calls
            .iter()
            .position(|(name, _)| name == "BoardClaim")
            .expect("baseline task must be claimed");
        assert!(
            claim > 1,
            "baseline claim follows the initial snapshot: {calls:?}"
        );
    }
    consumer.stop().await;
}

#[tokio::test]
async fn lost_grant_reuses_intent_and_revocation_never_attempts_a_result() {
    let f = Fixture::new(json!("ignored"));
    f.model.wait.store(true, Ordering::SeqCst);
    f.wire.lose_claim.store(true, Ordering::SeqCst);
    let consumer = f.start().await.unwrap();
    eventually(|| f.model.params.lock().len() == 1).await;
    let claims = f.wire.arguments("BoardClaim");
    assert_eq!(claims.len(), 2);
    assert_eq!(claims[0], claims[1]);
    *f.wire.page.lock() = json!({
        "active":false,"tasks":[],"deliveries":[],"leases":[{"taskId":"7","epoch":4}]
    });
    f.wire.signal();
    eventually(|| f.model.forgotten.load(Ordering::SeqCst)).await;
    assert!(!f.mode.board_pending());
    assert!(f.wire.arguments("BoardResult").is_empty());
    assert!(f.wire.arguments("BoardRelease").is_empty());
    consumer.stop().await;
}

#[tokio::test(start_paused = true)]
async fn long_claim_renews_until_lost_then_cancels_the_worker() {
    let f = Fixture::new(json!("ignored"));
    f.model.wait.store(true, Ordering::SeqCst);
    let consumer = f.start().await.unwrap();
    eventually(|| f.model.params.lock().len() == 1).await;
    tokio::time::advance(Duration::from_secs(39)).await;
    assert!(f.wire.arguments("BoardRenew").is_empty());
    tokio::time::advance(Duration::from_secs(1)).await;
    eventually(|| f.wire.arguments("BoardRenew").len() == 1).await;
    let renewed = f.wire.arguments("BoardRenew")[0].clone();
    assert_eq!(
        renewed["claimId"],
        f.wire.arguments("BoardClaim")[0]["claimId"]
    );
    assert_eq!(renewed["epoch"], 3);
    assert_eq!(renewed["taskId"], "7");
    f.wire.lose_lease.store(true, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(40)).await;
    eventually(|| f.model.forgotten.load(Ordering::SeqCst)).await;
    assert_eq!(f.wire.arguments("BoardRenew")[1], renewed);
    assert!(f.wire.arguments("BoardResult").is_empty());
    consumer.stop().await;
}

#[tokio::test(start_paused = true)]
async fn malformed_or_mismatched_renew_replies_fail_closed() {
    let cases = [
        (
            "inactive",
            json!({"taskId":"7","epoch":3,"active":false,"until":0}),
        ),
        ("missing-active", json!({"taskId":"7","epoch":3,"until":0})),
        (
            "non-boolean-active",
            json!({"taskId":"7","epoch":3,"active":"true","until":0}),
        ),
        (
            "null-active",
            json!({"taskId":"7","epoch":3,"active":null,"until":0}),
        ),
        (
            "task-mismatch",
            json!({"taskId":"8","epoch":3,"active":true,"until":0}),
        ),
        (
            "epoch-mismatch",
            json!({"taskId":"7","epoch":4,"active":true,"until":0}),
        ),
        (
            "missing-task-id",
            json!({"epoch":3,"active":true,"until":0}),
        ),
        (
            "missing-epoch",
            json!({"taskId":"7","active":true,"until":0}),
        ),
    ];
    for (label, reply) in cases {
        let f = Fixture::new(json!("ignored"));
        f.model.wait.store(true, Ordering::SeqCst);
        *f.wire.renew_reply.lock() = Some(reply);
        let outcome = tokio::time::timeout(
            Duration::from_secs(60),
            run_claim(&f, "implementation", &format!("claim-{label}")),
        )
        .await
        .unwrap_or_else(|_| panic!("{label}: invalid renewal must not continue execution"));
        assert!(outcome.is_ok(), "{label}: {outcome:?}");
        assert!(f.model.forgotten.load(Ordering::SeqCst), "{label}");
        assert_eq!(f.wire.arguments("BoardRenew").len(), 1, "{label}");
        let results = f.wire.arguments("BoardResult");
        assert_eq!(results.len(), 1, "{label}");
        assert_eq!(results[0]["status"], "blocked", "{label}");
        assert_eq!(
            results[0]["result"],
            "Lease renewal unconfirmed. Check partial changes before retrying.",
            "{label}"
        );
        assert_eq!(f.model.params.lock().len(), 1, "{label}");
        assert!(f.wire.arguments("BoardRelease").is_empty(), "{label}");
    }
}

#[test]
fn jobs_conflict_only_on_the_same_explicit_actor() {
    let work = super::Job::Work {
        actor: "alice".into(),
        epoch: 3,
    };
    assert!(work.conflicts("alice"));
    assert!(!work.conflicts("bob"));
    assert!(!work.conflicts("contractor/8/1"));
    let reply = super::Job::Delivery {
        employee: Some("bob".into()),
    };
    assert!(reply.conflicts("bob"));
    assert!(!reply.conflicts("alice"));
    let public = super::Job::Delivery { employee: None };
    assert!(!public.conflicts("alice"));
    assert!(!public.conflicts("bob"));
}

#[tokio::test]
async fn one_scan_claims_every_independent_task_without_kind_serialization() {
    let f = Fixture::new(json!("done"));
    f.model.wait.store(true, Ordering::SeqCst);
    *f.wire.page.lock() = json!({
        "active":true,
        "tasks":[
            {"id":"7","kind":"implementation","actor":"contractor/7/1"},
            {"id":"8","kind":"implementation","actor":"contractor/8/1"},
            {"id":"9","kind":"research","actor":"contractor/9/1"}
        ],
        "deliveries":[],
        "leases":[]
    });
    {
        let mut grant = f.wire.grant.lock();
        grant["kind"] = json!("implementation");
        grant["actor"] = json!("contractor/7/1");
        grant["employment"] = json!("contractor");
    }
    {
        let mut grants = f.wire.grants.lock();
        for (id, kind) in [("8", "implementation"), ("9", "research")] {
            grants.insert(
                id.into(),
                json!({
                    "taskId":id,"epoch":3,"actor":format!("contractor/{id}/1"),
                    "employment":"contractor","kind":kind,"prompt":"work","leaseSeconds":120
                }),
            );
        }
    }
    let consumer = f.start().await.unwrap();
    eventually(|| f.model.params.lock().len() == 3).await;
    let claims = f.wire.arguments("BoardClaim");
    assert_eq!(claims.len(), 3);
    let mut task_ids: Vec<_> = claims
        .iter()
        .map(|args| args["taskId"].as_str().unwrap().to_owned())
        .collect();
    task_ids.sort();
    assert_eq!(task_ids, ["7", "8", "9"]);
    let run_ids: std::collections::HashSet<_> = f
        .model
        .params
        .lock()
        .iter()
        .map(|params| params.run_id.clone())
        .collect();
    assert_eq!(run_ids.len(), 3);
    consumer.stop().await;
}

#[tokio::test]
async fn local_running_limit_caps_one_scan_at_sixteen() {
    let f = Fixture::new(json!("done"));
    f.model.wait.store(true, Ordering::SeqCst);
    let mut tasks = Vec::new();
    {
        let mut grants = f.wire.grants.lock();
        for n in 0..17 {
            let id = (n + 8).to_string();
            tasks.push(json!({"id":id,"actor":format!("contractor/{id}/1")}));
            grants.insert(
                id.clone(),
                json!({
                    "taskId":id,"epoch":1,"actor":format!("contractor/{id}/1"),
                    "employment":"contractor","kind":"implementation","prompt":"work","leaseSeconds":120
                }),
            );
        }
    }
    *f.wire.page.lock() = json!({"active":true,"tasks":tasks,"deliveries":[],"leases":[]});
    let consumer = f.start().await.unwrap();
    eventually(|| f.model.params.lock().len() == super::MAX_RUNNING).await;
    assert_eq!(f.wire.arguments("BoardClaim").len(), super::MAX_RUNNING);
    assert_eq!(f.wire.page.lock()["tasks"].as_array().unwrap().len(), 1);
    consumer.stop().await;
}

#[tokio::test]
async fn print_wait_covers_delivery_until_inbox_and_ack_have_settled() {
    let f = Fixture::new(json!({"status":"completed","result":"PASS file verified"}));
    f.mode.set_active(true);
    f.mode.wait_for_board_delivery();
    f.wire.lose_ack.store(true, Ordering::SeqCst);
    let consumer = f.start().await.unwrap();
    eventually(|| f.wire.arguments("BoardDeliveryAck").len() == 1).await;
    assert_eq!(f.mode.board_wait_count(), 1);
    assert_eq!(f.queue.len().await.unwrap(), 1);
    eventually(|| f.mode.board_wait_count() == 0).await;
    assert_eq!(f.wire.arguments("BoardDeliveryAck").len(), 2);
    consumer.stop().await;
}

#[tokio::test]
async fn one_claim_and_one_mq_entry_even_when_both_receipts_are_lost() {
    let f = Fixture::new(json!(
        r#"{"status":"completed","result":"PASS file verified"}"#
    ));
    f.wire.lose_result.store(true, Ordering::SeqCst);
    f.wire.lose_ack.store(true, Ordering::SeqCst);
    let consumer = f.start().await.unwrap();
    eventually(|| f.wire.arguments("BoardDeliveryAck").len() == 2).await;
    assert!(!f.mode.board_pending());
    assert_eq!(f.model.params.lock().len(), 1);
    let params = f.model.params.lock()[0].clone();
    assert_eq!(params.allowed_tools.unwrap(), vec!["Read", "Glob", "Grep"]);
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0], results[1]);
    assert_eq!(
        results[0]["claimId"],
        f.wire.arguments("BoardClaim")[0]["claimId"]
    );
    assert_eq!(results[0]["runId"], params.run_id);
    assert_eq!(results[0]["epoch"], 3);
    assert_eq!(results[0]["status"], "completed");
    assert!(results[0].get("followUps").is_none());
    let snapshot = f.queue.snapshot().await.unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].source, MessageSource::McpNotification);
    assert!(snapshot[0].policy.notifies_execution());
    // A replay outside the first consumer round still has the same MQ ID.
    f.wire.page.lock()["deliveries"] = json!([{"id":"done","text":"inspect the result"}]);
    f.wire.signal();
    eventually(|| f.wire.arguments("BoardDeliveryAck").len() == 3).await;
    assert_eq!(f.queue.len().await.unwrap(), 1);
    consumer.stop().await;
    let calls = f.wire.calls.lock();
    assert_eq!(calls[0].0, "subscribe");
    assert_eq!(calls[1].0, "BoardPoll");
    let claim = calls
        .iter()
        .position(|(name, _)| name == "BoardClaim")
        .expect("baseline reconcile must claim the task");
    assert!(claim > 1);
    assert!(
        calls.iter().all(|(name, _)| name != "BoardConsumerReady"),
        "readiness handshake is removed: {calls:?}"
    );
    assert_eq!(calls.last().unwrap().0, "BoardClose");
}

#[tokio::test]
async fn implementation_tasks_inherit_full_subagent_tools_while_read_only_kinds_stay_narrow() {
    for employment in ["contractor", "employee"] {
        let f = Fixture::new(json!({"status":"completed","result":"implemented"}));
        f.wire.page.lock()["tasks"][0]["kind"] = json!("implementation");
        {
            let mut grant = f.wire.grant.lock();
            grant["kind"] = json!("implementation");
            grant["employment"] = json!(employment);
        }
        let consumer = f.start().await.unwrap();
        eventually(|| !f.wire.arguments("BoardResult").is_empty()).await;
        let params = f.model.params.lock()[0].clone();
        assert_eq!(
            params.allowed_tools, None,
            "{employment} implementation must inherit the full subagent tool set"
        );
        consumer.stop().await;
    }
    for kind in ["investigation", "review", "verification", "research"] {
        let f = Fixture::new(json!({"status":"completed","result":"PASS verified"}));
        f.wire.page.lock()["tasks"][0]["kind"] = json!(kind);
        f.wire.grant.lock()["kind"] = json!(kind);
        let consumer = f.start().await.unwrap();
        eventually(|| !f.wire.arguments("BoardResult").is_empty()).await;
        let params = f.model.params.lock()[0].clone();
        assert_eq!(
            params.allowed_tools,
            Some(vec![
                "Read".to_string(),
                "Glob".to_string(),
                "Grep".to_string()
            ]),
            "{kind} must remain read-only"
        );
        consumer.stop().await;
    }
}

#[tokio::test]
async fn follow_ups_require_a_bounded_employee_grant_and_a_completed_report() {
    let valid = json!([
        {"text":"confirm source", "target":"self"},
        {"text":"compare docs", "target":"contractor"}
    ]);
    let entry = json!({"text":"research", "target":"self"});
    let mut cases = vec![
        (
            true,
            "employee",
            "research",
            "completed",
            valid.clone(),
            true,
        ),
        (
            false,
            "employee",
            "research",
            "completed",
            valid.clone(),
            false,
        ),
        (
            true,
            "contractor",
            "research",
            "completed",
            valid.clone(),
            false,
        ),
        (
            true,
            "employee",
            "review",
            "completed",
            valid.clone(),
            false,
        ),
        (
            true,
            "employee",
            "verification",
            "completed",
            valid.clone(),
            false,
        ),
        (true, "employee", "research", "failed", valid.clone(), false),
    ];
    for invalid in [
        json!(vec![entry; 5]),
        json!([{"text":"x".repeat(501),"target":"self"}]),
        json!([{"text":" ","target":"contractor"}]),
        json!([{"text":"research","target":"coordinator"}]),
        json!([{"text":"research","target":"self","kind":"implementation"}]),
    ] {
        cases.push((true, "employee", "research", "completed", invalid, false));
    }
    for (allow, employment, kind, status, items, accepted) in cases {
        let f = Fixture::new(json!({
            "status":status, "result":"PASS evidence", "followUps":items,
        }));
        f.wire.page.lock()["tasks"][0]["kind"] = json!(kind);
        {
            let mut grant = f.wire.grant.lock();
            grant["kind"] = json!(kind);
            grant["employment"] = json!(employment);
            grant["canDelegate"] = json!(allow);
        }
        let consumer = f.start().await.unwrap();
        eventually(|| !f.wire.arguments("BoardResult").is_empty()).await;
        let receipt = &f.wire.arguments("BoardResult")[0];
        if accepted {
            assert_eq!(receipt["status"], "completed");
            assert_eq!(receipt["followUps"], valid);
        } else {
            assert_eq!(receipt["status"], "blocked");
            assert!(receipt.get("followUps").is_none());
        }
        consumer.stop().await;
    }
}

#[tokio::test]
async fn model_exit_and_rejected_review_do_not_pass() {
    for answer in [
        json!("I finished"),
        json!({"status":"completed","result":"FAIL missing CLI"}),
        json!({"status":"completed","result":"PASS"}),
        json!({"status":"completed","result":"PASSABLE"}),
    ] {
        let f = Fixture::new(answer);
        let consumer = f.start().await.unwrap();
        eventually(|| !f.wire.arguments("BoardResult").is_empty()).await;
        assert_eq!(f.wire.arguments("BoardResult")[0]["status"], "blocked");
        consumer.stop().await;
    }
}

#[tokio::test]
async fn employee_question_is_read_only_and_never_claims_or_wakes_lead() {
    let f = Fixture::new(json!("See the migration report."));
    *f.wire.page.lock() = json!({
        "active":false,"tasks":[],"leases":[],
        "deliveries":[{"id":"ask","text":"why?","actor":"alice","taskId":"9"}]
    });
    let consumer = f.start().await.unwrap();
    eventually(|| !f.wire.arguments("BoardDeliveryAck").is_empty()).await;
    assert!(f.wire.arguments("BoardClaim").is_empty());
    assert_eq!(
        f.wire.arguments("BoardDeliveryAck")[0]["reply"],
        "See the migration report."
    );
    assert_eq!(f.queue.len().await.unwrap(), 0);
    assert_eq!(
        f.model.params.lock()[0].allowed_tools.clone().unwrap(),
        vec!["Read", "Glob", "Grep"]
    );
    consumer.stop().await;
}

#[tokio::test]
async fn reconnect_does_not_restart_live_claim_and_shutdown_settles_it() {
    let f = Fixture::new(json!("ignored"));
    f.model.wait.store(true, Ordering::SeqCst);
    let consumer = f.start().await.unwrap();
    eventually(|| f.model.params.lock().len() == 1).await;
    assert!(f.mode.board_pending());
    f.wire.updates.lock().take();
    eventually(|| f.wire.arguments("subscribe").len() == 2).await;
    eventually(|| f.wire.arguments("BoardPoll").len() >= 3).await;
    assert_eq!(f.model.params.lock().len(), 1);
    assert!(f.wire.arguments("BoardConsumerReady").is_empty());
    let draining = consumer.stop();
    drop(draining);
    // A caller which lost its connection cannot cancel the shutdown itself.
    tokio::join!(consumer.stop(), consumer.stop());
    consumer.stop().await;
    assert_eq!(f.wire.arguments("BoardResult")[0]["status"], "blocked");
    assert_eq!(f.wire.arguments("BoardClose").len(), 1);
    assert!(!f.mode.board_pending());
}

#[tokio::test]
async fn reconnect_baseline_claims_queued_task_without_readiness_gate() {
    let f = Fixture::new(json!("ignored"));
    f.model.wait.store(true, Ordering::SeqCst);
    let consumer = f.start().await.unwrap();
    eventually(|| f.model.params.lock().len() == 1).await;
    // Another session/process queued task 8 while this subscription was lost.
    *f.wire.page.lock() = json!({
        "active":true,
        "tasks":[{"id":"8","kind":"implementation","actor":"contractor/8/1"}],
        "deliveries":[],
        "leases":[{"taskId":"7","epoch":3}]
    });
    f.wire.grants.lock().insert(
        "8".into(),
        json!({
            "taskId":"8","epoch":5,"actor":"contractor/8/1","employment":"contractor",
            "kind":"implementation","prompt":"queued work","leaseSeconds":120
        }),
    );
    f.wire.updates.lock().take();
    eventually(|| f.model.params.lock().len() == 2).await;
    assert_eq!(f.wire.arguments("subscribe").len(), 2);
    assert!(f.wire.arguments("BoardConsumerReady").is_empty());
    let claims = f.wire.arguments("BoardClaim");
    assert!(claims.iter().any(|args| args["taskId"] == "8"));
    assert_eq!(
        claims.iter().filter(|args| args["taskId"] == "7").count(),
        1,
        "live claim must not be restarted across reconnect"
    );
    assert!(f.mode.board_pending());
    consumer.stop().await;
    assert_eq!(f.wire.arguments("BoardClose").len(), 1);
}

#[tokio::test]
async fn remote_change_notification_repolls_claims_and_notifies_ui() {
    let f = Fixture::new(json!("done"));
    *f.wire.page.lock() = json!({
        "active":false,"tasks":[],"deliveries":[],"leases":[]
    });
    let transport = Arc::new(RecordingTransport::default());
    let router = Arc::new(SessionInteractionRouter::new(
        "session",
        Arc::new(tokio::sync::Mutex::new(())),
    ));
    router
        .register_connection("conn-1", Arc::clone(&transport) as Arc<dyn AcpTransport>)
        .expect("endpoint registration");
    let consumer = f.start_with_ui(Arc::downgrade(&router)).await.unwrap();
    eventually(|| f.wire.arguments("BoardPoll").len() >= 2).await;
    transport.notifications.lock().clear();
    let polls_before = f.wire.arguments("BoardPoll").len();
    // Another process commits task 8 to the shared board. The board crate
    // turns its data_version poll into `board://changes`; the consumer must
    // mark dirty, re-poll, claim, and notify the ACP/TUI view.
    *f.wire.page.lock() = json!({
        "active":true,
        "tasks":[{"id":"8","kind":"review","actor":"reviewer"}],
        "deliveries":[],
        "leases":[]
    });
    f.wire.grants.lock().insert(
        "8".into(),
        json!({
            "taskId":"8","epoch":5,"actor":"reviewer","employment":"employee",
            "kind":"review","prompt":"verify external work","leaseSeconds":120
        }),
    );
    let notified_at = tokio::time::Instant::now();
    f.wire.signal();
    eventually(|| f.model.params.lock().len() == 1).await;
    assert!(
        notified_at.elapsed() < Duration::from_secs(1),
        "cross-process signal latency must stay bounded: {:?}",
        notified_at.elapsed()
    );
    assert!(f.wire.arguments("BoardPoll").len() > polls_before);
    assert!(f
        .wire
        .arguments("BoardClaim")
        .iter()
        .any(|args| args["taskId"] == "8"));
    eventually(|| {
        transport
            .notifications
            .lock()
            .iter()
            .any(|(method, params)| method == "board/changed" && params["sessionId"] == "session")
    })
    .await;
    assert!(f.wire.arguments("BoardConsumerReady").is_empty());
    consumer.stop().await;
}

#[tokio::test]
async fn change_signal_during_inflight_stale_poll_is_not_lost() {
    let f = Fixture::new(json!("done"));
    *f.wire.page.lock() = json!({
        "active":false,"tasks":[],"deliveries":[],"leases":[]
    });
    let consumer = f.start().await.unwrap();
    eventually(|| f.wire.arguments("BoardPoll").len() >= 2).await;
    // Hold the next poll after it snapshots the old empty page.
    f.wire.hold_poll.store(true, Ordering::SeqCst);
    f.wire.signal();
    tokio::time::timeout(Duration::from_secs(1), f.wire.poll_entered.notified())
        .await
        .expect("consumer entered the held poll");
    // Commit while the poll is in flight: its stale snapshot misses task 8.
    *f.wire.page.lock() = json!({
        "active":true,
        "tasks":[{"id":"8","kind":"implementation","actor":"contractor/8/1"}],
        "deliveries":[],
        "leases":[]
    });
    f.wire.grants.lock().insert(
        "8".into(),
        json!({
            "taskId":"8","epoch":5,"actor":"contractor/8/1","employment":"contractor",
            "kind":"implementation","prompt":"work","leaseSeconds":120
        }),
    );
    f.wire.signal();
    let polls_before_release = f.wire.arguments("BoardPoll").len();
    f.wire.poll_release.notify_one();
    eventually(|| f.model.params.lock().len() == 1).await;
    assert!(
        f.wire.arguments("BoardPoll").len() > polls_before_release,
        "buffered change signal must trigger a fresh poll after the stale one"
    );
    assert!(f
        .wire
        .arguments("BoardClaim")
        .iter()
        .any(|args| args["taskId"] == "8"));
    consumer.stop().await;
}

fn grant(kind: &str) -> Assignment {
    serde_json::from_value(json!({
        "taskId": "7",
        "epoch": 3,
        "actor": "inspector",
        "prompt": "verify docs",
        "kind": kind,
        "employment": "employee",
        "canDelegate": false,
        "leaseSeconds": 120
    }))
    .expect("grant fixture must deserialize")
}

async fn run_claim(f: &Fixture, kind: &str, claim_id: &str) -> Result<(), String> {
    let execution = Execution {
        client: Client {
            pool: f.wire.clone(),
            token: "secret".into(),
        },
        executor: f.model.clone() as Arc<dyn AgentExecutor>,
        router: AsyncRouter::new(SessionInbox::new(f.queue.clone()).handle()),
        shutdown: CancellationToken::new(),
    };
    execution
        .run(grant(kind), claim_id.to_owned(), CancellationToken::new())
        .await
}

#[tokio::test]
async fn submit_tool_records_current_claim_once_and_ends_run() {
    let claim_id = "claim-submit";
    let f = Fixture::with_submits(
        json!("done"),
        vec![json!({
            "taskId": "999",
            "epoch": 42,
            "claimId": "forged-claim",
            "runId": "forged-run",
            "status": "completed",
            "result": "implemented and tested"
        })],
    );
    let result = run_claim(&f, "research", claim_id).await;
    assert!(result.is_ok(), "{result:?}");
    let injected = f.model.injected.lock();
    assert_eq!(injected.len(), 1);
    assert!(
        injected[0].iter().any(|name| name == "BoardSubmit"),
        "BoardSubmit must be injected: {:?}",
        injected[0]
    );
    drop(injected);
    let params = f.model.params.lock()[0].clone();
    assert_eq!(
        params.allowed_tools,
        Some(vec!["Read".into(), "Glob".into(), "Grep".into()])
    );
    assert_eq!(params.run_id, format!("board:{claim_id}"));
    assert!(params.prompt.contains("BoardSubmit"));

    let outputs = f.model.outputs.lock();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].is_error(), Some(false));
    drop(outputs);

    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1, "settled submission must not be repeated");
    let receipt = &results[0];
    assert_eq!(receipt["taskId"], "7");
    assert_eq!(receipt["epoch"], 3);
    assert_eq!(receipt["claimId"], claim_id);
    assert_eq!(receipt["runId"], format!("board:{claim_id}"));
    assert_eq!(receipt["status"], "completed");
    assert_eq!(receipt["result"], "implemented and tested");
    assert!(receipt.get("followUps").is_none());
    for forged in ["999", "42", "forged-claim", "forged-run"] {
        assert!(!receipt.to_string().contains(forged), "{receipt}");
    }
}

#[tokio::test]
async fn claim_lost_marks_submission_terminal_without_host_resubmit() {
    let f = Fixture::with_submits(
        json!("done"),
        vec![json!({"status": "completed", "result": "evidence"})],
    );
    *f.wire.result_error.lock() = Some("claim_lost".into());
    let result = run_claim(&f, "research", "claim-lost").await;
    assert!(result.is_ok(), "{result:?}");
    let outputs = f.model.outputs.lock();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].is_error(), Some(false));
    let value: Value = serde_json::from_str(&outputs[0].text).expect("terminal output is JSON");
    assert_eq!(value["accepted"], false);
    assert_eq!(value["terminal"], true);
    assert_eq!(value["reason"], "claim_lost");
    assert_eq!(f.wire.arguments("BoardResult").len(), 1);
}

#[tokio::test]
async fn failed_submit_keeps_open_and_corrected_retry_settles_once() {
    let f = Fixture::with_submits(
        json!("done"),
        vec![
            json!({"status": "completed", "result": "first try"}),
            json!({"status": "completed", "result": "corrected evidence"}),
        ],
    );
    *f.wire.result_error.lock() = Some("connection resetting".into());
    let result = run_claim(&f, "research", "claim-retry").await;
    assert!(result.is_ok(), "{result:?}");
    let outputs = f.model.outputs.lock();
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].is_error(), Some(true));
    assert!(outputs[0].text.contains("connection resetting"));
    assert_eq!(outputs[1].is_error(), Some(false));
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["result"], "first try");
    assert_eq!(results[1]["result"], "corrected evidence");
    assert_eq!(results[1]["claimId"], "claim-retry");
}

#[tokio::test]
async fn non_json_final_text_completes_and_empty_output_fails() {
    let f = Fixture::new(json!("Implemented the fix; tests passed."));
    let result = run_claim(&f, "implementation", "claim-text").await;
    assert!(result.is_ok(), "{result:?}");
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "completed");
    assert_eq!(results[0]["result"], "Implemented the fix; tests passed.");
    assert_eq!(results[0]["runId"], "board:claim-text");

    let f = Fixture::new(json!(""));
    let result = run_claim(&f, "implementation", "claim-empty").await;
    assert!(result.is_ok(), "{result:?}");
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "failed");
    assert!(!results[0]["result"].as_str().unwrap_or_default().is_empty());
}

#[path = "result_test.rs"]
mod result_tests;

#[path = "delivery_test.rs"]
mod delivery_tests;

#[path = "rescan_test.rs"]
mod rescan_tests;
