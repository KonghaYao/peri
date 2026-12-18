//! 发现 3：任务退出路径必须调用 `AgentExecutor::forget_run` 并清空执行上限记录。
//!
//! 测试边界：真实任务调度器 + 真实 agent/tool 任务辅助函数；执行器以内存 limits 表
//! 与 `forget_run` 记录模拟上限事实，覆盖成功、错误、缺 payload、序列化失败、panic
//! 与取消六类退出路径。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport, McpResourceSubscription};
use peri_acp_types::workflow::{
    AgentExecutor, AgentRunParams, AgentRunResult, Usage, WorkflowToolCall, WorkflowToolErrorCode,
    WorkflowToolInvoker, WorkflowToolOutcome,
};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use super::{
    execute_and_backfill_with, invoke_tool_and_backfill_with, release_departure,
    scope_active_run_tasks, ActiveRunTasks, ForgetRunGuard, TaskKey,
};
use crate::host::task_consumer::jobs::{Departure, Scheduler};

struct RecordingPool {
    calls: Mutex<Vec<String>>,
}

impl RecordingPool {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls_to(&self, tool: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|name| name.as_str() == tool)
            .count()
    }
}

#[async_trait]
impl McpPoolPort for RecordingPool {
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
        _instance: &str,
        tool: &str,
        _arguments: Value,
        _request_meta: Option<Value>,
    ) -> Result<String, String> {
        self.calls.lock().unwrap().push(tool.to_string());
        Ok("ok".to_string())
    }

    async fn read_instance_resource(&self, _instance: &str, _uri: &str) -> Result<String, String> {
        Err("resource scan is not used by forget tests".to_string())
    }

    async fn subscribe_instance_resource(
        &self,
        _instance: &str,
        _uri: &str,
    ) -> Result<McpResourceSubscription, String> {
        Err("subscription is not used by forget tests".to_string())
    }
}

struct TrackingState {
    limits: Mutex<HashSet<String>>,
    forgotten: Mutex<Vec<String>>,
    entered: tokio::sync::Notify,
}

impl TrackingState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            limits: Mutex::new(HashSet::new()),
            forgotten: Mutex::new(Vec::new()),
            entered: tokio::sync::Notify::new(),
        })
    }

    fn seed_limit(&self, run_id: &str) {
        self.limits.lock().unwrap().insert(run_id.to_string());
    }

    fn forgotten(&self) -> Vec<String> {
        self.forgotten.lock().unwrap().clone()
    }

    fn limits_empty(&self) -> bool {
        self.limits.lock().unwrap().is_empty()
    }
}

#[derive(Clone, Copy)]
enum Behavior {
    Ok,
    Dead,
    Panic,
    Unused,
    Gate,
}

struct TrackingExecutor {
    state: Arc<TrackingState>,
    behavior: Behavior,
}

#[async_trait]
impl AgentExecutor for TrackingExecutor {
    async fn execute(&self, params: AgentRunParams) -> AgentRunResult {
        match self.behavior {
            Behavior::Unused => panic!("executor must not run for missing payload"),
            Behavior::Panic => {
                self.state.seed_limit(&params.run_id);
                panic!("simulated executor panic");
            }
            Behavior::Gate => {
                self.state.seed_limit(&params.run_id);
                self.state.entered.notify_one();
                std::future::pending::<()>().await;
                unreachable!("pending future never resolves")
            }
            Behavior::Ok => {
                self.state.seed_limit(&params.run_id);
                ok_result("done")
            }
            Behavior::Dead => {
                self.state.seed_limit(&params.run_id);
                AgentRunResult::Dead {
                    scope_close_incomplete: false,
                    reason: Some("test-error".into()),
                    detail: None,
                    duration_ms: None,
                    token_count: None,
                }
            }
        }
    }

    fn forget_run(&self, run_id: &str) {
        self.state.limits.lock().unwrap().remove(run_id);
        self.state
            .forgotten
            .lock()
            .unwrap()
            .push(run_id.to_string());
    }
}

struct StaticInvoker {
    outcome: WorkflowToolOutcome,
}

#[async_trait]
impl WorkflowToolInvoker for StaticInvoker {
    async fn invoke_tool(&self, _call: WorkflowToolCall) -> WorkflowToolOutcome {
        self.outcome.clone()
    }
}

struct PanicInvoker;

#[async_trait]
impl WorkflowToolInvoker for PanicInvoker {
    async fn invoke_tool(&self, _call: WorkflowToolCall) -> WorkflowToolOutcome {
        panic!("simulated invoker panic");
    }
}

struct CancelInvoker;

#[async_trait]
impl WorkflowToolInvoker for CancelInvoker {
    async fn invoke_tool(&self, call: WorkflowToolCall) -> WorkflowToolOutcome {
        call.cancel.cancelled().await;
        WorkflowToolOutcome::error(
            WorkflowToolErrorCode::Cancelled,
            call.tool_name,
            "cancelled",
        )
    }
}

fn agent_params(run_id: &str) -> AgentRunParams {
    AgentRunParams {
        run_id: run_id.to_string(),
        agent_id: 1,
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

fn tool_payload() -> (String, Map<String, Value>) {
    (
        "Read".to_string(),
        serde_json::from_value(json!({"file_path": "/tmp/x"})).expect("tool arguments object"),
    )
}

fn serialize_agent(result: &AgentRunResult) -> Result<Value, String> {
    serde_json::to_value(result).map_err(|error| error.to_string())
}

fn serialize_tool(outcome: &WorkflowToolOutcome) -> Result<Value, String> {
    serde_json::to_value(outcome).map_err(|error| error.to_string())
}

async fn await_departure(scheduler: &mut Scheduler<TaskKey, ()>) -> Departure<TaskKey> {
    tokio::time::timeout(Duration::from_secs(2), scheduler.join_next())
        .await
        .expect("task drain timed out")
        .expect("task departure expected")
}

#[allow(clippy::too_many_arguments)]
async fn run_agent_job<F>(
    scheduler: &mut Scheduler<TaskKey, ()>,
    pool: &Arc<RecordingPool>,
    executor: Arc<dyn AgentExecutor>,
    run_id: &str,
    task_id: &str,
    params: Option<AgentRunParams>,
    serialize: F,
) where
    F: FnOnce(&AgentRunResult) -> Result<Value, String> + Send + 'static,
{
    let key: TaskKey = (run_id.to_string(), task_id.to_string());
    assert!(!scheduler.claim_id(&key).is_empty());
    let pool_job: Arc<dyn McpPoolPort> = Arc::clone(pool) as Arc<dyn McpPoolPort>;
    let run = run_id.to_string();
    let task = task_id.to_string();
    assert!(scheduler.spawn(key, (), move |cancel| async move {
        execute_and_backfill_with(
            pool_job,
            executor,
            "token".into(),
            run,
            task,
            params,
            cancel,
            serialize,
        )
        .await;
        Ok::<(), String>(())
    }));
    let departure = await_departure(scheduler).await;
    release_departure(scheduler, departure, "forget-test");
}

#[allow(clippy::too_many_arguments)]
async fn run_tool_job<F>(
    scheduler: &mut Scheduler<TaskKey, ()>,
    pool: &Arc<RecordingPool>,
    executor: Arc<dyn AgentExecutor>,
    invoker: Arc<dyn WorkflowToolInvoker>,
    run_id: &str,
    task_id: &str,
    payload: Option<(String, Map<String, Value>)>,
    serialize: F,
) where
    F: FnOnce(&WorkflowToolOutcome) -> Result<Value, String> + Send + 'static,
{
    let key: TaskKey = (run_id.to_string(), task_id.to_string());
    assert!(!scheduler.claim_id(&key).is_empty());
    let pool_job: Arc<dyn McpPoolPort> = Arc::clone(pool) as Arc<dyn McpPoolPort>;
    let run = run_id.to_string();
    let task = task_id.to_string();
    assert!(scheduler.spawn(key, (), move |cancel| async move {
        invoke_tool_and_backfill_with(
            pool_job,
            executor,
            invoker,
            "token".into(),
            run,
            task,
            payload,
            cancel,
            serialize,
        )
        .await;
        Ok::<(), String>(())
    }));
    let departure = await_departure(scheduler).await;
    release_departure(scheduler, departure, "forget-test");
}

/// 发现 3：agent 任务的成功、错误、缺 payload、序列化失败、panic、取消退出路径
/// 都必须调用 `forget_run`，多 run 结束后 limits 表清空。
#[tokio::test]
async fn agent_task_exit_paths_call_forget_run_and_clear_limits() {
    let state = TrackingState::new();
    let pool = Arc::new(RecordingPool::new());
    let mut scheduler: Scheduler<TaskKey, ()> = Scheduler::new(CancellationToken::new(), None);
    let ok_executor: Arc<dyn AgentExecutor> = Arc::new(TrackingExecutor {
        state: Arc::clone(&state),
        behavior: Behavior::Ok,
    });
    run_agent_job(
        &mut scheduler,
        &pool,
        ok_executor,
        "run-agent-ok",
        "t-agent-ok",
        Some(agent_params("run-agent-ok")),
        serialize_agent,
    )
    .await;

    let dead_executor: Arc<dyn AgentExecutor> = Arc::new(TrackingExecutor {
        state: Arc::clone(&state),
        behavior: Behavior::Dead,
    });
    run_agent_job(
        &mut scheduler,
        &pool,
        dead_executor,
        "run-agent-dead",
        "t-agent-dead",
        Some(agent_params("run-agent-dead")),
        serialize_agent,
    )
    .await;

    state.seed_limit("run-agent-missing");
    let unused_executor: Arc<dyn AgentExecutor> = Arc::new(TrackingExecutor {
        state: Arc::clone(&state),
        behavior: Behavior::Unused,
    });
    run_agent_job(
        &mut scheduler,
        &pool,
        unused_executor,
        "run-agent-missing",
        "t-agent-missing",
        None,
        serialize_agent,
    )
    .await;

    let serialization_executor: Arc<dyn AgentExecutor> = Arc::new(TrackingExecutor {
        state: Arc::clone(&state),
        behavior: Behavior::Ok,
    });
    run_agent_job(
        &mut scheduler,
        &pool,
        serialization_executor,
        "run-agent-serialization",
        "t-agent-serialization",
        Some(agent_params("run-agent-serialization")),
        |_: &AgentRunResult| Err("simulated serialization failure".into()),
    )
    .await;

    let panic_executor: Arc<dyn AgentExecutor> = Arc::new(TrackingExecutor {
        state: Arc::clone(&state),
        behavior: Behavior::Panic,
    });
    run_agent_job(
        &mut scheduler,
        &pool,
        panic_executor,
        "run-agent-panic",
        "t-agent-panic",
        Some(agent_params("run-agent-panic")),
        serialize_agent,
    )
    .await;

    let key: TaskKey = ("run-agent-cancel".into(), "t-agent-cancel".into());
    assert!(!scheduler.claim_id(&key).is_empty());
    let gate_executor: Arc<dyn AgentExecutor> = Arc::new(TrackingExecutor {
        state: Arc::clone(&state),
        behavior: Behavior::Gate,
    });
    let pool_job: Arc<dyn McpPoolPort> = Arc::clone(&pool) as Arc<dyn McpPoolPort>;
    assert!(scheduler.spawn(key, (), move |cancel| async move {
        execute_and_backfill_with(
            pool_job,
            gate_executor,
            "token".into(),
            "run-agent-cancel".into(),
            "t-agent-cancel".into(),
            Some(agent_params("run-agent-cancel")),
            cancel,
            serialize_agent,
        )
        .await;
        Ok::<(), String>(())
    }));
    state.entered.notified().await;
    assert_eq!(scheduler.cancel_where(|_, _| true), 1);
    let departure = await_departure(&mut scheduler).await;
    release_departure(&mut scheduler, departure, "forget-test");

    let forgotten = state.forgotten();
    for run_id in [
        "run-agent-ok",
        "run-agent-dead",
        "run-agent-missing",
        "run-agent-serialization",
        "run-agent-panic",
        "run-agent-cancel",
    ] {
        assert!(
            forgotten.iter().any(|seen| seen == run_id),
            "agent exit path must call forget_run for {run_id}: {forgotten:?}"
        );
    }
    assert!(
        state.limits_empty(),
        "limits table must be empty after agent exits: {forgotten:?}"
    );
    assert_eq!(
        pool.calls_to("WorkflowAgentResult"),
        4,
        "success/error/missing/serialization paths must backfill"
    );
}

/// 发现 3：tool 任务的成功、错误 outcome、缺 payload、序列化失败、panic、取消退出
/// 路径同样必须调用 `forget_run`，多 run 结束后 limits 表清空。
#[tokio::test]
async fn tool_task_exit_paths_call_forget_run_and_clear_limits() {
    let state = TrackingState::new();
    let pool = Arc::new(RecordingPool::new());
    let mut scheduler: Scheduler<TaskKey, ()> = Scheduler::new(CancellationToken::new(), None);
    let executor: Arc<dyn AgentExecutor> = Arc::new(TrackingExecutor {
        state: Arc::clone(&state),
        behavior: Behavior::Unused,
    });
    let ok_invoker: Arc<dyn WorkflowToolInvoker> = Arc::new(StaticInvoker {
        outcome: WorkflowToolOutcome::Ok {
            structured_content: None,
            content: "tool body".into(),
        },
    });

    state.seed_limit("run-tool-ok");
    run_tool_job(
        &mut scheduler,
        &pool,
        Arc::clone(&executor),
        Arc::clone(&ok_invoker),
        "run-tool-ok",
        "t-tool-ok",
        Some(tool_payload()),
        serialize_tool,
    )
    .await;

    state.seed_limit("run-tool-error");
    let error_invoker: Arc<dyn WorkflowToolInvoker> = Arc::new(StaticInvoker {
        outcome: WorkflowToolOutcome::error(
            WorkflowToolErrorCode::ToolError,
            "Read",
            "simulated tool error",
        ),
    });
    run_tool_job(
        &mut scheduler,
        &pool,
        Arc::clone(&executor),
        error_invoker,
        "run-tool-error",
        "t-tool-error",
        Some(tool_payload()),
        serialize_tool,
    )
    .await;

    state.seed_limit("run-tool-missing");
    run_tool_job(
        &mut scheduler,
        &pool,
        Arc::clone(&executor),
        Arc::clone(&ok_invoker),
        "run-tool-missing",
        "t-tool-missing",
        None,
        serialize_tool,
    )
    .await;

    state.seed_limit("run-tool-serialization");
    run_tool_job(
        &mut scheduler,
        &pool,
        Arc::clone(&executor),
        Arc::clone(&ok_invoker),
        "run-tool-serialization",
        "t-tool-serialization",
        Some(tool_payload()),
        |_: &WorkflowToolOutcome| Err("simulated serialization failure".into()),
    )
    .await;

    state.seed_limit("run-tool-panic");
    let panic_invoker: Arc<dyn WorkflowToolInvoker> = Arc::new(PanicInvoker);
    run_tool_job(
        &mut scheduler,
        &pool,
        Arc::clone(&executor),
        panic_invoker,
        "run-tool-panic",
        "t-tool-panic",
        Some(tool_payload()),
        serialize_tool,
    )
    .await;

    state.seed_limit("run-tool-cancel");
    let cancel_invoker: Arc<dyn WorkflowToolInvoker> = Arc::new(CancelInvoker);
    let key: TaskKey = ("run-tool-cancel".into(), "t-tool-cancel".into());
    assert!(!scheduler.claim_id(&key).is_empty());
    let pool_job: Arc<dyn McpPoolPort> = Arc::clone(&pool) as Arc<dyn McpPoolPort>;
    assert!(scheduler.spawn(key, (), move |cancel| async move {
        invoke_tool_and_backfill_with(
            pool_job,
            executor,
            cancel_invoker,
            "token".into(),
            "run-tool-cancel".into(),
            "t-tool-cancel".into(),
            Some(tool_payload()),
            cancel,
            serialize_tool,
        )
        .await;
        Ok::<(), String>(())
    }));
    assert_eq!(scheduler.cancel_where(|_, _| true), 1);
    let departure = await_departure(&mut scheduler).await;
    release_departure(&mut scheduler, departure, "forget-test");

    let forgotten = state.forgotten();
    for run_id in [
        "run-tool-ok",
        "run-tool-error",
        "run-tool-missing",
        "run-tool-serialization",
        "run-tool-panic",
        "run-tool-cancel",
    ] {
        assert!(
            forgotten.iter().any(|seen| seen == run_id),
            "tool exit path must call forget_run for {run_id}: {forgotten:?}"
        );
    }
    assert!(
        state.limits_empty(),
        "limits table must be empty after tool exits: {forgotten:?}"
    );
    assert_eq!(
        pool.calls_to("WorkflowToolResult"),
        4,
        "success/error/missing/serialization paths must backfill"
    );
}

/// 同一 run 下多个任务并发时，先退出的任务不能清掉仍在飞任务的执行上限事实；
/// 最后一个任务离场才调用 `forget_run`。
#[tokio::test]
async fn concurrent_tasks_in_same_run_defer_forget_until_last_exit() {
    let state = TrackingState::new();
    state.seed_limit("run-shared");
    let executor: Arc<dyn AgentExecutor> = Arc::new(TrackingExecutor {
        state: Arc::clone(&state),
        behavior: Behavior::Unused,
    });
    let tasks = Arc::new(ActiveRunTasks::default());
    scope_active_run_tasks(tasks, async {
        let first = ForgetRunGuard::new(Arc::clone(&executor), "run-shared");
        let second = ForgetRunGuard::new(Arc::clone(&executor), "run-shared");
        drop(first);
        assert!(
            state.forgotten().is_empty(),
            "first task exit must not clear limits still used by the in-flight task"
        );
        assert!(!state.limits_empty());
        drop(second);
        assert_eq!(state.forgotten(), vec!["run-shared".to_string()]);
        assert!(
            state.limits_empty(),
            "last task exit must clear the run limits"
        );
    })
    .await;
}
