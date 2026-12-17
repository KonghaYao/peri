use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport, McpResourceSubscription};
use peri_acp_types::session::{MessageQueue, MessageSource, SessionInbox};
use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult, Usage};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::BoardTaskConsumer;

#[derive(Default)]
struct Wire {
    calls: Mutex<Vec<(String, Value)>>,
    updates: Mutex<Option<tokio::sync::mpsc::Sender<String>>>,
    page: Mutex<Value>,
    grant: Mutex<Value>,
    lose_claim: AtomicBool,
    lose_lease: AtomicBool,
    lose_result: AtomicBool,
    lose_ack: AtomicBool,
    fail_listen: AtomicBool,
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
        let mut page = self.page.lock();
        let result = match tool {
            "BoardConsumerReady" | "BoardClose" => json!({}),
            "BoardPoll" => page.clone(),
            "BoardClaim" => {
                assert_eq!(args["taskId"], "7");
                *page = json!({"active":true,"tasks":[],"deliveries":[],"leases":[{"taskId":"7","epoch":3}]});
                if self.lose_claim.swap(false, Ordering::SeqCst) {
                    return Err("lost grant reply".into());
                }
                self.grant.lock().clone()
            }
            "BoardRenew" => {
                if self.lose_lease.load(Ordering::SeqCst) {
                    return Err("claim_lost".into());
                }
                json!({"accepted":true})
            }
            "BoardResult" => {
                if self.lose_result.swap(false, Ordering::SeqCst) {
                    return Err("connection resetting".to_string());
                }
                *page = json!({"active":false,"tasks":[],"leases":[],"deliveries":[{"id":"done","text":"inspect the result"}]});
                json!({})
            }
            "BoardDeliveryAck" => {
                if self.lose_ack.swap(false, Ordering::SeqCst) {
                    return Err("missing ACK".into());
                }
                page["deliveries"] = json!([]);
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
    wait: AtomicBool,
    forgotten: AtomicBool,
}

#[async_trait]
impl AgentExecutor for Model {
    fn forget_run(&self, _run_id: &str) {
        self.forgotten.store(true, Ordering::SeqCst);
    }

    async fn execute(&self, params: AgentRunParams) -> AgentRunResult {
        self.params.lock().push(params);
        if self.wait.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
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
        Self {
            wire: Arc::new(Wire::ready()),
            model: Arc::new(Model {
                params: Mutex::new(Vec::new()),
                answer,
                wait: AtomicBool::new(false),
                forgotten: AtomicBool::new(false),
            }),
            queue: Arc::new(MessageQueue::new()),
            mode: Arc::new(CoordinatorMode::new(true)),
        }
    }

    async fn start(&self) -> Result<BoardTaskConsumer, String> {
        BoardTaskConsumer::start(
            self.wire.clone(),
            "secret".to_owned(),
            self.model.clone(),
            SessionInbox::new(self.queue.clone()).handle(),
            self.mode.clone(),
            "session".into(),
            Weak::new(),
        )
        .await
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
    assert!(f.wire.arguments("BoardConsumerReady").is_empty());
    assert!(f.model.params.lock().is_empty());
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

#[test]
fn shared_root_readers_never_collide_with_a_writer_or_their_own_employee() {
    let reader = super::Job::Work {
        actor: "alice".into(),
        task_id: "7".into(),
        epoch: 3,
        cancel: CancellationToken::new(),
        write: false,
    };
    assert!(reader.conflicts("alice", false));
    assert!(!reader.conflicts("bob", false));
    assert!(reader.conflicts("bob", true));
    let reply = super::Job::Delivery {
        id: "ask".into(),
        employee: Some("bob".into()),
    };
    assert!(reply.conflicts("bob", false));
    assert!(reply.conflicts("alice", true));
    assert!(!reply.conflicts("alice", false));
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
    assert_eq!(calls[2].0, "BoardConsumerReady");
    assert_eq!(calls[2].1["ready"], true);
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
        json!({"status":"completed","result":"PASS 😀".repeat(180)}),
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
    eventually(|| !consumer.ready()).await;
    eventually(|| f.wire.arguments("BoardConsumerReady").len() >= 3).await;
    eventually(|| consumer.ready()).await;
    assert_eq!(f.model.params.lock().len(), 1);
    assert_eq!(f.wire.arguments("BoardConsumerReady")[1]["ready"], false);
    drop(consumer.stop());
    assert!(!consumer.ready());
    // A caller which lost its connection cannot cancel the shutdown itself.
    tokio::join!(consumer.stop(), consumer.stop());
    consumer.stop().await;
    assert_eq!(f.wire.arguments("BoardResult")[0]["status"], "blocked");
    assert_eq!(f.wire.arguments("BoardClose").len(), 1);
    assert!(!f.mode.board_pending());
}
