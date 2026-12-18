//! 任务离场不得清除执行上限事实：Node 的 `journal/append` 在回填返回后才异步读取。
//!
//! 测试边界：真实 `execute_and_backfill` 辅助函数；仅替换 MCP 池面与执行器内存表。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use peri_acp_types::ports::{McpPoolPort, McpPoolShutdownReport, McpResourceSubscription};
use peri_acp_types::workflow::{
    AgentExecutionLimits, AgentExecutor, AgentRunParams, AgentRunResult, IterationLimitSource,
    Usage,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::execute_and_backfill;

struct OkPool;

#[async_trait]
impl McpPoolPort for OkPool {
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
        _tool: &str,
        _arguments: Value,
        _request_meta: Option<Value>,
    ) -> Result<String, String> {
        Ok("ok".to_string())
    }

    async fn read_instance_resource(&self, _instance: &str, _uri: &str) -> Result<String, String> {
        Err("resource scan is not used by limits tests".to_string())
    }

    async fn subscribe_instance_resource(
        &self,
        _instance: &str,
        _uri: &str,
    ) -> Result<McpResourceSubscription, String> {
        Err("subscription is not used by limits tests".to_string())
    }
}

struct LimitsExecutor {
    calls: AtomicUsize,
    limits: Mutex<Option<AgentExecutionLimits>>,
}

#[async_trait]
impl AgentExecutor for LimitsExecutor {
    async fn execute(&self, params: AgentRunParams) -> AgentRunResult {
        assert_eq!((params.run_id.as_str(), params.agent_id), ("run-limits", 1));
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.limits.lock().unwrap() = Some(AgentExecutionLimits {
            iteration_limit: 42,
            iteration_limit_source: IterationLimitSource::Default,
            iterations_used: Some(7),
        });
        AgentRunResult::Ok {
            output: json!("done"),
            usage: Usage { output_tokens: 1 },
            model: None,
            tool_count: None,
            token_count: None,
            phase: None,
            duration_ms: None,
        }
    }

    fn execution_limits(&self, run_id: &str, agent_id: u64) -> Option<AgentExecutionLimits> {
        assert_eq!((run_id, agent_id), ("run-limits", 1));
        *self.limits.lock().unwrap()
    }

    fn forget_run(&self, run_id: &str) {
        assert_eq!(run_id, "run-limits");
        *self.limits.lock().unwrap() = None;
    }
}

fn agent_params() -> AgentRunParams {
    AgentRunParams {
        run_id: "run-limits".to_string(),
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

#[tokio::test]
async fn task_departure_keeps_execution_limits_for_async_journal() {
    let executor = Arc::new(LimitsExecutor {
        calls: AtomicUsize::new(0),
        limits: Mutex::new(None),
    });
    let executor_dyn: Arc<dyn AgentExecutor> = executor.clone();
    let pool: Arc<dyn McpPoolPort> = Arc::new(OkPool);
    execute_and_backfill(
        pool,
        executor_dyn,
        "token".into(),
        "run-limits".into(),
        "t-limits".into(),
        Some(agent_params()),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        executor.execution_limits("run-limits", 1),
        Some(AgentExecutionLimits {
            iteration_limit: 42,
            iteration_limit_source: IterationLimitSource::Default,
            iterations_used: Some(7),
        }),
        "task departure must keep limits readable for async journal/append"
    );
}
