//! Board concurrency regressions: one consuming session dispatches multiple
//! eligible tasks at once, bounded locally, while same-resource work serializes.
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport};
use peri_acp_types::session::{MessageQueue, SessionInbox};
use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult, Usage};
use serde_json::{json, Value};

use super::BoardTaskConsumer;

const ACTOR: &str = "local:user:test+peri";
const DEADLINE: &str = "2099-01-01T00:00:00Z";

async fn until(condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

struct Wire {
    calls: Mutex<Vec<(String, Value)>>,
    order: Mutex<Vec<String>>,
    tasks: Mutex<HashMap<String, Value>>,
    proofs: Mutex<HashMap<String, String>>,
    events: Mutex<VecDeque<Value>>,
    cursor: AtomicUsize,
    reconnects: AtomicUsize,
    events_delay_ms: AtomicU64,
}

impl Default for Wire {
    fn default() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            order: Mutex::new(Vec::new()),
            tasks: Mutex::new(HashMap::new()),
            proofs: Mutex::new(HashMap::new()),
            events: Mutex::new(VecDeque::new()),
            cursor: AtomicUsize::new(0),
            reconnects: AtomicUsize::new(0),
            events_delay_ms: AtomicU64::new(20),
        }
    }
}

impl Wire {
    fn set_events_delay(&self, delay: Duration) {
        self.events_delay_ms
            .store(delay.as_millis() as u64, Ordering::SeqCst);
    }

    fn add_task(&self, id: &str, resource: Option<&str>, needs: &[&str]) {
        let mut labels = serde_json::Map::new();
        if let Some(resource) = resource {
            labels.insert("resource".into(), json!(resource));
        }
        let message = json!({
            "channel":"work",
            "text": format!("task {id}"),
            "id": id,
            "version": 1,
            "createdAt": "2026-12-20T00:00:00Z",
            "labels": labels,
            "task": {
                "state":"ready",
                "epoch": 0,
                "needs": needs,
                "claim": null,
                "for": ACTOR,
                "result": null,
                "reason": null,
                "blocked": null,
                "revisionReason": null,
                "retryReason": null
            }
        });
        let mut tasks = self.tasks.lock();
        tasks.insert(id.to_owned(), message);
        drop(tasks);
        self.order.lock().push(id.to_owned());
    }

    fn args(&self, name: &str) -> Vec<Value> {
        self.calls
            .lock()
            .iter()
            .filter(|(tool, _)| tool == name)
            .map(|(_, args)| args.clone())
            .collect()
    }

    fn state(&self, id: &str) -> String {
        self.tasks.lock()[id]["task"]["state"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn cancel(&self, id: &str) {
        let mut tasks = self.tasks.lock();
        let root = tasks.get_mut(id).unwrap();
        root["task"]["state"] = json!("canceled");
        root["task"]["reason"] = json!("canceled");
        root["task"]["claim"] = Value::Null;
        root["version"] = json!(root["version"].as_u64().unwrap_or(0) + 1);
        let message = root.clone();
        drop(tasks);
        self.events
            .lock()
            .push_back(json!({"type":"task.canceled","message":message}));
    }

    fn claim_ready(&self) -> Option<Value> {
        let order = self.order.lock().clone();
        let mut tasks = self.tasks.lock();
        let id = order.into_iter().find(|id| {
            let root = &tasks[id];
            let task = &root["task"];
            if task["state"] != "ready" {
                return false;
            }
            task["needs"].as_array().is_some_and(|needs| {
                needs.iter().all(|need| {
                    need.as_str().is_some_and(|need| {
                        tasks
                            .get(need)
                            .is_some_and(|dependency| dependency["task"]["state"] == "completed")
                    })
                })
            })
        })?;
        let root = tasks.get_mut(&id).unwrap();
        let epoch = root["task"]["epoch"].as_u64().unwrap_or(0) + 1;
        root["task"]["state"] = json!("claimed");
        root["task"]["epoch"] = json!(epoch);
        root["task"]["claim"] = json!({"actor": ACTOR, "until": DEADLINE});
        root["version"] = json!(root["version"].as_u64().unwrap_or(0) + 1);
        let message = root.clone();
        let proof = format!("proof-{id}-{epoch}");
        drop(tasks);
        self.proofs.lock().insert(proof.clone(), id);
        Some(json!({"task": message, "proof": proof}))
    }

    fn settle(&self, tool: &str, args: &Value) -> Result<Value, String> {
        let proof = args["proof"].as_str().ok_or("missing proof")?;
        let id = self.proofs.lock().get(proof).cloned();
        let Some(id) = id else {
            return Err(json!({"code":"claim_lost"}).to_string());
        };
        let mut tasks = self.tasks.lock();
        let root = tasks.get_mut(&id).unwrap();
        match tool {
            "task_complete" => {
                root["task"]["state"] = json!("completed");
                root["task"]["result"] = args["result"].clone();
            }
            "task_block" => {
                root["task"]["state"] = json!("blocked");
                root["task"]["blocked"] = json!({"reason": args["reason"]});
            }
            "task_fail" => {
                root["task"]["state"] = json!("failed");
                root["task"]["reason"] = args["reason"].clone();
            }
            "task_release" => {
                root["task"]["state"] = json!("ready");
                root["task"]["claim"] = Value::Null;
            }
            _ => unreachable!(),
        }
        root["version"] = json!(root["version"].as_u64().unwrap_or(0) + 1);
        Ok(json!({"task": root.clone()}))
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
        Ok(())
    }

    async fn call_board_tool(&self, tool: &str, args: Value) -> Result<String, String> {
        self.calls.lock().push((tool.to_owned(), args.clone()));
        let value = match tool {
            "channels" => json!({"cursor":"0"}),
            "events" => {
                tokio::time::sleep(Duration::from_millis(
                    self.events_delay_ms.load(Ordering::SeqCst),
                ))
                .await;
                let event = self.events.lock().pop_front();
                if let Some(event) = event {
                    let cursor = self.cursor.fetch_add(1, Ordering::SeqCst) + 1;
                    json!({"events":[event], "cursor": cursor.to_string()})
                } else {
                    json!({"events":[], "cursor": args["after"].clone()})
                }
            }
            "task_claim_ready" => {
                assert_eq!(args["channel"], "work");
                self.claim_ready().unwrap_or_else(|| json!({"task":null}))
            }
            "read" => {
                let id = args["id"].as_str().unwrap_or_default();
                let root = self.tasks.lock().get(id).cloned();
                match root {
                    Some(root) => json!({"message": root}),
                    None => return Err(json!({"code":"message_not_found"}).to_string()),
                }
            }
            "task_renew" => {
                let proof = args["proof"].as_str().unwrap_or_default();
                let id = self.proofs.lock().get(proof).cloned();
                let Some(id) = id else {
                    return Err(json!({"code":"claim_lost"}).to_string());
                };
                let root = self.tasks.lock().get(&id).cloned().unwrap_or(Value::Null);
                if root["task"]["state"] != "claimed" {
                    return Err(json!({"code":"claim_lost"}).to_string());
                }
                json!({"task": root, "proof": proof})
            }
            "task_complete" | "task_block" | "task_fail" | "task_release" => {
                self.settle(tool, &args)?
            }
            "reply" => json!({"message":{"id":"8"}}),
            _ => panic!("unknown host tool {tool}"),
        };
        Ok(value.to_string())
    }
}

#[derive(Default)]
struct Agent {
    calls: Mutex<Vec<String>>,
    prompts: Mutex<HashMap<String, String>>,
    gates: Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
    cancelled: Mutex<Vec<String>>,
    forgotten: AtomicUsize,
    active: AtomicUsize,
    max_active: AtomicUsize,
}

impl Agent {
    fn gate(&self, id: &str) -> Arc<tokio::sync::Semaphore> {
        self.gates
            .lock()
            .entry(id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(0)))
            .clone()
    }

    fn release(&self, id: &str) {
        self.gate(id).add_permits(1);
    }

    fn started(&self) -> Vec<String> {
        self.calls.lock().clone()
    }

    fn started_count(&self) -> usize {
        self.calls.lock().len()
    }

    fn is_cancelled(&self, id: &str) -> bool {
        self.cancelled.lock().iter().any(|current| current == id)
    }
}

struct Active<'a> {
    agent: &'a Agent,
    id: String,
    finished: bool,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.agent.active.fetch_sub(1, Ordering::SeqCst);
        if !self.finished {
            self.agent.cancelled.lock().push(self.id.clone());
        }
    }
}

fn task_id(params: &AgentRunParams) -> String {
    params
        .prompt
        .strip_prefix("Board task #")
        .and_then(|rest| rest.split_once(' '))
        .map(|(id, _)| id.to_owned())
        .expect("Board prompt includes task id")
}

#[async_trait]
impl AgentExecutor for Agent {
    async fn execute(&self, params: AgentRunParams) -> AgentRunResult {
        let id = task_id(&params);
        self.calls.lock().push(id.clone());
        self.prompts.lock().insert(id.clone(), params.prompt);
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
        let mut guard = Active {
            agent: self,
            id: id.clone(),
            finished: false,
        };
        let gate = self.gate(&id);
        let _permit = gate.acquire().await.expect("gate stays open");
        guard.finished = true;
        AgentRunResult::Ok {
            output: json!(format!("done {id}")),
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

struct Fixture {
    agent: Arc<Agent>,
    mode: Arc<CoordinatorMode>,
    queue: Arc<MessageQueue>,
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            agent: Arc::new(Agent::default()),
            mode: Arc::new(CoordinatorMode::new(true)),
            queue: Arc::new(MessageQueue::new()),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    async fn start(&self, wire: Arc<Wire>) -> BoardTaskConsumer {
        self.start_session(wire, "../../session").await
    }

    async fn start_session(&self, wire: Arc<Wire>, session: &str) -> BoardTaskConsumer {
        BoardTaskConsumer::start(
            wire,
            self.dir.path().to_owned(),
            self.agent.clone(),
            SessionInbox::new(self.queue.clone()).handle(),
            self.mode.clone(),
            session.to_owned(),
            Weak::new(),
        )
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn one_session_claims_and_runs_ready_tasks_concurrently() {
    let f = Fixture::new();
    let wire = Arc::new(Wire::default());
    wire.add_task("7", None, &[]);
    wire.add_task("8", None, &[]);
    let consumer = f.start(wire.clone()).await;
    until(|| f.agent.started_count() == 2).await;
    assert!(wire.args("task_claim_ready").len() >= 2);
    assert_eq!(wire.state("7"), "claimed");
    assert_eq!(wire.state("8"), "claimed");
    assert!(wire.args("task_complete").is_empty());
    f.agent.release("7");
    f.agent.release("8");
    until(|| wire.args("task_complete").len() == 2).await;
    let mut proofs: Vec<_> = wire
        .args("task_complete")
        .iter()
        .map(|args| args["proof"].as_str().unwrap().to_owned())
        .collect();
    proofs.sort();
    assert_eq!(proofs, ["proof-7-1", "proof-8-1"]);
    let mut results: Vec<_> = wire
        .args("task_complete")
        .iter()
        .map(|args| args["result"].as_str().unwrap().to_owned())
        .collect();
    results.sort();
    assert_eq!(results, ["done 7", "done 8"]);
    consumer.stop().await;
}

#[tokio::test]
async fn session_concurrency_limit_bounds_claims_and_refills_after_completion() {
    assert_eq!(super::MAX_RUNNING, 16);
    let f = Fixture::new();
    let wire = Arc::new(Wire::default());
    wire.set_events_delay(Duration::from_secs(5));
    for id in 1..=super::MAX_RUNNING + 1 {
        wire.add_task(&id.to_string(), None, &[]);
    }
    let consumer = f.start(wire.clone()).await;
    until(|| f.agent.started_count() == super::MAX_RUNNING).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(f.agent.started_count(), super::MAX_RUNNING);
    assert_eq!(wire.args("task_claim_ready").len(), super::MAX_RUNNING);
    assert_eq!(f.agent.active.load(Ordering::SeqCst), super::MAX_RUNNING);
    assert_eq!(
        f.agent.max_active.load(Ordering::SeqCst),
        super::MAX_RUNNING
    );
    let queued = (super::MAX_RUNNING + 1).to_string();
    assert_eq!(wire.state(&queued), "ready");

    f.agent.release("1");
    tokio::time::timeout(Duration::from_millis(500), async {
        while f.agent.started_count() < super::MAX_RUNNING + 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("freed slot should refill without waiting for the event timeout");
    assert_eq!(wire.args("task_claim_ready").len(), super::MAX_RUNNING + 1);
    assert_eq!(wire.state(&queued), "claimed");
    assert_eq!(
        f.agent.max_active.load(Ordering::SeqCst),
        super::MAX_RUNNING
    );

    for id in 2..=super::MAX_RUNNING + 1 {
        f.agent.release(&id.to_string());
    }
    until(|| wire.args("task_complete").len() == super::MAX_RUNNING + 1).await;
    consumer.stop().await;
}

#[tokio::test]
async fn same_resource_tasks_claim_concurrently_but_execute_one_at_a_time() {
    let f = Fixture::new();
    let wire = Arc::new(Wire::default());
    wire.add_task("7", Some("repo"), &[]);
    wire.add_task("8", Some("repo"), &[]);
    let consumer = f.start(wire.clone()).await;
    until(|| {
        f.agent.started_count() == 1 && wire.state("7") == "claimed" && wire.state("8") == "claimed"
    })
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let first = f.agent.started()[0].clone();
    let second = if first == "7" { "8" } else { "7" };
    assert_eq!(f.agent.started(), std::slice::from_ref(&first));
    assert_eq!(wire.state("7"), "claimed");
    assert_eq!(wire.state("8"), "claimed");

    f.agent.release(&first);
    until(|| f.agent.started_count() == 2).await;
    assert_eq!(f.agent.started(), [first.clone(), second.to_owned()]);
    assert_eq!(wire.state(&first), "completed");
    f.agent.release(second);
    until(|| wire.args("task_complete").len() == 2).await;
    consumer.stop().await;
}

#[tokio::test]
async fn same_resource_tasks_serialize_across_two_session_consumers() {
    let f = Fixture::new();
    let first_wire = Arc::new(Wire::default());
    first_wire.add_task("7", Some("repo"), &[]);
    let first_session = f.start_session(first_wire.clone(), "session-a").await;
    until(|| f.agent.started_count() == 1).await;

    let second_wire = Arc::new(Wire::default());
    second_wire.add_task("8", Some("repo"), &[]);
    let second_session = f.start_session(second_wire.clone(), "session-b").await;
    until(|| !second_wire.args("task_claim_ready").is_empty()).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(first_wire.state("7"), "claimed");
    assert_eq!(second_wire.state("8"), "claimed");
    assert_eq!(f.agent.started_count(), 1);

    f.agent.release("7");
    until(|| f.agent.started_count() == 2).await;
    assert_eq!(first_wire.state("7"), "completed");
    f.agent.release("8");
    until(|| second_wire.args("task_complete").len() == 1).await;
    first_session.stop().await;
    second_session.stop().await;
}

#[tokio::test]
async fn dependent_task_is_claimed_only_after_prerequisite_completion() {
    let f = Fixture::new();
    let wire = Arc::new(Wire::default());
    wire.add_task("7", None, &[]);
    wire.add_task("8", None, &["7"]);
    let consumer = f.start(wire.clone()).await;
    until(|| f.agent.started_count() == 1).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(f.agent.started(), ["7"]);
    assert_eq!(wire.state("8"), "ready");
    assert_eq!(wire.state("7"), "claimed");

    f.agent.release("7");
    until(|| f.agent.started_count() == 2).await;
    assert_eq!(f.agent.started(), ["7", "8"]);
    assert_eq!(wire.state("7"), "completed");
    let prompt = f.agent.prompts.lock()["8"].clone();
    assert!(prompt.contains("Completed prerequisites"), "{prompt}");
    assert!(prompt.contains("done 7"), "{prompt}");
    f.agent.release("8");
    until(|| wire.args("task_complete").len() == 2).await;
    consumer.stop().await;
}

#[tokio::test]
async fn canceling_one_running_task_keeps_its_sibling_running() {
    let f = Fixture::new();
    let wire = Arc::new(Wire::default());
    wire.add_task("7", None, &[]);
    wire.add_task("8", None, &[]);
    let consumer = f.start(wire.clone()).await;
    until(|| f.agent.started_count() == 2).await;
    wire.cancel("7");
    until(|| f.agent.is_cancelled("7")).await;
    assert_eq!(wire.state("7"), "canceled");
    assert!(f.agent.started().iter().any(|id| id == "8"));
    assert!(!f.agent.is_cancelled("8"));
    assert!(wire.args("task_complete").is_empty());
    assert!(wire.args("task_block").is_empty());

    f.agent.release("8");
    until(|| wire.args("task_complete").len() == 1).await;
    assert_eq!(wire.args("task_complete")[0]["proof"], "proof-8-1");
    consumer.stop().await;
}

#[tokio::test]
async fn owner_drains_all_running_tasks_before_observer_takes_over() {
    let f = Fixture::new();
    let wire = Arc::new(Wire::default());
    wire.add_task("7", None, &[]);
    wire.add_task("8", None, &[]);
    let owner = f.start(wire.clone()).await;
    until(|| f.agent.started_count() == 2).await;

    let observer_wire = Arc::new(Wire::default());
    let observer = f.start(observer_wire.clone()).await;
    until(|| observer_wire.args("events").len() > 1).await;
    assert!(observer_wire.args("task_claim_ready").is_empty());
    assert!(!observer.ready());

    owner.stop().await;
    assert_eq!(wire.args("task_block").len(), 2);
    assert_eq!(f.agent.forgotten.load(Ordering::SeqCst), 2);
    until(|| !observer_wire.args("task_claim_ready").is_empty()).await;
    assert!(observer.ready());
    observer.stop().await;
}
