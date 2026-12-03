//! Workflow runtime.

use super::{
    broadcast, fmt, params, AgentExecutor, AgentRunParams, AgentRunResult, AgentTaskPublish,
    AgentTaskSink, Arc, AtomicBool, CloseGate, Debug, Duration, Formatter, HashMap, Instant,
    Ordering, ProgressEvent, ProgressExpirySweeper, PublishOutcome, RunLimitBreach, RunProgress,
    RuntimeProgressObserver, RwLock, SettleAdmission, SettleOutcome, TaskManager,
    UnboundedReceiver, WorkflowInput, WorkflowJournalStore, WorkflowProgressStore,
    WorkflowRunEventLog, WorkflowRunner, WorkflowTaskKind, WorkflowTaskRecord,
    WorkflowTaskRegistry, WorkflowTaskResult, WorkflowTaskState, WorkflowTaskTable,
};
use crate::protocol::{WorkflowToolErrorCode, WorkflowToolOutcome};

/// run 事件日志容量（保留边界随淘汰前进）。
pub(super) const RUN_EVENT_LOG_CAPACITY: usize = 1024;

/// 订阅广播容量（唤醒信号；滞后接收方经 read 补读，不做回压）。
pub(super) const UPDATE_CHANNEL_CAPACITY: usize = 64;

/// run 预算条目的启动保护窗口：窗口内即使 progress 快照尚未出现也不回收。
pub(super) const BUDGET_GRACE: Duration = Duration::from_secs(60);

/// 消费者绑定令牌的调用元数据键（`WorkflowAgentResult` 回填的调用授权，design §4.2）。
///
/// 令牌由宿主消费者经 [`WorkflowRuntime::bind_consumer_token`] 取得（进程内共享），
/// 随宿主调用的 `_meta` 透传；模型面拿不到该值。
pub const WORKFLOW_CONSUMER_META_KEY: &str = "peri/workflowConsumer";

/// 资源更新信号：订阅唤醒用，正文一律经 `resources/read` 补读（design §4.3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowResourceUpdate {
    /// `workflow://runs` 索引变化。
    RunsIndex,
    /// 单 run 快照变化（`workflow://runs/{runId}`）。
    Run { run_id: String },
    /// run 事件日志追加（`workflow://runs/{runId}/events`）。
    RunEvents { run_id: String },
    /// run 任务事件追加（`workflow://runs/{runId}/tasks`）。
    RunTasks { run_id: String },
    /// session 级任务事件追加（`workflow://tasks`）。
    Tasks,
}

/// 启动结果：run_id + 名称（工具 / ACP / 日志共用同一文案）。
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct WorkflowStartOutcome {
    pub run_id: String,
    pub workflow_name: String,
    pub(super) observation: crate::registry::WorkflowRunTicket,
}

impl WorkflowStartOutcome {
    /// The producer-held receipt survives an ACK that arrives during the fast
    /// completion path, before the MCP tool begins waiting for observation.
    pub async fn wait_for_observation(&self) {
        self.observation.wait_for_observation().await;
    }

    /// 启动成功文案（稳定格式；MCP `Workflow` 工具与旧 `WorkflowTool` 共用）。
    ///
    /// 与完成提醒同口径说明长文本外置（`${label}` 是引用、内容在 `outputs/`）：
    /// 启动期先说清，完成提醒才不会被读成「脚本未求值」。
    #[must_use]
    pub fn message(&self) -> String {
        format!(
            "Workflow '{workflow_name}' started.\n\
             run_id: {run_id}\n\
             \n\
             The workflow is running in the background.\n\
             You will be notified when it completes with a result summary.\n\
             Results will be saved to .claude/workflow-runs/{run_id}/state.json\n\
             Long strings in the result (over {threshold} bytes, including a top-level string or \
             array items) are externalized: a \
             `${{label}}` token in state.json is that value's path, and its text lives in \
             `outputs/` in that directory under the same label with a `.txt` suffix.",
            workflow_name = self.workflow_name,
            run_id = self.run_id,
            threshold = peri_acp_types::workflow::LONGTEXT_EXTRACT_THRESHOLD_BYTES,
        )
    }
}

/// 单 run 的执行权威预算（design §5.2 第 5 条：maxConcurrency / limits 同一权威）。
///
/// 宿主消费者与 wire 准入（`agent/task`）都从这里取值，**不另立计数**：容量判定
/// 只叠加任务表的执行中记录（任务表是运行期状态的单一真相）。
#[derive(Debug, Clone, Copy)]
pub struct RunExecutionBudget {
    /// run 并发上界（`maxConcurrency`）：达到上限的任务留在 `published` 排队。
    pub max_concurrency: u32,
    pub max_agents: Option<u64>,
    pub max_tool_calls: Option<u64>,
}

pub(super) struct BudgetEntry {
    pub(super) budget: RunExecutionBudget,
    pub(super) recorded_at: Instant,
}

/// per-run 预算表：run 启动时登记，随 run 结束（progress 快照过期）惰性回收。
pub(super) struct RunBudgets {
    pub(super) inner: RwLock<HashMap<String, BudgetEntry>>,
}

impl RunBudgets {
    pub(super) fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    pub(super) fn get(&self, run_id: &str) -> Option<RunExecutionBudget> {
        self.inner.read().get(run_id).map(|entry| entry.budget)
    }

    pub(super) fn forget(&self, run_id: &str) {
        self.inner.write().remove(run_id);
    }
}

/// `agent/task` 发布面实现：关闭判定归任务表，maxAgents 准入与消费容量同源（预算表）。
pub(super) struct RuntimeAgentTaskSink {
    pub(super) tasks: Arc<WorkflowTaskTable>,
    pub(super) budgets: Arc<RunBudgets>,
}

impl AgentTaskSink for RuntimeAgentTaskSink {
    fn publish_agent_task(&self, task_id: String, params: AgentRunParams) -> AgentTaskPublish {
        let run_id = params.run_id.clone();
        // 重复发布幂等：已登记的任务直接接受，不重复计入 maxAgents。
        if self.tasks.get(&run_id, &task_id).is_none() {
            if let Some(Some(maximum)) = self.budgets.get(&run_id).map(|budget| budget.max_agents) {
                // `active_count_for_run` 只计 agent 任务：tool 调用不是 agent 槽位。
                let active = self.tasks.active_count_for_run(&run_id) as u64;
                if active >= maximum {
                    return AgentTaskPublish::LimitBreach(RunLimitBreach::new(
                        peri_acp_types::workflow::LimitScope::Agents,
                        Some(maximum),
                        Some(active),
                        format!("workflow exceeded maxAgents ({maximum})"),
                    ));
                }
            }
        }
        match self.tasks.publish(task_id, params) {
            PublishOutcome::Published(_) | PublishOutcome::AlreadyKnown(_) => {
                AgentTaskPublish::Accepted
            }
            PublishOutcome::Closed => AgentTaskPublish::Closed,
        }
    }

    /// tool 任务发布：与 agent 任务同表，但不做 `maxAgents` / 并发准入。
    fn publish_tool_task(
        &self,
        task_id: String,
        run_id: String,
        tool_name: String,
        arguments: serde_json::Map<String, serde_json::Value>,
        tool_seq: u64,
        agent_seq: u64,
    ) -> crate::runner::ToolTaskPublish {
        match self
            .tasks
            .publish_tool(task_id, &run_id, tool_name, arguments, tool_seq, agent_seq)
        {
            PublishOutcome::Published(_) | PublishOutcome::AlreadyKnown(_) => {
                crate::runner::ToolTaskPublish::Accepted
            }
            PublishOutcome::Closed => crate::runner::ToolTaskPublish::Closed,
        }
    }

    fn executing_tool_tasks(&self, run_id: &str) -> usize {
        self.tasks.executing_tool_count_for_run(run_id)
    }

    fn unknown_tool_side_effects(&self, run_id: &str) -> bool {
        self.tasks.run_unknown_side_effects(run_id)
    }

    fn mark_unknown_tool_side_effect(&self, run_id: &str) {
        self.tasks.mark_unknown_tool_side_effect(run_id);
    }
}

/// 取消路径的投递编码（design §5.3：`cancelled` 对齐 `Dead { reason }` 语义，
/// Node 侧按引擎约定抛 `WorkflowAbortedError`）。
pub(super) fn cancelled_delivery_result(record: &WorkflowTaskRecord) -> AgentRunResult {
    AgentRunResult::Dead {
        scope_close_incomplete: false,
        reason: Some("killed".into()),
        detail: record
            .reason
            .clone()
            .or_else(|| Some("workflow task cancelled".into())),
        duration_ms: None,
        token_count: None,
    }
}

/// tool 任务的取消 / 无回填终态编码：Node 侧拒绝待决 promise（`cancelled` 可 catch）。
pub(super) fn cancelled_tool_outcome(record: &WorkflowTaskRecord) -> WorkflowToolOutcome {
    let tool = record
        .params
        .tool_call()
        .map_or("<unknown>", |(tool_name, _)| tool_name);
    WorkflowToolOutcome::error(
        WorkflowToolErrorCode::Cancelled,
        tool,
        record
            .reason
            .clone()
            .unwrap_or_else(|| "workflow tool task cancelled".into()),
    )
}

/// 把 tool 终态追加进 `tools.jsonl`（单一写入点；失败只记录，仍照常投递）。
///
/// 调用方已按 `(runId, taskId)` 去重；这里只负责编码与写入。写入失败不改变 run
/// 语义：Node 等待方仍会收到结果，下一次 resume 只是无法复用这条前缀。
fn append_tool_journal_entry(
    journal_store: &WorkflowJournalStore,
    record: &WorkflowTaskRecord,
    outcome: &WorkflowToolOutcome,
) {
    let Some((tool_name, arguments)) = record.params.tool_call() else {
        tracing::error!(
            target: "workflow",
            run_id = %record.run_id,
            task_id = %record.task_id,
            "tools.jsonl append skipped: tool task has no tool payload",
        );
        return;
    };
    let Some((tool_seq, agent_seq)) = record.params.tool_sequence() else {
        return;
    };
    let entry = crate::protocol::ToolJournalEntry {
        tool_seq,
        agent_seq,
        task_id: record.task_id.clone(),
        tool_name: tool_name.to_string(),
        arguments: arguments.clone(),
        outcome: outcome.clone(),
    };
    if let Err(error) = journal_store.append_tool(&record.run_id, &entry) {
        tracing::error!(
            target: "workflow",
            run_id = %record.run_id,
            task_id = %record.task_id,
            error = %error,
            "tools.jsonl append failed; tool result is still delivered",
        );
    }
}

/// tool 终态映射：成功 ⇒ `completed`；准入前取消 ⇒ `cancelled`；其余失败 ⇒ `failed`
/// （任务状态是观测投影，Node 收到的是原始 `WorkflowToolOutcome`）。
fn tool_task_terminal_state(outcome: &WorkflowToolOutcome) -> (WorkflowTaskState, Option<String>) {
    match outcome {
        WorkflowToolOutcome::Ok { .. } => (WorkflowTaskState::Completed, None),
        WorkflowToolOutcome::Error { code, message, .. } => {
            let state = if *code == WorkflowToolErrorCode::Cancelled {
                WorkflowTaskState::Cancelled
            } else {
                WorkflowTaskState::Failed
            };
            (state, Some(message.clone()))
        }
    }
}

/// 编排领域控制接口：整合 runner / registry / progress / journal / 任务表 /
/// 事件日志 / 订阅广播。
pub struct WorkflowRuntime {
    pub(super) runner: Arc<WorkflowRunner>,
    pub(super) registry: Arc<WorkflowTaskRegistry>,
    pub(super) progress_store: Arc<WorkflowProgressStore>,
    pub(super) journal_store: Arc<WorkflowJournalStore>,
    pub(super) bg_registry: RwLock<Option<Arc<dyn TaskManager>>>,
    pub(super) tasks: Arc<WorkflowTaskTable>,
    pub(super) run_events: Arc<WorkflowRunEventLog>,
    pub(super) updates: broadcast::Sender<WorkflowResourceUpdate>,
    /// 消费者绑定令牌（`WorkflowAgentResult` 的调用授权；装配期一次绑定）。
    pub(super) consumer_token: RwLock<Option<String>>,
    /// 消费者就绪位（MCP 面就绪屏障；旧链不经它判定）。
    pub(super) consumer_ready: AtomicBool,
    /// 关闭门（关闭顺序第 ① 步：停止接受新 run 与新任务发布；任务表共享同一实例）。
    pub(super) gate: Arc<CloseGate>,
    /// 终态 run 的到期清扫（实例级可取消唤醒；关闭即撤销）。
    pub(super) expiry: Arc<ProgressExpirySweeper>,
    /// per-run 执行权威预算（maxConcurrency / limits；见 [`RunExecutionBudget`]）。
    pub(super) budgets: Arc<RunBudgets>,
}

impl WorkflowRuntime {
    /// 创建运行时（含完整共享状态）。
    ///
    /// `notification_tx`：workflow 完成通知通道（ReAct 转发经旧链消费）。
    /// `progress_rx`：workflow 内部 agent 执行产生的进度事件（经 runner 转发）。
    #[must_use]
    pub fn new(
        agent_executor: Arc<dyn AgentExecutor>,
        cwd: &str,
        notification_tx: broadcast::Sender<WorkflowTaskResult>,
        progress_rx: Option<UnboundedReceiver<ProgressEvent>>,
    ) -> Self {
        let runner = Arc::new(WorkflowRunner::new(agent_executor, cwd, progress_rx));
        let registry = Arc::new(WorkflowTaskRegistry::new(notification_tx));
        let progress_store = Arc::new(WorkflowProgressStore::new());
        let journal_store = Arc::new(WorkflowJournalStore::new(cwd));
        let (updates, _) = broadcast::channel(UPDATE_CHANNEL_CAPACITY);
        let run_events = Arc::new(WorkflowRunEventLog::new(RUN_EVENT_LOG_CAPACITY));
        let gate = Arc::new(CloseGate::new());
        let tasks = Arc::new(WorkflowTaskTable::new(updates.clone(), Arc::clone(&gate)));
        let expiry = Arc::new(ProgressExpirySweeper::new(Arc::downgrade(&progress_store)));
        progress_store.set_observer(Arc::new(RuntimeProgressObserver::new(
            Arc::clone(&run_events),
            updates.clone(),
            Arc::clone(&tasks),
            Arc::clone(&expiry),
        )));
        let budgets = Arc::new(RunBudgets::new());
        // P6 wire 面注入：`agent/task` 发布（关闭 / maxAgents 准入）与终态投递
        // （`agent/result`）。sink 持 Weak<WorkflowRunner>，不构成所有权环。
        runner.bind_agent_task_sink(Arc::new(RuntimeAgentTaskSink {
            tasks: Arc::clone(&tasks),
            budgets: Arc::clone(&budgets),
        }));
        let delivery_runner = Arc::downgrade(&runner);
        let tool_journal = Arc::clone(&journal_store);
        tasks.set_terminal_handler(Arc::new(move |record, first_commit| {
            match record.kind() {
                WorkflowTaskKind::Agent => {
                    let Some(runner) = delivery_runner.upgrade() else {
                        return;
                    };
                    let result = record
                        .result
                        .clone()
                        .unwrap_or_else(|| cancelled_delivery_result(record));
                    // The task table has already fenced this run atomically. Record the
                    // committed failure before the engine can react to its notification.
                    if let Some(detail) = result.unsettled_scope_error() {
                        runner.note_run_failure(&record.run_id, detail);
                    }
                    // 限额记账与投递同点（任务终态先提交后投递）：计数只影响 run 终态投影，
                    // 不改变已提交结果（design §5.2 第 5 条 limits 计费）；重复回投按 taskId 去重。
                    runner.note_task_execution(
                        &record.run_id,
                        &record.task_id,
                        record.agent_id.unwrap_or_default(),
                        &result,
                    );
                    runner.deliver_agent_result(&record.run_id, &record.task_id, &result);
                }
                // tool 任务：不写限额 / token 计数。顺序固定为「取 effective outcome →
                // 追加 tools.jsonl → 投递脚本工具结果（先提交后投递）」。
                // 取消 / 无回填的终态以 `cancelled` 收口 Node 等待方。
                WorkflowTaskKind::Tool => {
                    let outcome = record
                        .tool_outcome
                        .clone()
                        .unwrap_or_else(|| cancelled_tool_outcome(record));
                    // A duplicate settlement redelivers the original result. Only the
                    // first terminal transition writes the append-only journal.
                    if first_commit {
                        append_tool_journal_entry(&tool_journal, record, &outcome);
                    }
                    let Some(runner) = delivery_runner.upgrade() else {
                        return;
                    };
                    runner.deliver_tool_result(&record.run_id, &record.task_id, &outcome);
                }
            }
        }));
        Self {
            runner,
            registry,
            progress_store,
            journal_store,
            bg_registry: RwLock::new(None),
            tasks,
            run_events,
            updates,
            consumer_token: RwLock::new(None),
            consumer_ready: AtomicBool::new(false),
            gate,
            expiry,
            budgets,
        }
    }

    #[must_use]
    pub fn runner(&self) -> &Arc<WorkflowRunner> {
        &self.runner
    }

    #[must_use]
    pub fn registry(&self) -> &Arc<WorkflowTaskRegistry> {
        &self.registry
    }

    #[must_use]
    pub fn progress_store(&self) -> &Arc<WorkflowProgressStore> {
        &self.progress_store
    }

    #[must_use]
    pub fn journal_store(&self) -> &Arc<WorkflowJournalStore> {
        &self.journal_store
    }

    #[must_use]
    pub fn tasks(&self) -> &Arc<WorkflowTaskTable> {
        &self.tasks
    }

    /// run 的执行容量（`maxConcurrency`）；未知 run 返回 `None`。
    ///
    /// 消费者据此排队：达到容量的任务留在 `published`，不进入 `executing`
    /// （design §5.2 第 5 条——容量与 limits 同一执行权威，不另立计数）。
    pub fn run_capacity(&self, run_id: &str) -> Option<u32> {
        self.budgets
            .get(run_id)
            .map(|budget| budget.max_concurrency)
    }

    /// 回填 agent 任务终态（`WorkflowAgentResult` 工具的领域入口）。
    ///
    /// 与任务表裸 `settle` 的唯一区别：`Ok` 结果缺 `phase` 时从 progress store 补注
    /// （engine 的 phase() 上下文只经 progress 事件传递、不进入 `AgentRunParams.phase`；
    /// 旧链在分派路径补注，P6 移到领域入口），其余单次终态提交语义不变。
    /// 返回 CAS 结果供需要确认提交的调用方检查；尽力清理可忽略已结束或已移除的任务。
    pub fn settle_agent_task(
        &self,
        run_id: &str,
        task_id: &str,
        state: WorkflowTaskState,
        result: Option<AgentRunResult>,
        reason: Option<String>,
    ) -> SettleOutcome {
        let result = result.map(|mut result| {
            if let AgentRunResult::Ok { phase, .. } = &mut result {
                if phase.is_none() {
                    if let Some(record) = self.tasks.get(run_id, task_id) {
                        if let Some(agent_id) = record.agent_id {
                            *phase = self.progress_store.agent_phase(run_id, agent_id);
                        }
                    }
                }
            }
            result
        });
        self.tasks.settle(
            run_id,
            task_id,
            SettleAdmission::ExecutingOnly,
            state,
            result,
            reason,
        )
    }

    /// 回填 tool 任务终态（`WorkflowToolResult` 工具的领域入口）。
    ///
    /// 与 agent 回填共用同一 CAS 与投递路径（`ExecutingOnly`：只接受已被唯一 claim
    /// 的任务；重复回填幂等返回首次终态）。`outcome_unknown` / `task_accepted` 同时
    /// 标记 run 的 `unknownSideEffects`——这是观测事实，不升级为 run 失败。
    pub fn complete_tool_call(
        &self,
        run_id: &str,
        task_id: &str,
        outcome: WorkflowToolOutcome,
    ) -> SettleOutcome {
        if outcome.marks_unknown_side_effects() {
            self.runner.note_unknown_tool_side_effect(run_id);
        }
        let (state, reason) = tool_task_terminal_state(&outcome);
        self.tasks.settle_tool(
            run_id,
            task_id,
            SettleAdmission::ExecutingOnly,
            state,
            Some(outcome),
            reason,
        )
    }

    /// 登记 run 的执行权威预算；顺带惰性回收已结束 run 的条目。
    pub(super) fn record_run_budget(&self, run_id: &str, input: &WorkflowInput) {
        let mut budgets = self.budgets.inner.write();
        budgets.retain(|id, entry| {
            // 启动窗口内（快照可能尚未出现）不得误删；窗口外以 progress 快照存续为准。
            entry.recorded_at.elapsed() < BUDGET_GRACE
                || self.progress_store.run_snapshot(id).is_some()
        });
        budgets.insert(
            run_id.to_string(),
            BudgetEntry {
                budget: RunExecutionBudget {
                    max_concurrency: input.max_concurrency,
                    max_agents: input.limits.max_agents,
                    max_tool_calls: input.limits.max_tool_calls,
                },
                recorded_at: Instant::now(),
            },
        );
    }

    #[must_use]
    pub fn run_events(&self) -> &Arc<WorkflowRunEventLog> {
        &self.run_events
    }

    /// 订阅资源更新（唤醒信号；每订阅者一个 Receiver）。
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<WorkflowResourceUpdate> {
        self.updates.subscribe()
    }

    /// 设置统一后台任务注册表（构造后链式调用）。
    #[must_use]
    pub fn with_bg_registry(self, bg_registry: Arc<dyn TaskManager>) -> Self {
        self.set_bg_registry(bg_registry);
        self
    }

    /// 延迟注入 bg_registry：已绑定不同实例时拒绝更换并记录（既有语义）。
    pub fn set_bg_registry(&self, bg_registry: Arc<dyn TaskManager>) {
        let mut current = self.bg_registry.write();
        if let Some(bound) = current.as_ref() {
            if !Arc::ptr_eq(bound, &bg_registry) {
                tracing::error!("Workflow execution manager cannot be replaced");
            }
            return;
        }
        if let Err(error) = self.runner.bind_execution_manager(Arc::clone(&bg_registry)) {
            tracing::error!(%error, "Workflow execution manager binding failed");
            return;
        }
        *current = Some(bg_registry);
    }

    /// 已绑定的执行管理器（`None` = 尚未绑定；绑定后不可替换，见 [`Self::set_bg_registry`]）。
    pub fn bg_registry(&self) -> Option<Arc<dyn TaskManager>> {
        self.bg_registry.read().clone()
    }

    /// 消费者就绪位（MCP 面屏障：就绪前 `Workflow` 工具拒绝新启动）。
    pub fn set_consumer_ready(&self, ready: bool) {
        self.consumer_ready.store(ready, Ordering::SeqCst);
    }

    #[must_use]
    pub fn consumer_ready(&self) -> bool {
        self.consumer_ready.load(Ordering::SeqCst)
    }

    /// 绑定消费者并返回调用令牌（幂等：已绑定则返回同一令牌）。
    ///
    /// 宿主消费者在装配期调用一次；`WorkflowAgentResult` 只接受携带该令牌的调用
    /// （design §4.2 调用授权：不信任调用方参数声明的身份）。
    #[must_use]
    pub fn bind_consumer_token(&self) -> String {
        let mut token = self.consumer_token.write();
        if let Some(existing) = token.as_ref() {
            return existing.clone();
        }
        let issued = uuid::Uuid::new_v4().to_string();
        *token = Some(issued.clone());
        issued
    }

    /// 校验调用方携带的消费者令牌。
    #[must_use]
    pub fn verify_consumer_token(&self, candidate: &str) -> bool {
        self.consumer_token
            .read()
            .as_ref()
            .is_some_and(|token| !candidate.is_empty() && token == candidate)
    }

    /// 消费者是否已绑定（未绑定时 `WorkflowAgentResult` 一律拒绝）。
    #[must_use]
    pub fn consumer_bound(&self) -> bool {
        self.consumer_token.read().is_some()
    }

    /// 标记关闭（关闭顺序第 ① 步：停止接受新 run 与新任务发布）。
    ///
    /// 返回后：不再放行新的 run 准入，run 注册与任务发布要么整体发生在关闭前，
    /// 要么被拒绝（在途准入持票期间本调用阻塞；`settle` / 取消不经此门）。
    /// 同时撤销终态到期清扫的唤醒：实例存活期结束后不再需要按窗口释放快照。
    pub fn mark_closed(&self) {
        self.gate.mark_closed();
        self.expiry.shutdown();
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.gate.is_closed()
    }

    /// 解析工具入参并启动（`Workflow` 工具的领域入口）。
    ///
    /// 单一权威：参数校验 / scriptPath / GitBaseline / resume 校验都在
    /// [`params::parse_start_input`]，旧 `WorkflowTool` 与 MCP 工具共用。
    ///
    /// # Errors
    ///
    /// Rejects invalid script arguments, unsafe script paths, and failed preflight checks. Run admission errors are the same as [`Self::start_prepared_run`].
    pub async fn start_run(
        &self,
        input: serde_json::Value,
    ) -> Result<WorkflowStartOutcome, String> {
        let wf_input = params::parse_start_input(&input, self.runner.cwd())?;
        self.start_prepared_run(wf_input).await
    }

    /// 启动一个已准备好的 run（session 准入 + 自有完成提交）。
    ///
    /// 返回的 run_id 在调用方停止等待后仍然稳定（完成提交由注册的执行持有）。
    ///
    /// # Errors
    ///
    /// Rejects admission after the instance closes or when the owning task manager cannot accept a workflow. Preparation and persistence failures retain their diagnostic text.
    pub async fn start_prepared_run(
        &self,
        wf_input: WorkflowInput,
    ) -> Result<WorkflowStartOutcome, String> {
        // 关闭检查、执行准入与 run 注册在同一临界区（关闭门票据）：`mark_closed`
        // 等待在途准入结束，关闭返回后不再放行新 run（对抗审查 F6）；两个入口共用。
        let Some(ticket) = self.gate.admit() else {
            return Err("workflow instance is closed and no longer accepts new runs".into());
        };
        let owner = crate::completion::ExecutionOwner::admit(self.bg_registry.read().as_deref())?;
        let run_id = uuid::Uuid::now_v7().to_string();
        let workflow_name = wf_input.workflow_name.clone();
        let (kill_tx, kill_rx) = tokio::sync::oneshot::channel::<()>();
        let started_at = peri_time::monotonic_now();
        let started_at_wall = peri_time::now_utc_rfc3339();
        let summary = format!(
            "{}: {}",
            workflow_name,
            wf_input.script.chars().take(80).collect::<String>()
        );

        // 先原子占用 registry 并发槽，再 spawn，避免并发失败产生孤儿 run。
        let script_preview: String = wf_input.script.chars().take(100).collect();
        let run_ticket = self
            .registry
            .reserve(crate::registry::WorkflowRun {
                run_id: run_id.clone(),
                workflow_name: workflow_name.clone(),
                script_preview,
                status: crate::registry::WorkflowRunStatus::Running,
                started_at,
                child_handle: None,
                kill_tx: Some(kill_tx),
            })
            .map_err(|error| format!("Workflow concurrency limit: {error}"))?;
        // run 注册完成：准入临界区结束（票据在首个 await 前释放）。
        drop(ticket);
        // 执行权威预算先于 Node 进程登记：消费者的容量判定与 wire 准入（maxAgents）
        // 都依赖它（design §5.2 第 5 条）。
        self.record_run_budget(&run_id, &wf_input);

        // 注册到统一后台任务注册表（取消转发到 WorkflowTaskRegistry::kill 与任务表取消，
        // 与 `kill_run` 同一条路径：不留下「run 已杀、任务仍活」的悬挂）。
        let bg = self.bg_registry.read().clone();
        let registration = if let Some(ref bg) = bg {
            let kill_registry = Arc::clone(&self.registry);
            let kill_tasks = Arc::clone(&self.tasks);
            let kill_run_id = run_id.clone();
            let ticket = match bg.register(peri_acp_types::tasks::BgTaskRegistration {
                task_id: run_id.clone(),
                kind: peri_acp_types::tasks::BgTaskKind::Workflow,
                summary: summary.clone(),
                pid: None,
                kill: Some(Box::new(move || {
                    let _ = kill_tasks.cancel_run(&kill_run_id, Some("workflow run killed".into()));
                    let _ = kill_registry.kill(&kill_run_id);
                })),
            }) {
                Ok(ticket) => ticket,
                Err(e) => {
                    self.registry.discard_unstarted(&run_ticket);
                    self.budgets.forget(&run_id);
                    return Err(format!("Workflow background admission failed: {e}"));
                }
            };
            Some((Arc::clone(bg), ticket))
        } else {
            None
        };
        // Preserve the exact source identity while it is still active. The
        // completion outbox must not depend on a future bounded display read.
        let task_record = if let Some((bg, ticket)) = &registration {
            let Some(record) = bg
                .snapshot()
                .tasks
                .into_iter()
                .find(|task| task.task_id == run_id)
            else {
                bg.confirm_external_execution_stopped(ticket);
                let _ = bg.cancel(&run_id);
                self.registry.discard_unstarted(&run_ticket);
                self.budgets.forget(&run_id);
                return Err("Workflow registration has no source task record".into());
            };
            record
        } else {
            peri_acp_types::tasks::TaskRecord {
                task_id: run_id.clone(),
                kind: peri_acp_types::tasks::BgTaskKind::Workflow,
                summary,
                started_at: started_at_wall,
                status: "running".into(),
                duration_ms: 0,
                output_preview: None,
                initiator_session_id: None,
                child_thread_id: None,
                external_owner: None,
            }
        };

        let completion = crate::completion::RunCompletion {
            registry: Arc::downgrade(&self.registry),
            progress: Arc::clone(&self.progress_store),
            journal: Arc::clone(&self.journal_store),
            run_id: run_id.clone(),
            name: workflow_name.clone(),
            started_at,
        };
        let (child_handle, mut fast_rx) = match completion.spawn(
            Arc::clone(&self.runner),
            wf_input,
            kill_rx,
            registration.clone(),
            owner,
            (run_ticket.clone(), task_record),
        ) {
            Ok(started) => started,
            Err(error) => {
                self.registry.discard_unstarted(&run_ticket);
                self.budgets.forget(&run_id);
                if let Some((bg, ticket)) = &registration {
                    bg.confirm_external_execution_stopped(ticket);
                    let _ = bg.cancel(&run_id);
                }
                return Err(error);
            }
        };
        self.registry.attach_child(&run_id, child_handle);

        // run 终态收敛（design §5.3：不存在 detached 执行）：完成提交后取消残留任务
        // （迟到的取消由任务表幂等吸收）、回收执行权威预算，并登记生产者结束。
        // 先于 fast path 启动：快速失败路径同样必须收敛（#468）。
        let tasks_for_completion = Arc::clone(&self.tasks);
        let budgets_for_completion = Arc::clone(&self.budgets);
        let progress_for_completion = Arc::clone(&self.progress_store);
        let run_id_for_completion = run_id.clone();
        let mut completion_for_settlement = fast_rx.clone();
        tokio::spawn(async move {
            if crate::completion::receive_completion(&mut completion_for_settlement)
                .await
                .is_none()
            {
                return;
            }
            let cancelled = tasks_for_completion
                .cancel_run(&run_id_for_completion, Some("workflow run finished".into()));
            if !cancelled.is_empty() {
                tracing::debug!(
                    target: "workflow",
                    run_id = %run_id_for_completion,
                    cancelled = cancelled.len(),
                    "workflow run finished with non-terminal tasks; cancelled",
                );
            }
            budgets_for_completion.forget(&run_id_for_completion);
            // 生产者已结束（runner 返回、completion 投影完成）：run 仍可见时登记标记，
            // 退役后由清理回收水位与取消栅栏；已退役时立即回收（#468）。
            progress_for_completion.note_producer_finished(&run_id_for_completion);
        });

        // The one-second fast path observes the same already-published terminal projection.
        // Dropping this caller cannot cancel the registered execution/completion task.
        if let Ok(Some(completed)) = peri_time::timeout(
            std::time::Duration::from_secs(1),
            crate::completion::receive_completion(&mut fast_rx),
        )
        .await
        {
            if completed.result.status != crate::registry::WorkflowRunStatus::Completed {
                let error_msg = completed
                    .result
                    .error
                    .as_deref()
                    .unwrap_or("workflow failed with no error details");
                let detail = completed
                    .stderr_tail
                    .as_ref()
                    .map(|s| format!("\n\nstderr (last 20 lines):\n{}", s))
                    .unwrap_or_default();
                return Err(format!(
                    "Workflow '{}' failed: {}{}",
                    workflow_name, error_msg, detail
                ));
            }
        }

        let _ = self.updates.send(WorkflowResourceUpdate::RunsIndex);

        Ok(WorkflowStartOutcome {
            run_id,
            workflow_name,
            observation: run_ticket,
        })
    }

    /// 终止 run（任务表取消 + registry kill），返回结算回执。
    ///
    /// 顺序固定：先在任务表内置 kill 栅栏并取消全部未终态任务（含并发到达的发布），
    /// 再向 registry 发 kill——kill 生效前发布的迟到任务命中栅栏，不逃逸出本轮 kill。
    /// `accepted` 仅表示命中了运行中的 run 和/或取消了未终态任务；已完成留档清理
    /// 记为 `already_terminal`，不得把「请求已受理」等同于副作用已全部排空。
    pub fn kill_run(&self, run_id: &str) -> crate::protocol::KillSettlement {
        let cancelled_task_ids = self
            .tasks
            .cancel_run(run_id, Some("workflow run killed".into()));
        let unknown_side_effects = self.tasks.run_unknown_side_effects(run_id);
        let (registry_signaled, already_terminal, not_found) = match self.registry.kill(run_id) {
            Ok(true) => (true, false, false),
            Ok(false) => (false, true, false),
            Err(_) => (false, false, true),
        };
        let accepted = !cancelled_task_ids.is_empty() || registry_signaled;
        let message = if accepted {
            format!("Workflow run '{run_id}' killed.")
        } else if already_terminal {
            format!("Workflow run '{run_id}' already terminal.")
        } else {
            format!("Workflow run '{run_id}' not found.")
        };
        crate::protocol::KillSettlement {
            accepted,
            already_terminal: already_terminal && !accepted,
            not_found: not_found && !accepted,
            cancelled_task_ids,
            registry_signaled,
            unknown_side_effects,
            agent_id: None,
            message,
        }
    }

    /// 终止单个 agent（任务表取消 + 引擎 kill），返回结算回执。
    ///
    /// 与 [`Self::kill_run`] 同一条路径：先置 agent 级 kill 栅栏并取消该 agent 的
    /// 未终态任务，再向引擎发 kill（design §5.3「单 agent kill 与 run kill 走同一
    /// 任务表与取消句柄路径」）。
    ///
    /// Agent kill 不触碰 registry kill 信道，故 `registry_signaled` 恒为 false。
    /// `not_found` 仅表示 run 本身未知；活跃 run 上的 idle agent 不得标成 notFound。
    #[must_use]
    pub async fn kill_agent(&self, run_id: &str, agent_id: u64) -> crate::protocol::KillSettlement {
        use crate::registry::WorkflowRunStatus;
        use crate::runner::AgentKillOutcome;

        let cancelled_task_ids =
            self.tasks
                .cancel_agent(run_id, agent_id, Some(format!("agent {agent_id} killed")));
        let unknown_side_effects = self.tasks.run_unknown_side_effects(run_id);
        let engine = self.runner.kill_agent(run_id, agent_id).await;
        let accepted =
            !cancelled_task_ids.is_empty() || matches!(engine, AgentKillOutcome::Signaled);
        let registry_status = self
            .registry
            .list_runs()
            .into_iter()
            .find(|(id, _, _)| id == run_id)
            .map(|(_, status, _)| status);

        let (already_terminal, not_found, message) = if accepted {
            (
                false,
                false,
                format!("Agent {agent_id} in workflow run '{run_id}' killed."),
            )
        } else {
            match engine {
                AgentKillOutcome::IdleOnActiveRun | AgentKillOutcome::Signaled => (
                    false,
                    false,
                    format!("No active agent {agent_id} in workflow run '{run_id}'."),
                ),
                AgentKillOutcome::RunNotActive => match registry_status {
                    Some(WorkflowRunStatus::Completed)
                    | Some(WorkflowRunStatus::Failed)
                    | Some(WorkflowRunStatus::Killed) => (
                        true,
                        false,
                        format!(
                            "Workflow run '{run_id}' already terminal; no active agent {agent_id}."
                        ),
                    ),
                    Some(WorkflowRunStatus::Running) => (
                        false,
                        false,
                        format!("No active agent {agent_id} in workflow run '{run_id}'."),
                    ),
                    None => (
                        false,
                        true,
                        format!("Workflow run '{run_id}' not found."),
                    ),
                },
            }
        };

        crate::protocol::KillSettlement {
            accepted,
            already_terminal,
            not_found,
            cancelled_task_ids,
            registry_signaled: false,
            unknown_side_effects,
            agent_id: Some(agent_id),
            message,
        }
    }

    /// 恢复已完成的 workflow（GAP-04）：读 state.json 以 `resume_from` 重启。
    ///
    /// `run_id` 复用同一权威校验（[`params::is_safe_run_id`]）：ACP 入口与
    /// `resumeFromRunId` 参数走同一条规则，拒绝路径分隔符与非 UUID 目录名；
    /// 读取后校验 state 的 run_id 与请求一致（journal 目录按 run_id 命名，
    /// 不一致说明目录被替换或损坏）。
    ///
    /// # Errors
    ///
    /// Rejects invalid run IDs, unreadable or inconsistent saved state, runs that are still active, failed preflight checks, and new-run admission failures.
    pub async fn resume(&self, run_id: &str) -> Result<WorkflowStartOutcome, String> {
        if !params::is_safe_run_id(run_id) {
            return Err(format!(
                "Invalid resumeFromRunId '{}': must be a valid UUID without path traversal characters",
                run_id
            ));
        }
        let state = self
            .journal_store
            .read_state(run_id)
            .map_err(|e| format!("Failed to read workflow state: {e}"))?;
        if state.run_id != run_id {
            return Err(format!(
                "Workflow state mismatch: requested '{run_id}' but state.json belongs to '{}'",
                state.run_id
            ));
        }

        if state.status == "running" || state.status == "active" {
            return Err("Workflow is still running, cannot resume".into());
        }

        let write_intent = state.write_intent.clone();
        // Resume 同样重新采样：历史记录没有持久化 baseline，不能把“未记录”
        // 当作“无变化”；恢复后的观测窗口从 resume 时刻开始。
        let git_observation = crate::journal::GitBaseline::capture_for_intent(
            std::path::Path::new(self.runner.cwd()),
            write_intent.as_ref(),
        )
        .map_err(|error| format!("Workflow resume preflight failed: {error}"))?;
        let wf_input = WorkflowInput {
            script: state.script.clone(),
            args: state.args.clone(),
            max_concurrency: state.max_concurrency,
            budget_total: state.budget_total,
            limits: state.limits.clone(),
            workflow_name: state.workflow_name.clone(),
            resume_from: Some(run_id.to_string()),
            write_intent,
            git_observation,
        };
        self.start_prepared_run(wf_input).await
    }

    /// run 索引快照（`workflow://runs`）。
    #[must_use]
    pub fn runs_snapshot(&self) -> Vec<RunProgress> {
        self.progress_store.list_runs()
    }

    /// run 事件水位（`workflow://runs/{runId}` 的 `eventWatermark`）：该 run 已提交的
    /// 最后一条事件 sequence；无提交时为 `0`。
    ///
    /// 水位单调不减：保留窗口淘汰事件后仍保持已提交值（比对「保留窗口内最新事件」
    /// 会让水位倒退，审查 F4）；可读缺口由 events 资源返回的 `truncatedBefore` 表达。
    #[must_use]
    pub fn event_watermark(&self, run_id: &str) -> u64 {
        self.run_events.committed_watermark(run_id)
    }

    /// 单 run 快照与其**一致**的已提交水位（`workflow://runs/{runId}` 的读取面）。
    ///
    /// 不变量：提交路径恒为「reducer 提交 → 事件追加 → 水位前进」（`progress::commit`
    /// 的串行提交器），因此**先取水位、后取快照**时，快照必包含水位内的全部提交；
    /// 读取方按 `after=watermark` 补读不会跳过事件。顺序颠倒（先快照后水位）会让
    /// 并发提交的 reducer 落入快照之前、事件落在水位之内而被跳过。
    pub fn run_snapshot_with_watermark(&self, run_id: &str) -> Option<(RunProgress, u64)> {
        let watermark = self.event_watermark(run_id);
        self.run_snapshot(run_id)
            .map(|snapshot| (snapshot, watermark))
    }

    /// 单 run 快照（`workflow://runs/{runId}`）。
    pub fn run_snapshot(&self, run_id: &str) -> Option<RunProgress> {
        self.progress_store.run_snapshot(run_id)
    }
}

impl Debug for WorkflowRuntime {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkflowRuntime")
            .finish_non_exhaustive()
    }
}
