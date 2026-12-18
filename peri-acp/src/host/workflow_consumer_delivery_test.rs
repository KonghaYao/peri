//! 发现 6：回填投递的永久拒绝与瞬时故障分类回归。
//!
//! 测试边界：真实 `WorkflowRuntime` 任务表 + 真实回填辅助函数 + 真实调度器；
//! 仅替换 MCP 池面，并按尝试顺序注入稳定拒绝或通道/超时故障。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport, McpResourceSubscription};
use peri_acp_types::workflow::{
    AgentExecutor, AgentRunParams, AgentRunResult, Usage, WorkflowToolCall, WorkflowToolInvoker,
    WorkflowToolOutcome,
};
use peri_mcp_workflow::{WorkflowRuntime, WORKFLOW_CONSUMER_META_KEY};
use peri_workflow::runtime::{SettleOutcome, WorkflowTaskState};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{
    execute_and_backfill, invoke_tool_and_backfill, is_permanent_backfill_rejection,
    release_departure, TaskKey,
};
use crate::host::task_consumer::jobs::Scheduler;

type CallRecord = (String, Value);

struct DeliveryPool {
    runtime: std::sync::OnceLock<Arc<WorkflowRuntime>>,
    calls: Mutex<Vec<CallRecord>>,
    /// 接下来若干次回填调用的注入错误（按顺序消费）。
    injected_errors: Mutex<VecDeque<String>>,
}

impl DeliveryPool {
    fn new(runtime: Arc<WorkflowRuntime>) -> Self {
        let pool = Self {
            runtime: std::sync::OnceLock::new(),
            calls: Mutex::new(Vec::new()),
            injected_errors: Mutex::new(VecDeque::new()),
        };
        assert!(pool.runtime.set(runtime).is_ok());
        pool
    }

    fn fail_next_backfills(&self, errors: &[&str]) {
        let mut queue = self.injected_errors.lock().unwrap();
        queue.clear();
        queue.extend(errors.iter().map(|error| (*error).to_string()));
    }

    fn calls_to(&self, tool: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == tool)
            .count()
    }

    fn arguments_for(&self, tool: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == tool)
            .map(|(_, arguments)| arguments.clone())
            .collect()
    }

    fn runtime(&self) -> Arc<WorkflowRuntime> {
        Arc::clone(self.runtime.get().expect("runtime bound"))
    }
}

#[async_trait]
impl McpPoolPort for DeliveryPool {
    async fn shutdown(&self) -> McpPoolShutdownReport {
        McpPoolShutdownReport::Complete {
            settled_services: 0,
            failed_services: 0,
        }
    }

    fn snapshot(&self) -> Value {
        json!({})
    }

    async fn call_instance_tool(
        &self,
        instance: &str,
        tool: &str,
        arguments: Value,
        request_meta: Option<Value>,
    ) -> Result<String, String> {
        self.calls
            .lock()
            .unwrap()
            .push((tool.to_string(), arguments.clone()));
        assert_eq!(instance, "workflow");
        let runtime = self.runtime();
        let token = request_meta
            .as_ref()
            .and_then(|meta| meta.get(WORKFLOW_CONSUMER_META_KEY))
            .and_then(Value::as_str);
        if token.is_none_or(|token| !runtime.verify_consumer_token(token)) {
            return Err("invalid workflow consumer token".to_string());
        }
        if matches!(tool, "WorkflowAgentResult" | "WorkflowToolResult") {
            let injected = self.injected_errors.lock().unwrap().pop_front();
            if let Some(error) = injected {
                return Err(error);
            }
        }
        match tool {
            "WorkflowAgentResult" => {
                let run_id = arguments["runId"].as_str().expect("runId");
                let task_id = arguments["taskId"].as_str().expect("taskId");
                let result: AgentRunResult = serde_json::from_value(arguments["result"].clone())
                    .map_err(|error| format!("invalid 'result' argument: {error}"))?;
                let (state, reason) = match &result {
                    AgentRunResult::Ok { .. } => (WorkflowTaskState::Completed, None),
                    AgentRunResult::Skipped => {
                        (WorkflowTaskState::Cancelled, Some("skipped".to_string()))
                    }
                    AgentRunResult::Dead { reason, .. } => {
                        (WorkflowTaskState::Failed, reason.clone())
                    }
                };
                match runtime.settle_agent_task(run_id, task_id, state, Some(result), reason) {
                    SettleOutcome::Settled(record) | SettleOutcome::AlreadyTerminal(record) => {
                        Ok(format!("settled:{:?}", record.state))
                    }
                    other => Err(format!("agent settle rejected: {other:?}")),
                }
            }
            "WorkflowToolResult" => {
                let run_id = arguments["runId"].as_str().expect("runId");
                let task_id = arguments["taskId"].as_str().expect("taskId");
                let outcome: WorkflowToolOutcome =
                    serde_json::from_value(arguments["outcome"].clone())
                        .map_err(|error| format!("invalid 'outcome' argument: {error}"))?;
                match runtime.complete_tool_call(run_id, task_id, outcome) {
                    SettleOutcome::Settled(record) | SettleOutcome::AlreadyTerminal(record) => {
                        Ok(format!("settled:{:?}", record.state))
                    }
                    other => Err(format!("tool settle rejected: {other:?}")),
                }
            }
            other => Err(format!("unexpected tool: {other}")),
        }
    }

    async fn read_instance_resource(&self, _instance: &str, _uri: &str) -> Result<String, String> {
        Err("resource scan is not used by delivery tests".to_string())
    }

    async fn subscribe_instance_resource(
        &self,
        _instance: &str,
        _uri: &str,
    ) -> Result<McpResourceSubscription, String> {
        Err("subscription is not used by delivery tests".to_string())
    }
}

struct CountingExecutor {
    calls: Arc<AtomicUsize>,
    result: AgentRunResult,
}

#[async_trait]
impl AgentExecutor for CountingExecutor {
    async fn execute(&self, _params: AgentRunParams) -> AgentRunResult {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result.clone()
    }
}

struct CountingInvoker {
    calls: Arc<AtomicUsize>,
    outcome: WorkflowToolOutcome,
}

#[async_trait]
impl WorkflowToolInvoker for CountingInvoker {
    async fn invoke_tool(&self, _call: WorkflowToolCall) -> WorkflowToolOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.outcome.clone()
    }
}

fn agent_params(run_id: &str, agent_id: u64) -> AgentRunParams {
    AgentRunParams {
        run_id: run_id.to_string(),
        agent_id,
        prompt: "hello".to_string(),
        schema: None,
        model: None,
        max_tokens: None,
        agent_type: None,
        isolation: None,
        allowed_tools: None,
        label: None,
        phase: None,
    }
}

fn runtime_at(executor: Arc<dyn AgentExecutor>, cwd: &str) -> Arc<WorkflowRuntime> {
    let (notification_tx, _rx) =
        tokio::sync::broadcast::channel::<peri_acp_types::workflow::WorkflowTaskResult>(8);
    Arc::new(WorkflowRuntime::new(executor, cwd, notification_tx, None))
}

fn runtime_with(executor: Arc<dyn AgentExecutor>) -> Arc<WorkflowRuntime> {
    runtime_at(executor, "/tmp")
}

fn init_tool_journal(dir: &tempfile::TempDir, run_id: &str) {
    let journal_dir = dir.path().join(".claude/workflow-runs").join(run_id);
    std::fs::create_dir_all(&journal_dir).expect("create workflow run dir");
    std::fs::write(journal_dir.join("tools.jsonl"), b"").expect("init tools journal");
}

fn agent_ok(output: &str) -> AgentRunResult {
    AgentRunResult::Ok {
        output: json!(output),
        usage: Usage { output_tokens: 1 },
        model: None,
        tool_count: None,
        token_count: None,
        phase: None,
        duration_ms: None,
    }
}

fn claim_agent(runtime: &WorkflowRuntime, run_id: &str, task_id: &str) {
    let _ = runtime
        .tasks()
        .publish(task_id.to_string(), agent_params(run_id, 1));
    assert!(
        runtime
            .tasks()
            .claim_for_consumer(run_id, task_id, "test-claim", None)
            .is_some(),
        "agent task must be claimable"
    );
}

fn claim_tool(runtime: &WorkflowRuntime, run_id: &str, task_id: &str) {
    let _ = runtime.tasks().publish_tool(
        task_id.to_string(),
        run_id,
        "Read".to_string(),
        serde_json::from_value(json!({"file_path": "/tmp/x"})).expect("tool arguments object"),
        0,
        0,
    );
    assert!(
        runtime
            .tasks()
            .claim_for_consumer(run_id, task_id, "test-claim", None)
            .is_some(),
        "tool task must be claimable"
    );
}

async fn await_departure(
    scheduler: &mut Scheduler<TaskKey, ()>,
) -> crate::host::task_consumer::jobs::Departure<TaskKey> {
    tokio::time::timeout(Duration::from_secs(5), scheduler.join_next())
        .await
        .expect("task drain timed out")
        .expect("task departure expected")
}

/// 永久拒绝分类必须覆盖稳定错误码、参数非法、冲突终态、权限与关闭；通道/超时与
/// 待提交重试保持瞬时，不得被误判为永久拒绝。
#[test]
fn backfill_error_classification_separates_permanent_rejections_from_transient_faults() {
    for permanent in [
        "MCP 服务器 \"workflow\" 工具 \"WorkflowAgentResult\" 调用失败: Mcp error: -32602: \
         task 't' is 'published', not 'executing': results are only accepted from the consumer",
        "Mcp error: -32603: refused to settle task 't'",
        "invalid 'outcome' argument: unknown variant",
        "invalid workflow consumer token",
        "workflow consumer is not bound: WorkflowAgentResult is only accepted from the session consumer",
        "unknown workflow task 't' in run 'r'",
        "Task 't' already settled as 'completed' (conflict terminal)",
        "permission denied",
        "workflow instance is closed and no longer accepts new runs",
    ] {
        assert!(
            is_permanent_backfill_rejection(permanent),
            "stable rejection must stop retries: {permanent}"
        );
    }
    for transient in [
        "workflow instance is temporarily unavailable",
        "MCP 服务器 \"workflow\" 工具 \"WorkflowAgentResult\" 调用超时 (30s)",
        "MCP 服务器 \"workflow\" 未连接 (状态: Disconnected)",
        "MCP server \"workflow\" is draining or closed",
        "Tool task 't' terminal commit pending; retry result delivery.",
        "connection reset by peer",
    ] {
        assert!(
            !is_permanent_backfill_rejection(transient),
            "transient fault must keep retrying: {transient}"
        );
    }
}

/// 发现 6：永久拒绝的 agent 回填停止重试（有限尝试）、收口任务并释放 running/claim。
#[tokio::test]
async fn permanent_agent_backfill_rejection_stops_retries_and_releases_scheduler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let executor: Arc<dyn AgentExecutor> = Arc::new(CountingExecutor {
        calls: Arc::clone(&calls),
        result: agent_ok("done"),
    });
    let runtime = runtime_with(Arc::clone(&executor));
    let pool = Arc::new(DeliveryPool::new(Arc::clone(&runtime)));
    let token = runtime.bind_consumer_token();
    claim_agent(&runtime, "run-permanent-agent", "t-permanent-agent");
    pool.fail_next_backfills(&[
        "MCP 服务器 \"workflow\" 工具 \"WorkflowAgentResult\" 调用失败: Mcp error: -32602: \
         task 't-permanent-agent' is 'published', not 'executing': results are only accepted \
         from the consumer that claimed the task",
    ]);

    let mut scheduler: Scheduler<TaskKey, ()> = Scheduler::new(CancellationToken::new(), None);
    let key: TaskKey = ("run-permanent-agent".into(), "t-permanent-agent".into());
    assert!(!scheduler.claim_id(&key).is_empty());
    let pool_job: Arc<dyn McpPoolPort> = Arc::clone(&pool) as Arc<dyn McpPoolPort>;
    let run_id = key.0.clone();
    let task_id = key.1.clone();
    assert!(scheduler.spawn(key.clone(), (), move |cancel| async move {
        execute_and_backfill(
            pool_job,
            executor,
            token,
            run_id.clone(),
            task_id,
            Some(agent_params(&run_id, 1)),
            cancel,
        )
        .await;
        Ok::<(), String>(())
    }));
    let departure = await_departure(&mut scheduler).await;
    release_departure(&mut scheduler, departure, "test-permanent-agent");

    assert_eq!(calls.load(Ordering::SeqCst), 1, "task must execute once");
    assert_eq!(
        pool.calls_to("WorkflowAgentResult"),
        1,
        "permanent rejection must not retry"
    );
    assert!(!scheduler.is_running(&key), "running key must be released");
    assert_eq!(
        scheduler.forget_claim(&key),
        None,
        "claim id must be released on departure"
    );
}

/// 发现 6：永久拒绝的 tool 回填同样停止重试且不重复执行工具。
#[tokio::test]
async fn permanent_tool_backfill_rejection_stops_retries_and_releases_scheduler() {
    let executor: Arc<dyn AgentExecutor> = Arc::new(CountingExecutor {
        calls: Arc::new(AtomicUsize::new(0)),
        result: agent_ok("unused"),
    });
    let runtime = runtime_with(Arc::clone(&executor));
    let pool = Arc::new(DeliveryPool::new(Arc::clone(&runtime)));
    let token = runtime.bind_consumer_token();
    claim_tool(&runtime, "run-permanent-tool", "t-permanent-tool");
    pool.fail_next_backfills(&["invalid 'outcome' argument: unknown variant"]);

    let invoker_calls = Arc::new(AtomicUsize::new(0));
    let invoker: Arc<dyn WorkflowToolInvoker> = Arc::new(CountingInvoker {
        calls: Arc::clone(&invoker_calls),
        outcome: WorkflowToolOutcome::Ok {
            structured_content: None,
            content: "tool body".into(),
        },
    });
    let mut scheduler: Scheduler<TaskKey, ()> = Scheduler::new(CancellationToken::new(), None);
    let key: TaskKey = ("run-permanent-tool".into(), "t-permanent-tool".into());
    assert!(!scheduler.claim_id(&key).is_empty());
    let pool_job: Arc<dyn McpPoolPort> = Arc::clone(&pool) as Arc<dyn McpPoolPort>;
    let run_id = key.0.clone();
    let task_id = key.1.clone();
    assert!(scheduler.spawn(key.clone(), (), move |cancel| async move {
        invoke_tool_and_backfill(
            pool_job,
            executor,
            invoker,
            token,
            run_id,
            task_id,
            Some((
                "Read".to_string(),
                serde_json::from_value(json!({"file_path": "/tmp/x"}))
                    .expect("tool arguments object"),
            )),
            cancel,
        )
        .await;
        Ok::<(), String>(())
    }));
    let departure = await_departure(&mut scheduler).await;
    release_departure(&mut scheduler, departure, "test-permanent-tool");

    assert_eq!(invoker_calls.load(Ordering::SeqCst), 1, "tool runs once");
    assert_eq!(
        pool.calls_to("WorkflowToolResult"),
        1,
        "permanent rejection must not retry"
    );
    assert!(!scheduler.is_running(&key), "running key must be released");
    assert_eq!(
        scheduler.forget_claim(&key),
        None,
        "claim id must be released on departure"
    );
}

/// 发现 6：瞬时通道/超时故障后重投成功，保留原 agent outcome 且不重新执行任务。
#[tokio::test]
async fn transient_agent_backfill_failure_retries_and_preserves_outcome() {
    let calls = Arc::new(AtomicUsize::new(0));
    let executor: Arc<dyn AgentExecutor> = Arc::new(CountingExecutor {
        calls: Arc::clone(&calls),
        result: agent_ok("agent-outcome"),
    });
    let runtime = runtime_with(Arc::clone(&executor));
    let pool = Arc::new(DeliveryPool::new(Arc::clone(&runtime)));
    let token = runtime.bind_consumer_token();
    claim_agent(&runtime, "run-transient-agent", "t-transient-agent");
    pool.fail_next_backfills(&[
        "MCP 服务器 \"workflow\" 工具 \"WorkflowAgentResult\" 调用超时 (30s)",
        "workflow instance is temporarily unavailable",
    ]);

    let mut scheduler: Scheduler<TaskKey, ()> = Scheduler::new(CancellationToken::new(), None);
    let key: TaskKey = ("run-transient-agent".into(), "t-transient-agent".into());
    assert!(!scheduler.claim_id(&key).is_empty());
    let pool_job: Arc<dyn McpPoolPort> = Arc::clone(&pool) as Arc<dyn McpPoolPort>;
    let run_id = key.0.clone();
    let task_id = key.1.clone();
    assert!(scheduler.spawn(key.clone(), (), move |cancel| async move {
        execute_and_backfill(
            pool_job,
            executor,
            token,
            run_id.clone(),
            task_id,
            Some(agent_params(&run_id, 1)),
            cancel,
        )
        .await;
        Ok::<(), String>(())
    }));
    let departure = await_departure(&mut scheduler).await;
    release_departure(&mut scheduler, departure, "test-transient-agent");

    assert_eq!(calls.load(Ordering::SeqCst), 1, "task must not re-execute");
    assert_eq!(pool.calls_to("WorkflowAgentResult"), 3);
    let record = runtime
        .tasks()
        .get("run-transient-agent", "t-transient-agent")
        .expect("task record exists");
    assert_eq!(record.state, WorkflowTaskState::Completed);
    assert!(
        matches!(
            record.result,
            Some(AgentRunResult::Ok { ref output, .. }) if output == &json!("agent-outcome")
        ),
        "retry must preserve the computed outcome: {:?}",
        record.result
    );
    let arguments = pool.arguments_for("WorkflowAgentResult");
    assert_eq!(arguments.len(), 3);
    assert!(
        arguments
            .windows(2)
            .all(|pair| pair[0]["result"] == pair[1]["result"]),
        "every retry must carry the same outcome"
    );
}

/// 发现 6：瞬时故障后 tool 回填重投成功，保留原 outcome 且工具只执行一次。
#[tokio::test]
async fn transient_tool_backfill_failure_retries_and_preserves_outcome() {
    let executor: Arc<dyn AgentExecutor> = Arc::new(CountingExecutor {
        calls: Arc::new(AtomicUsize::new(0)),
        result: agent_ok("unused"),
    });
    let journal_dir = tempfile::tempdir().expect("temp cwd");
    let runtime = runtime_at(
        Arc::clone(&executor),
        journal_dir.path().to_str().expect("utf8 temp path"),
    );
    init_tool_journal(&journal_dir, "run-transient-tool");
    let pool = Arc::new(DeliveryPool::new(Arc::clone(&runtime)));
    let token = runtime.bind_consumer_token();
    claim_tool(&runtime, "run-transient-tool", "t-transient-tool");
    pool.fail_next_backfills(&["workflow instance is temporarily unavailable"]);

    let invoker_calls = Arc::new(AtomicUsize::new(0));
    let invoker: Arc<dyn WorkflowToolInvoker> = Arc::new(CountingInvoker {
        calls: Arc::clone(&invoker_calls),
        outcome: WorkflowToolOutcome::Ok {
            structured_content: Some(json!({"ok": true})),
            content: "tool-outcome".into(),
        },
    });
    let mut scheduler: Scheduler<TaskKey, ()> = Scheduler::new(CancellationToken::new(), None);
    let key: TaskKey = ("run-transient-tool".into(), "t-transient-tool".into());
    assert!(!scheduler.claim_id(&key).is_empty());
    let pool_job: Arc<dyn McpPoolPort> = Arc::clone(&pool) as Arc<dyn McpPoolPort>;
    let run_id = key.0.clone();
    let task_id = key.1.clone();
    assert!(scheduler.spawn(key.clone(), (), move |cancel| async move {
        invoke_tool_and_backfill(
            pool_job,
            executor,
            invoker,
            token,
            run_id,
            task_id,
            Some((
                "Read".to_string(),
                serde_json::from_value(json!({"file_path": "/tmp/x"}))
                    .expect("tool arguments object"),
            )),
            cancel,
        )
        .await;
        Ok::<(), String>(())
    }));
    let departure = await_departure(&mut scheduler).await;
    release_departure(&mut scheduler, departure, "test-transient-tool");

    assert_eq!(
        invoker_calls.load(Ordering::SeqCst),
        1,
        "retry must not re-invoke the tool"
    );
    assert_eq!(pool.calls_to("WorkflowToolResult"), 2);
    let record = runtime
        .tasks()
        .get("run-transient-tool", "t-transient-tool")
        .expect("task record exists");
    assert_eq!(record.state, WorkflowTaskState::Completed);
    assert!(
        matches!(
            record.tool_outcome,
            Some(WorkflowToolOutcome::Ok { ref content, .. }) if content == "tool-outcome"
        ),
        "retry must preserve the computed tool outcome: {:?}",
        record.tool_outcome
    );
    let arguments = pool.arguments_for("WorkflowToolResult");
    assert_eq!(arguments.len(), 2);
    assert!(
        arguments
            .windows(2)
            .all(|pair| pair[0]["outcome"] == pair[1]["outcome"]),
        "every retry must carry the same tool outcome"
    );
}
