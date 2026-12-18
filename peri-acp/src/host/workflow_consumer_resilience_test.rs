//! Workflow 消费者生命周期与错误处理回归（#143 审查发现 2/5/6/3）。
//!
//! 测试边界：真实 `WorkflowRuntime` 任务表 + 真实 `WorkflowTaskConsumer`；
//! 仅替换 MCP 池面（读基线走生产资源面，claim / ready / 回填走同一任务表入口），
//! 并用不主动推送资源更新的订阅通道把扫描节奏固定到 tick，便于注入单次故障。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport, McpResourceSubscription};
use peri_acp_types::workflow::{
    AgentExecutor, AgentRunParams, AgentRunResult, Usage, WorkflowToolCall, WorkflowToolErrorCode,
    WorkflowToolInvoker, WorkflowToolOutcome,
};
use peri_mcp_workflow::{WorkflowRuntime, WORKFLOW_CONSUMER_META_KEY};
use peri_workflow::runtime::{SettleOutcome, WorkflowTaskState};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::WorkflowTaskConsumer;

type CallRecord = (String, String, Value, Option<Value>);

struct TestPool {
    runtime: std::sync::OnceLock<Arc<WorkflowRuntime>>,
    calls: Mutex<Vec<CallRecord>>,
    events: Arc<Mutex<Vec<&'static str>>>,
    /// 前 N 次资源读取返回瞬时错误（验证 tick 扫描失败不终止会话）。
    read_failures: AtomicUsize,
    /// 保持订阅发送端存活，避免订阅通道关闭导致 drive 退出。
    _updates: Mutex<Option<tokio::sync::mpsc::Sender<String>>>,
}

impl TestPool {
    fn new(runtime: Arc<WorkflowRuntime>) -> Self {
        let pool = Self {
            runtime: std::sync::OnceLock::new(),
            calls: Mutex::new(Vec::new()),
            events: Arc::new(Mutex::new(Vec::new())),
            read_failures: AtomicUsize::new(0),
            _updates: Mutex::new(None),
        };
        assert!(pool.runtime.set(runtime).is_ok());
        pool
    }

    fn fail_next_reads(&self, count: usize) {
        self.read_failures.store(count, Ordering::SeqCst);
    }

    fn calls_to(&self, tool: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, name, _, _)| name == tool)
            .count()
    }

    fn read_calls(&self) -> usize {
        self.calls_to("resources/read")
    }

    fn runtime(&self) -> Arc<WorkflowRuntime> {
        Arc::clone(self.runtime.get().expect("runtime bound"))
    }
}

#[async_trait]
impl McpPoolPort for TestPool {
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
        self.calls.lock().unwrap().push((
            instance.to_string(),
            tool.to_string(),
            arguments.clone(),
            request_meta.clone(),
        ));
        assert_eq!(instance, "workflow");
        let runtime = self.runtime();
        let token = request_meta
            .as_ref()
            .and_then(|meta| meta.get(WORKFLOW_CONSUMER_META_KEY))
            .and_then(Value::as_str);
        if token.is_none_or(|token| !runtime.verify_consumer_token(token)) {
            return Err("invalid workflow consumer token".to_string());
        }
        match tool {
            "WorkflowConsumerReady" => {
                let ready = arguments["ready"].as_bool().expect("ready must be bool");
                if !ready {
                    self.events.lock().unwrap().push("ready:false");
                }
                runtime.set_consumer_ready(ready);
                Ok("{}".to_string())
            }
            "WorkflowAgentClaim" => {
                let run_id = arguments["runId"].as_str().expect("runId");
                let task_id = arguments["taskId"].as_str().expect("taskId");
                let claim_id = arguments["claimId"].as_str().expect("claimId");
                Ok(serde_json::to_string(&runtime.tasks().claim_for_consumer(
                    run_id,
                    task_id,
                    claim_id,
                    runtime.run_capacity(run_id),
                ))
                .expect("claim serializes"))
            }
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
                        Ok(format!("settled:{}", record.state.state_name()))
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
                        Ok(format!("settled:{}", record.state.state_name()))
                    }
                    other => Err(format!("tool settle rejected: {other:?}")),
                }
            }
            other => Err(format!("unexpected tool: {other}")),
        }
    }

    async fn read_instance_resource(&self, instance: &str, uri: &str) -> Result<String, String> {
        self.calls.lock().unwrap().push((
            instance.to_string(),
            "resources/read".to_string(),
            json!(uri),
            None,
        ));
        if self
            .read_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                count.checked_sub(1)
            })
            .is_ok()
        {
            return Err("workflow task scan temporarily unavailable".to_string());
        }
        peri_mcp_workflow::read_payload(&self.runtime(), uri)
            .map(|payload| payload.to_string())
            .map_err(|error| format!("{error:?}"))
    }

    async fn subscribe_instance_resource(
        &self,
        _instance: &str,
        _uri: &str,
    ) -> Result<McpResourceSubscription, String> {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        *self._updates.lock().unwrap() = Some(tx);
        Ok(McpResourceSubscription::new(rx, CancellationToken::new()))
    }
}

trait TaskStateName {
    fn state_name(&self) -> &'static str;
}

impl TaskStateName for WorkflowTaskState {
    fn state_name(&self) -> &'static str {
        match self {
            WorkflowTaskState::Published => "published",
            WorkflowTaskState::Executing => "executing",
            WorkflowTaskState::Completed => "completed",
            WorkflowTaskState::Failed => "failed",
            WorkflowTaskState::Cancelled => "cancelled",
        }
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

fn runtime_with(executor: Arc<dyn AgentExecutor>) -> Arc<WorkflowRuntime> {
    let (notification_tx, _rx) =
        tokio::sync::broadcast::channel::<peri_acp_types::workflow::WorkflowTaskResult>(8);
    Arc::new(WorkflowRuntime::new(
        executor,
        "/tmp",
        notification_tx,
        None,
    ))
}

async fn wait_until<F>(timeout: Duration, mut condition: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn ok_result(output: &str) -> AgentRunResult {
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

/// 让第一次执行停在门控上；若执行 future 在门控释放前被取消/丢弃，`aborted`
/// 置位。后续执行直接完成（用于验证失败扫描后继续扫描/回填新任务）。
struct GatedFirstExecutor {
    calls: Arc<AtomicUsize>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    aborted: Arc<AtomicBool>,
}

struct CompletionProbe {
    aborted: Arc<AtomicBool>,
    completed: bool,
}

impl Drop for CompletionProbe {
    fn drop(&mut self) {
        if !self.completed {
            self.aborted.store(true, Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl AgentExecutor for GatedFirstExecutor {
    async fn execute(&self, _params: AgentRunParams) -> AgentRunResult {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call == 1 {
            self.entered.notify_one();
            let mut probe = CompletionProbe {
                aborted: Arc::clone(&self.aborted),
                completed: false,
            };
            self.release.notified().await;
            probe.completed = true;
        }
        ok_result("done")
    }
}

struct UnavailableInvoker;

#[async_trait]
impl WorkflowToolInvoker for UnavailableInvoker {
    async fn invoke_tool(&self, call: WorkflowToolCall) -> WorkflowToolOutcome {
        WorkflowToolOutcome::error(
            WorkflowToolErrorCode::ToolUnavailable,
            call.tool_name,
            "not configured",
        )
    }
}

fn unavailable_invoker() -> Arc<dyn WorkflowToolInvoker> {
    Arc::new(UnavailableInvoker)
}

/// 发现 2 回归：tick 扫描遇到瞬时错误不得结束 drive、取消健康在飞任务或撤销
/// 就绪；下一次成功扫描必须继续发现并回填任务。
#[tokio::test]
async fn tick_scan_failure_keeps_in_flight_task_and_recovers_next_scan() {
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let aborted = Arc::new(AtomicBool::new(false));
    let executor: Arc<dyn AgentExecutor> = Arc::new(GatedFirstExecutor {
        calls: Arc::clone(&calls),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        aborted: Arc::clone(&aborted),
    });
    let runtime = runtime_with(Arc::clone(&executor));
    let pool = Arc::new(TestPool::new(Arc::clone(&runtime)));
    let token = runtime.bind_consumer_token();
    let _ = runtime
        .tasks()
        .publish("t-scan-1".to_string(), agent_params("run-scan", 1));

    let consumer = WorkflowTaskConsumer::start(
        Arc::clone(&pool) as Arc<dyn McpPoolPort>,
        token,
        Arc::clone(&executor),
        unavailable_invoker(),
        "session-scan-failure".to_string(),
    );
    assert!(wait_until(Duration::from_secs(2), || runtime.consumer_ready()).await);
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("task must enter execution");

    // 下一次 tick 读取失败（此后恢复成功）；订阅通道不推送更新，所以故障必落在
    // DriveEvent::Tick 分支。
    pool.fail_next_reads(1);
    assert!(
        wait_until(Duration::from_secs(2), || {
            pool.read_failures.load(Ordering::SeqCst) == 0 && pool.read_calls() >= 2
        })
        .await,
        "tick scan failure must be consumed"
    );
    assert!(
        wait_until(Duration::from_secs(2), || pool.read_calls() >= 3).await,
        "consumer must keep scanning on later ticks after a transient failure"
    );

    assert!(
        runtime.consumer_ready(),
        "transient scan failure must not withdraw readiness"
    );
    assert!(
        !pool.events.lock().unwrap().contains(&"ready:false"),
        "WorkflowConsumerReady(false) must not be sent for a transient scan failure"
    );
    assert!(
        !aborted.load(Ordering::SeqCst),
        "healthy in-flight task must not be cancelled by a transient scan failure"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        runtime
            .tasks()
            .get("run-scan", "t-scan-1")
            .map(|record| record.state),
        Some(WorkflowTaskState::Executing),
        "in-flight task must remain executing after the failed scan"
    );

    release.notify_one();
    assert!(
        wait_until(Duration::from_secs(2), || {
            runtime
                .tasks()
                .get("run-scan", "t-scan-1")
                .is_some_and(|record| record.state == WorkflowTaskState::Completed)
        })
        .await,
        "in-flight task must complete and backfill after recovery"
    );
    assert!(pool.calls_to("WorkflowAgentResult") >= 1);

    // 恢复后的周期扫描继续发现新任务并回填。
    let _ = runtime
        .tasks()
        .publish("t-scan-2".to_string(), agent_params("run-scan", 2));
    assert!(
        wait_until(Duration::from_secs(2), || {
            runtime
                .tasks()
                .get("run-scan", "t-scan-2")
                .is_some_and(|record| record.state == WorkflowTaskState::Completed)
        })
        .await,
        "subsequent successful scans must continue dispatching new tasks"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    consumer.stop().await;
}
