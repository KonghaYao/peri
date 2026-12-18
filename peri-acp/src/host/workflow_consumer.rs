//! `WorkflowTaskConsumer` —— 宿主侧 agent 任务消费者（就绪、订阅、执行与回填接线）。
//!
//! 设计依据：`docs/design/31-workflow-mcp.md`「一次任务如何完成」「补读与交付」。
//! 会话环境持有本消费者（`host/workspace.rs`），生命周期与 session
//! 相同：
//!
//! 1. **就绪屏障**：在 builtin `workflow` 实例上建立 `workflow://tasks` 订阅并完成
//!    基线读取之后才置 `consumer_ready`；订阅失败 / 中断一律回落 not-ready——
//!    `Workflow` 工具在 not-ready 时拒绝新启动，避免「首个任务无人消费」。
//! 2. **消费**：通知只是唤醒信号（不携带正文）→ `resources/read` 重读任务基线
//!    （`activeTasks` = 未终态任务，重复扫描幂等）→ 对任务经 `WorkflowAgentClaim` 做**唯一 claim**
//!    （claimId 保证请求重试，容量判定在实例内）→ **按任务种类分派**：agent 任务用
//!    会话执行依赖运行 `WorkflowAgentExecutor` 并经 `WorkflowAgentResult` 回填；
//!    tool 任务交给会话 canonical 调用入口（`WorkflowToolInvoker`）并经
//!    `WorkflowToolResult` 回填（`_meta` 携带消费者令牌）。有界并发取自 run 自身的
//!    执行权威（`maxConcurrency` + 任务表在执行数），tool 任务不占 agent 槽位
//!    （design §5.2 第 5 条；issue #407）。
//! 3. **关闭**：会话关闭取消消费者；在飞执行取消并有界等待，不残留 detached 执行。
//!
//! 边界：
//! - 任务发现经 MCP 资源面（与 wire 形态解耦；Node 侧 `agent/task` 发布在 P6 落地）；
//! - claim/ready/backfill 均经鉴权 tools/call；容量与唯一 claim 由实例裁决；
//! - 执行依赖（executor）由会话装配面注入**与旧链同一实例**，不在此二次构造
//!   （P5 删除旧链后，本模块是该依赖的唯一持有者）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::ports::{McpPoolPort, McpResourceSubscription};
use peri_acp_types::workflow::{
    AgentExecutor, WorkflowToolCall, WorkflowToolErrorCode, WorkflowToolInvoker,
    WorkflowToolOutcome,
};
use peri_mcp_workflow::{
    WorkflowTaskKind, WorkflowTaskRecord, TASKS_URI, WORKFLOW_CONSUMER_META_KEY,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::task_consumer::retry::{sleep_backoff, until_cancelled, RetryPolicy};

/// builtin workflow 实例名（池内寻址）。
const WORKFLOW_INSTANCE: &str = "workflow";
/// 回填工具名（host-only，`model_visible = false`）。
const AGENT_RESULT_TOOL: &str = "WorkflowAgentResult";
/// 脚本工具调用回填工具名（host-only，`model_visible = false`）。
const TOOL_RESULT_TOOL: &str = "WorkflowToolResult";
/// `InvocationOrigin::Host { namespace: "workflow" }` 的调用序号权威（进程内单调；
/// 只作执行身份的表达，不参与安全裁决）。
static WORKFLOW_TOOL_SEQ: AtomicU64 = AtomicU64::new(0);
/// 订阅重建的初始退避。
const RESUBSCRIBE_INITIAL_BACKOFF: Duration = Duration::from_millis(200);
/// 订阅重建退避上界（实例初始化中 / 重连期间不空转）。
const RESUBSCRIBE_MAX_BACKOFF: Duration = Duration::from_secs(5);
/// 关闭时等待在飞执行收口的上界；超时强制中止并记录（design §5.5 第 ②/④ 步）。
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// 回填投递的初始退避（线性增长，上界见 `BACKFILL_MAX_BACKOFF`）。
const BACKFILL_INITIAL_BACKOFF: Duration = Duration::from_millis(250);
/// 回填投递的退避上界。结果在服务器接受前一直保留：通道恢复后继续重投，
/// 不重新执行工具。
const BACKFILL_MAX_BACKOFF: Duration = Duration::from_secs(5);

/// `workflow://tasks` 正文的最小消费视图。
///
/// 只取发现所需的身份字段：`activeTasks` 是「未终态任务」基线（每次唤醒重读即幂等）；
/// 任务是否可执行由任务表的唯一 claim 裁决，**不**镜像状态机（状态单一权威在
/// `peri-workflow` 任务表）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskPage {
    #[serde(default)]
    active_tasks: Vec<TaskRef>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskRef {
    task_id: String,
    run_id: String,
}

/// 消费者句柄：持取消位与后台任务句柄；`stop` 取消并有界等待收口。
pub(crate) struct WorkflowTaskConsumer {
    cancel: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

/// 无 canonical 调用入口的部署形态（无 MCP 装配）：脚本工具调用显式
/// `tool_unavailable`，不伪造成功。
pub(crate) struct UnavailableToolInvoker;

#[async_trait::async_trait]
impl WorkflowToolInvoker for UnavailableToolInvoker {
    async fn invoke_tool(&self, call: WorkflowToolCall) -> WorkflowToolOutcome {
        WorkflowToolOutcome::error(
            WorkflowToolErrorCode::ToolUnavailable,
            call.tool_name,
            "workflow tool calls are unavailable: this session has no canonical invocation entry",
        )
    }
}

impl WorkflowTaskConsumer {
    /// 启动消费者（订阅与就绪在后台异步完成；调用方不阻塞）。
    pub(crate) fn start(
        pool: Arc<dyn McpPoolPort>,
        token: String,
        executor: Arc<dyn AgentExecutor>,
        tool_invoker: Arc<dyn WorkflowToolInvoker>,
        session_id: String,
    ) -> Self {
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let handle = tokio::spawn(async move {
            run(pool, token, executor, tool_invoker, session_id, task_cancel).await;
        });
        Self { cancel, handle }
    }

    /// 停止消费者：取消订阅与在飞执行，有界等待后台任务收口（幂等）。
    pub(crate) async fn stop(mut self) {
        self.cancel.cancel();
        if tokio::time::timeout(DRAIN_TIMEOUT, &mut self.handle)
            .await
            .is_err()
        {
            warn!(
                target: "workflow.consumer",
                "workflow task consumer did not drain in time; aborting"
            );
            self.handle.abort();
        }
    }
}

impl Drop for WorkflowTaskConsumer {
    fn drop(&mut self) {
        // 兜底：环境未走显式 shutdown 即被丢弃时，取消后台任务（不能 await 收口）。
        self.cancel.cancel();
    }
}

/// 消费者主循环：绑定令牌 → 订阅 → 消费 → 订阅终止后退避重建。
async fn run(
    pool: Arc<dyn McpPoolPort>,
    token: String,
    executor: Arc<dyn AgentExecutor>,
    tool_invoker: Arc<dyn WorkflowToolInvoker>,
    session_id: String,
    cancel: CancellationToken,
) {
    // 令牌绑定先于订阅：回填授权（`consumer_bound`）与就绪位（`consumer_ready`）是两条
    // 独立判定；绑定幂等（重复返回同一令牌）。
    let mut backoff = RESUBSCRIBE_INITIAL_BACKOFF;
    let mut announced = false;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        match tokio::select! {
            biased;
            // 建立订阅可能等待实例侧就绪（有界）：会话关闭不等满超时。
            _ = cancel.cancelled() => break,
            subscription = pool.subscribe_instance_resource(WORKFLOW_INSTANCE, TASKS_URI) => {
                subscription
            }
        } {
            Ok(subscription) => {
                backoff = RESUBSCRIBE_INITIAL_BACKOFF;
                if announced {
                    info!(
                        target: "workflow.consumer",
                        session_id = %session_id,
                        "workflow task subscription re-established"
                    );
                }
                announced = false;
                drive(
                    &pool,
                    &executor,
                    &tool_invoker,
                    &session_id,
                    &token,
                    subscription,
                    &cancel,
                )
                .await;
                // 订阅终止（实例重连 / 移除 / 池释放）：就绪位回落，重建后再置位。
                let _ = set_ready(&pool, &token, false).await;
            }
            Err(error) => {
                let _ = set_ready(&pool, &token, false).await;
                if !announced {
                    announced = true;
                    warn!(
                        target: "workflow.consumer",
                        session_id = %session_id,
                        error = %error,
                        "workflow task subscription unavailable; retrying"
                    );
                } else {
                    debug!(
                        target: "workflow.consumer",
                        session_id = %session_id,
                        error = %error,
                        "workflow task subscription still unavailable"
                    );
                }
            }
        }
        if !sleep_backoff(&cancel, backoff).await {
            break;
        }
        backoff = (backoff * 2).min(RESUBSCRIBE_MAX_BACKOFF);
    }
    let _ = set_ready(&pool, &token, false).await;
    debug!(target: "workflow.consumer", session_id = %session_id, "workflow task consumer stopped");
}

/// 单条订阅的生命周期：基线 → 置就绪 → 增量唤醒 → 收口在飞执行。
async fn drive(
    pool: &Arc<dyn McpPoolPort>,
    executor: &Arc<dyn AgentExecutor>,
    tool_invoker: &Arc<dyn WorkflowToolInvoker>,
    session_id: &str,
    token: &str,
    mut subscription: McpResourceSubscription,
    cancel: &CancellationToken,
) {
    let mut inflight: JoinSet<()> = JoinSet::new();
    let drive_cancel = cancel.child_token();
    let mut executions = std::collections::HashMap::new();
    let mut claims = std::collections::HashMap::new();
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // A replaced subscription cannot leave abandoned executing claims behind.
    if set_ready(pool, token, false).await.is_err() {
        return;
    }

    // 订阅确认后立即 read 建立基线（design §4.3 第 1 步）。基线失败不置就绪：
    // 句柄随本函数返回 drop（注销订阅），由外层退避重建。
    if let Err(error) = scan(
        pool,
        executor,
        tool_invoker,
        token,
        &mut inflight,
        &mut executions,
        &mut claims,
        &drive_cancel,
    )
    .await
    {
        warn!(
            target: "workflow.consumer",
            session_id,
            error = %error,
            "workflow task baseline read failed; consumer stays not-ready"
        );
        return;
    }
    if set_ready(pool, token, true).await.is_err() {
        return;
    }
    info!(
        target: "workflow.consumer",
        session_id,
        "workflow task consumer ready"
    );

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            wake = subscription.next() => match wake {
                Some(uri) if uri == TASKS_URI => {
                    if let Err(error) = scan(
                        pool, executor, tool_invoker, token, &mut inflight, &mut executions, &mut claims, &drive_cancel,
                    )
                    .await
                    {
                        // 通知只是唤醒信号：单次读取失败不改变就绪位，下一次唤醒重试。
                        warn!(
                            target: "workflow.consumer",
                            session_id,
                            error = %error,
                            "workflow task scan failed; next wake-up retries"
                        );
                    }
                }
                Some(_) => {}
                None => break,
            },
            _ = poll.tick() => {
                if let Err(error) = scan(pool, executor, tool_invoker, token, &mut inflight, &mut executions, &mut claims, &drive_cancel).await {
                    warn!(%error, "workflow task reconciliation failed");
                    break;
                }
            },
            Some(joined) = inflight.join_next(), if !inflight.is_empty() => {
                if let Err(error) = joined {
                    warn!(
                        target: "workflow.consumer",
                        session_id,
                        error = %error,
                        "workflow task execution panicked"
                    );
                }
            }
        }
    }

    drive_cancel.cancel();
    // 收口：在飞执行的子令牌随父取消传导；有界等待，超时强制中止并记录。
    if tokio::time::timeout(DRAIN_TIMEOUT, async {
        while inflight.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        warn!(
            target: "workflow.consumer",
            session_id,
            inflight = inflight.len(),
            "workflow task executions did not drain in time; aborting"
        );
        inflight.abort_all();
        while inflight.join_next().await.is_some() {}
    }
}

/// 读取任务基线并对可 claim 的任务登记执行（幂等：重复扫描由唯一 claim 吸收）。
// 消费者装配面：端口、任务表状态与取消逐项注入；分组会与调用点的可变借用冲突。
#[allow(clippy::too_many_arguments)]
async fn scan(
    pool: &Arc<dyn McpPoolPort>,
    executor: &Arc<dyn AgentExecutor>,
    tool_invoker: &Arc<dyn WorkflowToolInvoker>,
    token: &str,
    inflight: &mut JoinSet<()>,
    executions: &mut std::collections::HashMap<(String, String), CancellationToken>,
    claims: &mut std::collections::HashMap<(String, String), String>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let payload = pool
        .read_instance_resource(WORKFLOW_INSTANCE, TASKS_URI)
        .await?;
    let page: TaskPage = serde_json::from_str(&payload)
        .map_err(|error| format!("invalid {TASKS_URI} payload: {error}"))?;
    let active: std::collections::HashSet<_> = page
        .active_tasks
        .iter()
        .map(|task| (task.run_id.clone(), task.task_id.clone()))
        .collect();
    executions.retain(|key, cancellation| {
        if active.contains(key) {
            true
        } else {
            cancellation.cancel();
            false
        }
    });
    claims.retain(|key, _| active.contains(key));
    for task in page.active_tasks {
        if cancel.is_cancelled() {
            break;
        }
        let key = (task.run_id.clone(), task.task_id.clone());
        if executions.contains_key(&key) {
            continue;
        }
        let claim_id = claims
            .entry(key.clone())
            .or_insert_with(|| uuid::Uuid::new_v4().to_string());
        let payload = pool
            .call_instance_tool(
                WORKFLOW_INSTANCE,
                "WorkflowAgentClaim",
                json!({"runId":task.run_id,"taskId":task.task_id,"claimId":claim_id}),
                Some(consumer_meta(token)),
            )
            .await?;
        let record: Option<WorkflowTaskRecord> = serde_json::from_str(&payload)
            .map_err(|error| format!("invalid workflow claim: {error}"))?;
        if let Some(record) = record {
            let task_cancel = cancel.child_token();
            executions.insert(key, task_cancel.clone());
            let pool = Arc::clone(pool);
            let executor = Arc::clone(executor);
            let tool_invoker = Arc::clone(tool_invoker);
            let token = token.to_string();
            // 按任务种类分派：agent 走引擎执行器，tool 走会话 canonical 调用管线。
            // 两条路径共用同一 claim / 终态回填 / 取消语义。
            match record.kind() {
                WorkflowTaskKind::Agent => {
                    inflight.spawn(async move {
                        execute_and_backfill(pool, executor, token, record, task_cancel).await;
                    });
                }
                WorkflowTaskKind::Tool => {
                    inflight.spawn(async move {
                        invoke_tool_and_backfill(pool, tool_invoker, token, record, task_cancel)
                            .await;
                    });
                }
            }
        }
    }
    Ok(())
}

/// 执行单个 agent 任务并回填结果（`WorkflowAgentResult`，`_meta` 携带消费者令牌）。
async fn execute_and_backfill(
    pool: Arc<dyn McpPoolPort>,
    executor: Arc<dyn AgentExecutor>,
    token: String,
    record: WorkflowTaskRecord,
    task_cancel: CancellationToken,
) {
    let run_id = record.run_id.clone();
    let task_id = record.task_id.clone();
    let Some(params) = record.params.agent_params().cloned() else {
        warn!(
            target: "workflow.consumer",
            run_id = %run_id,
            task_id = %task_id,
            "agent task has no agent payload; task remains executing"
        );
        return;
    };
    let result = tokio::select! {
        biased;
        // kill / 会话关闭：任务表已由取消路径提交 `cancelled` 终态（唯一提交点），
        // 执行侧只负责停止，不重复结算（迟到回填由任务表幂等吸收）。
        _ = task_cancel.cancelled() => {
            debug!(
                target: "workflow.consumer",
                run_id = %run_id,
                task_id = %task_id,
                "workflow task cancelled before completion"
            );
            return;
        }
        result = executor.execute(params) => result,
    };
    let result_value = match serde_json::to_value(&result) {
        Ok(value) => value,
        Err(error) => {
            warn!(
                target: "workflow.consumer",
                run_id = %run_id,
                task_id = %task_id,
                error = %error,
                "workflow task result is not serializable; result not delivered"
            );
            return;
        }
    };
    let arguments = json!({ "runId": run_id, "taskId": task_id, "result": result_value });
    backfill_task(
        pool,
        token,
        AGENT_RESULT_TOOL,
        arguments,
        &run_id,
        &task_id,
        &task_cancel,
    )
    .await;
}

/// 执行单个脚本工具任务并回填结果（`WorkflowToolResult`，`_meta` 携带消费者令牌）。
///
/// 取消令牌只作为 canonical 调用的**准入前**放弃信号（随 `WorkflowToolCall` 传入）：
/// 已 dispatch 的 MCP 调用不因 run kill 被强行中断（既有不变量）；调用结束后仍按
/// 单次终态提交回填（任务表已取消时幂等返回首次终态）。
async fn invoke_tool_and_backfill(
    pool: Arc<dyn McpPoolPort>,
    invoker: Arc<dyn WorkflowToolInvoker>,
    token: String,
    record: WorkflowTaskRecord,
    task_cancel: CancellationToken,
) {
    let run_id = record.run_id.clone();
    let task_id = record.task_id.clone();
    let Some((tool_name, arguments)) = record.params.tool_call() else {
        warn!(
            target: "workflow.consumer",
            run_id = %run_id,
            task_id = %task_id,
            "tool task has no tool payload; task remains executing"
        );
        return;
    };
    let call = WorkflowToolCall {
        run_id: run_id.clone(),
        task_id: task_id.clone(),
        // 同一 namespace 的调用序号由本进程单调签发（不参与安全裁决）。
        seq: WORKFLOW_TOOL_SEQ.fetch_add(1, Ordering::Relaxed),
        tool_name: tool_name.to_string(),
        arguments: arguments.clone(),
        cancel: task_cancel.clone(),
    };
    let outcome = invoker.invoke_tool(call).await;
    let outcome_value = match serde_json::to_value(&outcome) {
        Ok(value) => value,
        Err(error) => {
            warn!(
                target: "workflow.consumer",
                run_id = %run_id,
                task_id = %task_id,
                error = %error,
                "workflow tool outcome is not serializable; result not delivered"
            );
            return;
        }
    };
    let arguments = json!({ "runId": run_id, "taskId": task_id, "outcome": outcome_value });
    backfill_task(
        pool,
        token,
        TOOL_RESULT_TOOL,
        arguments,
        &run_id,
        &task_id,
        &task_cancel,
    )
    .await;
}

/// 可重试回填一次任务终态（先提交任务表由实例完成；本函数只负责投递与退避）。
///
/// 投递失败时**保留已计算的 outcome**并持续重投（退避有上界），直到服务器接受或
/// 任务被取消：`await tool(...)` 不会因一次通道故障永久悬挂，重投也不会重新执行
/// 工具。任务在投递成功前保持 executing；run 终止路径仍会取消并结算未回填任务。
#[allow(clippy::too_many_arguments)]
async fn backfill_task(
    pool: Arc<dyn McpPoolPort>,
    token: String,
    backfill_tool: &str,
    arguments: Value,
    run_id: &str,
    task_id: &str,
    task_cancel: &CancellationToken,
) {
    let mut meta = Map::new();
    meta.insert(WORKFLOW_CONSUMER_META_KEY.to_string(), Value::String(token));
    let policy = RetryPolicy::linear(BACKFILL_INITIAL_BACKOFF, BACKFILL_MAX_BACKOFF);
    let pool_ref = &pool;
    let backfill_tool_ref = backfill_tool;
    let arguments_ref = &arguments;
    let meta_ref = &meta;
    let run_id_ref = run_id;
    let task_id_ref = task_id;
    let _ = until_cancelled(policy, task_cancel, move |attempt| {
        let pool = pool_ref;
        let arguments = arguments_ref;
        let meta = meta_ref;
        async move {
            match pool
                .call_instance_tool(
                    WORKFLOW_INSTANCE,
                    backfill_tool_ref,
                    arguments.clone(),
                    Some(Value::Object(meta.clone())),
                )
                .await
            {
                Ok(_) => {
                    debug!(
                        target: "workflow.consumer",
                        run_id = %run_id_ref,
                        task_id = %task_id_ref,
                        backfill_tool = backfill_tool_ref,
                        attempt,
                        "workflow task result delivered"
                    );
                    Ok(())
                }
                Err(error) => {
                    if attempt == 1 {
                        warn!(
                            target: "workflow.consumer",
                            run_id = %run_id_ref,
                            task_id = %task_id_ref,
                            backfill_tool = backfill_tool_ref,
                            error = %error,
                            "workflow task result delivery failed; retaining the computed \
                             outcome and retrying until accepted"
                        );
                    } else {
                        debug!(
                            target: "workflow.consumer",
                            run_id = %run_id_ref,
                            task_id = %task_id_ref,
                            backfill_tool = backfill_tool_ref,
                            attempt,
                            error = %error,
                            "workflow task result delivery retry failed"
                        );
                    }
                    Err(error)
                }
            }
        }
    })
    .await;
}

fn consumer_meta(token: &str) -> Value {
    json!({WORKFLOW_CONSUMER_META_KEY:token})
}

async fn set_ready(pool: &Arc<dyn McpPoolPort>, token: &str, ready: bool) -> Result<(), String> {
    pool.call_instance_tool(
        WORKFLOW_INSTANCE,
        "WorkflowConsumerReady",
        json!({"ready":ready}),
        Some(consumer_meta(token)),
    )
    .await
    .map(|_| ())
}
