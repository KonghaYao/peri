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

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use peri_acp_types::ports::{McpPoolPort, McpResourceSubscription};
use peri_acp_types::workflow::{
    AgentExecutor, AgentRunParams, AgentRunResult, WorkflowToolCall, WorkflowToolErrorCode,
    WorkflowToolInvoker, WorkflowToolOutcome,
};
use peri_mcp_workflow::{
    WorkflowTaskKind, WorkflowTaskRecord, TASKS_URI, WORKFLOW_CONSUMER_META_KEY,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, warn};

use super::task_consumer::jobs::{select_cancel, Departure, Scheduler};
use super::task_consumer::retry::{until_cancelled, RetryPolicy};
use super::task_consumer::runner::{self, Backend, ReconnectPolicy, DRAIN_TIMEOUT};

/// builtin workflow 实例名（池内寻址）。
const WORKFLOW_INSTANCE: &str = "workflow";
/// 回填工具名（host-only，`model_visible = false`）。
const AGENT_RESULT_TOOL: &str = "WorkflowAgentResult";
/// 脚本工具调用回填工具名（host-only，`model_visible = false`）。
const TOOL_RESULT_TOOL: &str = "WorkflowToolResult";
/// `InvocationOrigin::Host { namespace: "workflow" }` 的调用序号权威（进程内单调；
/// 只作执行身份的表达，不参与安全裁决）。
static WORKFLOW_TOOL_SEQ: AtomicU64 = AtomicU64::new(0);
/// 回填投递的初始退避（线性增长，上界见 `BACKFILL_MAX_BACKOFF`）。
const BACKFILL_INITIAL_BACKOFF: Duration = Duration::from_millis(250);
/// 回填投递的退避上界。瞬时故障下结果在服务器接受前一直保留：通道恢复后继续
/// 重投，不重新执行工具；稳定永久拒绝则停止重试并交由任务离场释放本地登记。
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
            let mut backend = WorkflowBackend {
                pool,
                token,
                executor,
                tool_invoker,
                session_id: session_id.clone(),
                root: task_cancel.clone(),
                active: None,
                run_tasks: Arc::new(ActiveRunTasks::default()),
            };
            runner::run(&mut backend, &task_cancel).await;
            debug!(
                target: "workflow.consumer",
                session_id = %session_id,
                "workflow task consumer stopped"
            );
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

/// 任务在会话内的逻辑键：`(runId, taskId)`（`taskId` 作用域 = 单次 run）。
type TaskKey = (String, String);

/// 同一 run 的在飞任务计数。
///
/// `forget_run` 回收的是整个 run 的执行上限事实；同一 run 下多个 agent/tool 任务
/// 可以并行执行，单个任务先退出时不能清掉其他在飞任务尚未结算的 limits。计数在
/// 任务进入执行时登记、退出时递减，只有最后一个任务离场才真正回收。
#[derive(Default)]
struct ActiveRunTasks {
    counts: Mutex<HashMap<String, usize>>,
}

impl ActiveRunTasks {
    fn enter(self: &Arc<Self>, run_id: &str) -> Arc<Self> {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *counts.entry(run_id.to_string()).or_insert(0) += 1;
        Arc::clone(self)
    }

    /// 递减该 run 的在飞计数；返回是否已无在飞任务（需要回收 limits）。
    fn leave(&self, run_id: &str) -> bool {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(count) = counts.get_mut(run_id) else {
            return true;
        };
        *count = count.saturating_sub(1);
        if *count == 0 {
            counts.remove(run_id);
            true
        } else {
            false
        }
    }
}

tokio::task_local! {
    /// 当前任务所属消费者的 run 在飞计数；直接调用任务辅助函数（测试）时未绑定，
    /// 由守卫按单任务立即回收。
    static ACTIVE_RUN_TASKS: Arc<ActiveRunTasks>;
}

async fn scope_active_run_tasks<T>(
    tasks: Arc<ActiveRunTasks>,
    future: impl std::future::Future<Output = T>,
) -> T {
    ACTIVE_RUN_TASKS.scope(tasks, future).await
}

/// 任务退出守卫：无论成功、错误、取消、早退、序列化失败还是 panic，都通知执行器
/// 回收该 run 的执行上限记录，避免任务离场后 limits 残留。
struct ForgetRunGuard {
    executor: Arc<dyn AgentExecutor>,
    run_id: String,
    tracker: Option<Arc<ActiveRunTasks>>,
}

impl ForgetRunGuard {
    fn new(executor: Arc<dyn AgentExecutor>, run_id: &str) -> Self {
        let tracker = ACTIVE_RUN_TASKS.try_with(|tasks| tasks.enter(run_id)).ok();
        Self {
            executor,
            run_id: run_id.to_string(),
            tracker,
        }
    }
}

impl Drop for ForgetRunGuard {
    fn drop(&mut self) {
        let should_forget = self
            .tracker
            .as_ref()
            .is_none_or(|tasks| tasks.leave(&self.run_id));
        if should_forget {
            self.executor.forget_run(&self.run_id);
        }
    }
}

/// 当前订阅会话的在飞执行集合；订阅结束/关闭时整体取消并有界收口。
struct ActiveWorkflowSession {
    cancel: CancellationToken,
    scheduler: Scheduler<TaskKey, ()>,
}

/// Workflow 消费者适配：MCP 资源订阅 + 基线/增量扫描 + 按种类分派执行与回填。
struct WorkflowBackend {
    pool: Arc<dyn McpPoolPort>,
    token: String,
    executor: Arc<dyn AgentExecutor>,
    tool_invoker: Arc<dyn WorkflowToolInvoker>,
    session_id: String,
    root: CancellationToken,
    active: Option<ActiveWorkflowSession>,
    run_tasks: Arc<ActiveRunTasks>,
}

enum DriveEvent {
    Wake(Option<String>),
    Tick,
    Departure(Option<Departure<TaskKey>>),
}

impl WorkflowBackend {
    async fn scan_active(&mut self) -> Result<(), String> {
        let Self {
            pool,
            token,
            executor,
            tool_invoker,
            active,
            run_tasks,
            ..
        } = self;
        let active = active.as_mut().expect("active workflow session");
        let ActiveWorkflowSession { cancel, scheduler } = active;
        scan(
            pool,
            executor,
            tool_invoker,
            token,
            scheduler,
            cancel,
            run_tasks,
        )
        .await
    }
}

#[async_trait::async_trait]
impl Backend for WorkflowBackend {
    type Session = McpResourceSubscription;

    fn name(&self) -> &'static str {
        "workflow"
    }

    async fn connect(&mut self) -> Result<McpResourceSubscription, String> {
        let subscription = self
            .pool
            .subscribe_instance_resource(WORKFLOW_INSTANCE, TASKS_URI)
            .await?;
        let cancel = self.root.child_token();
        let scheduler = Scheduler::new(cancel.clone(), None);
        self.active = Some(ActiveWorkflowSession { cancel, scheduler });
        Ok(subscription)
    }

    async fn refresh(&mut self, _session: &mut McpResourceSubscription) -> Result<(), String> {
        self.scan_active().await
    }

    async fn drive(&mut self, mut subscription: McpResourceSubscription) {
        let mut poll = tokio::time::interval(Duration::from_millis(250));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let event = {
                let active = self.active.as_mut().expect("active workflow session");
                tokio::select! {
                    biased;
                    wake = subscription.next() => DriveEvent::Wake(wake),
                    _ = poll.tick() => DriveEvent::Tick,
                    departure = active.scheduler.join_next(), if active.scheduler.has_jobs() => {
                        DriveEvent::Departure(departure)
                    },
                }
            };
            match event {
                DriveEvent::Wake(Some(uri)) if uri == TASKS_URI => {
                    if let Err(error) = self.scan_active().await {
                        // 通知只是唤醒信号：单次读取失败不改变就绪位，下一次唤醒重试。
                        warn!(
                            target: "workflow.consumer",
                            session_id = %self.session_id,
                            error = %error,
                            "workflow task scan failed; next wake-up retries"
                        );
                    }
                }
                DriveEvent::Wake(Some(_)) => {}
                DriveEvent::Wake(None) => break,
                DriveEvent::Tick => {
                    if let Err(error) = self.scan_active().await {
                        // 周期对账与通知唤醒同属尽力扫描：瞬时读取/认领失败不能
                        // 结束订阅会话，否则 runner 会按重连策略取消在飞任务并撤销
                        // 就绪；保留现有执行，等下一次 tick / 唤醒重试。
                        warn!(
                            target: "workflow.consumer",
                            session_id = %self.session_id,
                            error = %error,
                            "workflow task reconciliation failed; next tick retries"
                        );
                    }
                }
                DriveEvent::Departure(departure) => {
                    let Some(departure) = departure else {
                        continue;
                    };
                    let Some(active) = self.active.as_mut() else {
                        continue;
                    };
                    release_departure(&mut active.scheduler, departure, &self.session_id);
                }
            }
        }
    }

    async fn set_ready(&mut self, ready: bool) -> Result<(), String> {
        set_ready(&self.pool, &self.token, ready).await
    }

    async fn on_shutdown(&mut self, timeout: Duration) -> usize {
        let Some(mut active) = self.active.take() else {
            return 0;
        };
        active.cancel.cancel();
        let outcome = active.scheduler.drain(timeout, |_| {}).await;
        if outcome.drained {
            0
        } else {
            outcome.remaining
        }
    }

    fn reconnect_policy(&self) -> ReconnectPolicy {
        ReconnectPolicy::cancel()
    }
}

/// 处理一个任务离场：记录执行错误并释放本地登记与 claim。
///
/// 所有退出路径（正常完成、取消、错误、panic、早退）最终都汇入这里，保证
/// 调度器的 running 键与稳定 claimId 不会残留。服务器上的任务终态由回填（或
/// run 终止路径）收敛；本地释放后不会继续占住该任务键。
fn release_departure(
    scheduler: &mut Scheduler<TaskKey, ()>,
    departure: Departure<TaskKey>,
    session_id: &str,
) {
    match &departure.outcome {
        Ok(Ok(())) => {}
        Ok(Err(error)) => warn!(
            target: "workflow.consumer",
            session_id,
            error = %error,
            "workflow task execution failed"
        ),
        Err(error) => warn!(
            target: "workflow.consumer",
            session_id,
            error = %error,
            "workflow task execution panicked"
        ),
    }
    if let Some(key) = departure.key {
        scheduler.remove(&key);
        scheduler.forget_claim(&key);
    }
}

/// 读取任务基线并对可 claim 的任务登记执行（幂等：重复扫描由唯一 claim 吸收）。
async fn scan(
    pool: &Arc<dyn McpPoolPort>,
    executor: &Arc<dyn AgentExecutor>,
    tool_invoker: &Arc<dyn WorkflowToolInvoker>,
    token: &str,
    scheduler: &mut Scheduler<TaskKey, ()>,
    cancel: &CancellationToken,
    run_tasks: &Arc<ActiveRunTasks>,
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
    scheduler.retain_running(|key| active.contains(key));
    scheduler.retain_claims(|key| active.contains(key));
    for task in page.active_tasks {
        if cancel.is_cancelled() {
            break;
        }
        let key = (task.run_id.clone(), task.task_id.clone());
        if scheduler.is_running(&key) {
            continue;
        }
        let claim_id = scheduler.claim_id(&key);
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
            let run_id = record.run_id.clone();
            let task_id = record.task_id.clone();
            let agent_params = record.params.agent_params().cloned();
            let tool_payload = record
                .params
                .tool_call()
                .map(|(tool_name, arguments)| (tool_name.to_string(), arguments.clone()));
            let kind = record.kind();
            let pool = Arc::clone(pool);
            let executor = Arc::clone(executor);
            let tool_invoker = Arc::clone(tool_invoker);
            let token = token.to_string();
            let run_tasks = Arc::clone(run_tasks);
            // 按任务种类分派：agent 走引擎执行器，tool 走会话 canonical 调用管线。
            // 两条路径共用同一 claim / 终态回填 / 取消语义。
            let spawned = match kind {
                WorkflowTaskKind::Agent => scheduler.spawn(key, (), move |task_cancel| {
                    scope_active_run_tasks(run_tasks, async move {
                        execute_and_backfill(
                            pool,
                            executor,
                            token,
                            run_id,
                            task_id,
                            agent_params,
                            task_cancel,
                        )
                        .await;
                        Ok::<(), String>(())
                    })
                }),
                WorkflowTaskKind::Tool => scheduler.spawn(key, (), move |task_cancel| {
                    scope_active_run_tasks(run_tasks, async move {
                        invoke_tool_and_backfill(
                            pool,
                            executor,
                            tool_invoker,
                            token,
                            run_id,
                            task_id,
                            tool_payload,
                            task_cancel,
                        )
                        .await;
                        Ok::<(), String>(())
                    })
                }),
            };
            debug_assert!(spawned, "workflow task key was not running before spawn");
        }
    }
    Ok(())
}

/// 执行单个 agent 任务并回填结果（`WorkflowAgentResult`，`_meta` 携带消费者令牌）。
async fn execute_and_backfill(
    pool: Arc<dyn McpPoolPort>,
    executor: Arc<dyn AgentExecutor>,
    token: String,
    run_id: String,
    task_id: String,
    params: Option<AgentRunParams>,
    task_cancel: CancellationToken,
) {
    execute_and_backfill_with(
        pool,
        executor,
        token,
        run_id,
        task_id,
        params,
        task_cancel,
        |result| serde_json::to_value(result).map_err(|error| error.to_string()),
    )
    .await;
}

/// 与 [`execute_and_backfill`] 相同，但注入结果序列化器（测试可模拟不可序列化结果）。
#[allow(clippy::too_many_arguments)]
async fn execute_and_backfill_with<F>(
    pool: Arc<dyn McpPoolPort>,
    executor: Arc<dyn AgentExecutor>,
    token: String,
    run_id: String,
    task_id: String,
    params: Option<AgentRunParams>,
    task_cancel: CancellationToken,
    serialize: F,
) where
    F: FnOnce(&AgentRunResult) -> Result<Value, String>,
{
    let _forget_run = ForgetRunGuard::new(Arc::clone(&executor), &run_id);
    let result = match params {
        Some(params) => match select_cancel(&task_cancel, executor.execute(params)).await {
            Some(result) => result,
            None => {
                // kill / 会话关闭：任务表已由取消路径提交 `cancelled` 终态（唯一提交点），
                // 执行侧只负责停止，不重复结算（迟到回填由任务表幂等吸收）。
                debug!(
                    target: "workflow.consumer",
                    run_id = %run_id,
                    task_id = %task_id,
                    "workflow task cancelled before completion"
                );
                return;
            }
        },
        None => {
            warn!(
                target: "workflow.consumer",
                run_id = %run_id,
                task_id = %task_id,
                "agent task has no agent payload; backfilling explicit failed terminal"
            );
            AgentRunResult::Dead {
                scope_close_incomplete: false,
                reason: Some("missing-agent-payload".to_string()),
                detail: Some("agent task has no agent payload".to_string()),
                duration_ms: None,
                token_count: None,
            }
        }
    };
    backfill_agent_result(
        &pool,
        token,
        &run_id,
        &task_id,
        &result,
        &task_cancel,
        serialize,
    )
    .await;
}

/// 序列化并回填 agent 结果；序列化失败时收敛为明确的失败终态而不是留白。
#[allow(clippy::too_many_arguments)]
async fn backfill_agent_result<F>(
    pool: &Arc<dyn McpPoolPort>,
    token: String,
    run_id: &str,
    task_id: &str,
    result: &AgentRunResult,
    task_cancel: &CancellationToken,
    serialize: F,
) where
    F: FnOnce(&AgentRunResult) -> Result<Value, String>,
{
    let result_value = match serialize(result) {
        Ok(value) => value,
        Err(error) => {
            warn!(
                target: "workflow.consumer",
                run_id = %run_id,
                task_id = %task_id,
                error = %error,
                "workflow task result is not serializable; backfilling explicit failed terminal"
            );
            let fallback = AgentRunResult::Dead {
                scope_close_incomplete: false,
                reason: Some("result-not-serializable".to_string()),
                detail: Some(format!(
                    "workflow task result could not be serialized: {error}"
                )),
                duration_ms: None,
                token_count: None,
            };
            match serde_json::to_value(&fallback) {
                Ok(value) => value,
                Err(fallback_error) => {
                    warn!(
                        target: "workflow.consumer",
                        run_id = %run_id,
                        task_id = %task_id,
                        error = %fallback_error,
                        "workflow task failed terminal fallback is not serializable; \
                         releasing task without backfill"
                    );
                    return;
                }
            }
        }
    };
    let arguments = json!({ "runId": run_id, "taskId": task_id, "result": result_value });
    backfill_task(
        Arc::clone(pool),
        token,
        AGENT_RESULT_TOOL,
        arguments,
        run_id,
        task_id,
        task_cancel,
    )
    .await;
}

/// 执行单个脚本工具任务并回填结果（`WorkflowToolResult`，`_meta` 携带消费者令牌）。
///
/// 取消令牌只作为 canonical 调用的**准入前**放弃信号（随 `WorkflowToolCall` 传入）：
/// 已 dispatch 的 MCP 调用不因 run kill 被强行中断（既有不变量）；调用结束后仍按
/// 单次终态提交回填（任务表已取消时幂等返回首次终态）。
#[allow(clippy::too_many_arguments)]
async fn invoke_tool_and_backfill(
    pool: Arc<dyn McpPoolPort>,
    executor: Arc<dyn AgentExecutor>,
    invoker: Arc<dyn WorkflowToolInvoker>,
    token: String,
    run_id: String,
    task_id: String,
    payload: Option<(String, Map<String, Value>)>,
    task_cancel: CancellationToken,
) {
    invoke_tool_and_backfill_with(
        pool,
        executor,
        invoker,
        token,
        run_id,
        task_id,
        payload,
        task_cancel,
        |outcome| serde_json::to_value(outcome).map_err(|error| error.to_string()),
    )
    .await;
}

/// 与 [`invoke_tool_and_backfill`] 相同，但注入结果序列化器（测试可模拟不可序列化结果）。
#[allow(clippy::too_many_arguments)]
async fn invoke_tool_and_backfill_with<F>(
    pool: Arc<dyn McpPoolPort>,
    executor: Arc<dyn AgentExecutor>,
    invoker: Arc<dyn WorkflowToolInvoker>,
    token: String,
    run_id: String,
    task_id: String,
    payload: Option<(String, Map<String, Value>)>,
    task_cancel: CancellationToken,
    serialize: F,
) where
    F: FnOnce(&WorkflowToolOutcome) -> Result<Value, String>,
{
    let _forget_run = ForgetRunGuard::new(Arc::clone(&executor), &run_id);
    let (outcome, tool_name) = match payload {
        Some((tool_name, arguments)) => {
            let call = WorkflowToolCall {
                run_id: run_id.clone(),
                task_id: task_id.clone(),
                // 同一 namespace 的调用序号由本进程单调签发（不参与安全裁决）。
                seq: WORKFLOW_TOOL_SEQ.fetch_add(1, Ordering::Relaxed),
                tool_name: tool_name.clone(),
                arguments,
                cancel: task_cancel.clone(),
            };
            (invoker.invoke_tool(call).await, tool_name)
        }
        None => {
            warn!(
                target: "workflow.consumer",
                run_id = %run_id,
                task_id = %task_id,
                "tool task has no tool payload; backfilling explicit failed terminal"
            );
            (
                WorkflowToolOutcome::error(
                    WorkflowToolErrorCode::InvalidArguments,
                    "<unknown>",
                    "tool task has no tool payload",
                ),
                "<unknown>".to_string(),
            )
        }
    };
    backfill_tool_outcome(
        &pool,
        token,
        &run_id,
        &task_id,
        &outcome,
        &tool_name,
        &task_cancel,
        serialize,
    )
    .await;
}

/// 序列化并回填 tool 结果；序列化失败时收敛为明确的失败终态而不是留白。
#[allow(clippy::too_many_arguments)]
async fn backfill_tool_outcome<F>(
    pool: &Arc<dyn McpPoolPort>,
    token: String,
    run_id: &str,
    task_id: &str,
    outcome: &WorkflowToolOutcome,
    tool_name: &str,
    task_cancel: &CancellationToken,
    serialize: F,
) where
    F: FnOnce(&WorkflowToolOutcome) -> Result<Value, String>,
{
    let outcome_value = match serialize(outcome) {
        Ok(value) => value,
        Err(error) => {
            warn!(
                target: "workflow.consumer",
                run_id = %run_id,
                task_id = %task_id,
                tool = tool_name,
                error = %error,
                "workflow tool outcome is not serializable; backfilling explicit failed terminal"
            );
            let fallback = WorkflowToolOutcome::error(
                WorkflowToolErrorCode::ToolError,
                tool_name,
                format!("workflow tool outcome could not be serialized: {error}"),
            );
            match serde_json::to_value(&fallback) {
                Ok(value) => value,
                Err(fallback_error) => {
                    warn!(
                        target: "workflow.consumer",
                        run_id = %run_id,
                        task_id = %task_id,
                        tool = tool_name,
                        error = %fallback_error,
                        "workflow tool failed terminal fallback is not serializable; \
                         releasing task without backfill"
                    );
                    return;
                }
            }
        }
    };
    let arguments = json!({ "runId": run_id, "taskId": task_id, "outcome": outcome_value });
    backfill_task(
        Arc::clone(pool),
        token,
        TOOL_RESULT_TOOL,
        arguments,
        run_id,
        task_id,
        task_cancel,
    )
    .await;
}

/// 判断回填投递错误是否为永久拒绝（参数非法、冲突终态、权限/关闭、服务端不变量
/// 等稳定错误码/类别）。未知错误按瞬时故障处理，优先保留结果继续重投。
///
/// 宿主消费面把 MCP 协议错误折叠为字符串，这里按 JSON-RPC 错误码、rmcp 类别名与
/// 服务端稳定错误文本分类；工具级待提交重试（`terminal commit pending`）保持瞬时。
fn is_permanent_backfill_rejection(error: &str) -> bool {
    let lowered = error.to_ascii_lowercase();
    const STABLE_CODES: &[&str] = &[
        "-32600", // invalid request
        "-32601", // method not found
        "-32602", // invalid params
        "-32603", // internal error
        "-32700", // parse error
        "invalid_params",
        "invalid_request",
        "internal_error",
        "parse_error",
        "method_not_found",
    ];
    const STABLE_MESSAGES: &[&str] = &[
        "invalid request",
        "invalid params",
        "invalid argument",
        "missing argument",
        "missing 'result' argument",
        "invalid 'result' argument",
        "missing 'outcome' argument",
        "invalid 'outcome' argument",
        "missing 'runid'",
        "missing 'taskid'",
        "invalid 'runid'",
        "invalid 'taskid'",
        "request metadata",
        "workflow consumer is not bound",
        "invalid workflow consumer token",
        "results are only accepted from the consumer",
        "not 'executing'",
        "not executing",
        "non-terminal state",
        "terminal state",
        "already terminal",
        "already settled",
        "terminal conflict",
        "state conflict",
        "refused to settle",
        "unknown workflow task",
        "unknown workflow tool",
        "unknown consumer command",
        "claimid must be nonempty",
        "workflow instance is closed",
        "permission",
        "denied",
        "unauthorized",
        "forbidden",
        "not allowed",
        "not permitted",
        "unsupported",
    ];
    STABLE_CODES
        .iter()
        .chain(STABLE_MESSAGES.iter())
        .any(|pattern| lowered.contains(pattern))
}

/// 可重试回填一次任务终态（先提交任务表由实例完成；本函数只负责投递与退避）。
///
/// 瞬时故障（通道/超时等）保留已计算的 outcome 并持续重投（退避有上界），直到
/// 服务器接受或任务被取消：重投不会重新执行工具，也不会改变 outcome。稳定永久
/// 拒绝记录错误日志后停止重试，由任务离场释放本地 running 与 claim；任务在结果
/// 被接受前保持 executing，run 终止路径仍会取消并结算未回填任务。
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
                Err(error) if is_permanent_backfill_rejection(&error) => {
                    error!(
                        target: "workflow.consumer",
                        run_id = %run_id_ref,
                        task_id = %task_id_ref,
                        backfill_tool = backfill_tool_ref,
                        attempt,
                        error = %error,
                        "workflow task result permanently rejected; stopping retries and \
                         releasing the task"
                    );
                    // 永久拒绝无法通过重投修复：返回 Ok 让 until_cancelled 停止，
                    // 不更改已计算 outcome，也不触发重新执行。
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

#[cfg(test)]
#[path = "workflow_consumer_resilience_test.rs"]
mod resilience_tests;

#[cfg(test)]
#[path = "workflow_consumer_delivery_test.rs"]
mod delivery_tests;

#[cfg(test)]
#[path = "workflow_consumer_forget_test.rs"]
mod forget_tests;
