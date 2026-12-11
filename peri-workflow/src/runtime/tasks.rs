//! Workflow 任务表：agent / tool 任务的发布、状态机、单次终态提交（CAS）与任务事件。
//!
//! 两种任务共用同一张表、同一 claim / 取消 / 事件路径（不建第二张表）：`agent`
//! 载荷来自引擎 `agent()`，`tool` 载荷来自脚本 `tool()` 的宿主回填通道。差别在
//! payload、终态载荷与准入计数（tool 任务不占 agent 槽位，也不计 tool/token 用量）。
//!
//! 任务表是 per-session、process-local 的运行期状态（不写 journal）；跨进程恢复
//! 不在范围（design §5.1）。键为 `(runId, taskId)`：`taskId` 作用域 = 单次 run，
//! 宿主不假设跨 run 唯一。

use std::collections::HashMap;
use std::fmt::{self, Debug, Formatter};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::protocol::{AgentRunParams, AgentRunResult, WorkflowToolOutcome};

use crate::runtime::close_gate::CloseGate;
use crate::runtime::event_log::BoundedEventLog;
use crate::runtime::WorkflowResourceUpdate;

/// 终态任务在快照表中的保留窗口（与 progress store 的 run 保留窗口同量级）。
const TASK_RETENTION_MS: i64 = 300_000;
/// 快照表硬上界：超出时从最旧的终态任务开始淘汰（活跃任务不淘汰）。
const MAX_TASK_RECORDS: usize = 4096;

/// 任务基线：未终态任务集合 + 同一临界区读取的已提交上界。
///
/// 资源面随任务事件页返回该基线（`activeTasks` / `headSequence` / `truncatedBefore`），
/// 作为消费者「全量扫描未终态任务」的唯一入口；其正确性依赖「快照与上界同临界区、
/// 上界不因淘汰回退」两条不变量（design §4.3；对抗审查 F3/F4）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBaseline {
    /// 未终态任务（发布顺序；活跃任务不参与保留窗口淘汰）。
    pub active_tasks: Vec<WorkflowTaskRecord>,
    /// 基线的已提交上界：`sequence <= head_sequence` 的状态变更都在快照中可见。
    pub head_sequence: u64,
    /// 事件保留边界：`sequence < truncated_before` 的事件已不可读。
    pub truncated_before: u64,
}

/// 任务状态机：`published → executing → completed | failed | cancelled`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTaskState {
    Published,
    Executing,
    Completed,
    Failed,
    Cancelled,
}

impl WorkflowTaskState {
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// 任务种类：引擎 agent 槽位（`agent()`）或脚本工具调用（`tool()`）。
///
/// 两种任务共用同一张任务表、同一 claim / 终态 CAS / 取消 / 事件路径；差别只在
/// payload、终态载荷与准入计数（tool 任务不占用 agent 槽位，也不计 tool/token 用量）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTaskKind {
    Agent,
    Tool,
}

/// 任务发布载荷（tagged `kind`：投影里直接可见任务种类）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum WorkflowTaskPayload {
    #[serde(rename = "agent")]
    Agent {
        #[serde(flatten)]
        params: AgentRunParams,
    },
    #[serde(rename = "tool")]
    Tool {
        /// 脚本给出的 effective 工具名（宿主在会话可见视图内解析）。
        tool_name: String,
        /// 已通过对象形状检查的调用参数（schema 校验归 MCP 服务端）。
        #[serde(default)]
        arguments: serde_json::Map<String, serde_json::Value>,
        /// run 内脚本工具调用连续序号（从 0 起；重放前缀按它连续匹配）。
        tool_seq: u64,
        /// 该调用发生前已完成的 `agent()` 调用数（重放边界）。
        agent_seq: u64,
    },
}

impl WorkflowTaskPayload {
    #[must_use]
    pub fn kind(&self) -> WorkflowTaskKind {
        match self {
            Self::Agent { .. } => WorkflowTaskKind::Agent,
            Self::Tool { .. } => WorkflowTaskKind::Tool,
        }
    }

    #[must_use]
    pub fn agent_params(&self) -> Option<&AgentRunParams> {
        match self {
            Self::Agent { params } => Some(params),
            Self::Tool { .. } => None,
        }
    }

    #[must_use]
    pub fn tool_call(&self) -> Option<(&str, &serde_json::Map<String, serde_json::Value>)> {
        match self {
            Self::Tool {
                tool_name,
                arguments,
                ..
            } => Some((tool_name.as_str(), arguments)),
            Self::Agent { .. } => None,
        }
    }

    /// `(toolSeq, agentSeq)`：脚本工具调用的确定性序号；agent 任务返回 `None`。
    #[must_use]
    pub fn tool_sequence(&self) -> Option<(u64, u64)> {
        match self {
            Self::Tool {
                tool_seq,
                agent_seq,
                ..
            } => Some((*tool_seq, *agent_seq)),
            Self::Agent { .. } => None,
        }
    }
}

/// 任务记录：发布参数 + 当前状态 + 终态结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTaskRecord {
    pub task_id: String,
    pub run_id: String,
    /// agent 任务的引擎槽位身份；tool 任务没有槽位（省略，不伪造 `0`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<u64>,
    pub state: WorkflowTaskState,
    /// 发布时的完整参数快照（不可变；payload 的 tag 即任务种类）。
    pub params: WorkflowTaskPayload,
    /// 发布时刻（wall clock，毫秒）。
    pub published_at_ms: i64,
    /// agent 任务的终态结果（tool 任务为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<AgentRunResult>,
    /// tool 任务的宿主回填终态（agent 任务为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_outcome: Option<WorkflowToolOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl WorkflowTaskRecord {
    #[must_use]
    pub fn kind(&self) -> WorkflowTaskKind {
        self.params.kind()
    }

    #[must_use]
    pub fn is_tool(&self) -> bool {
        self.kind() == WorkflowTaskKind::Tool
    }
}

/// 发布结果：首个发布提交；重复发布幂等返回既有记录（不覆盖参数）。
///
/// `run` / `agent` 已被 kill（kill 栅栏先于发布到达）时同样提交，但记录直接落
/// `cancelled` 终态：事件流先 `published` 后 `cancelled`，消费者不得执行它。
///
/// 实例已关闭时发布被**拒绝**（[`PublishOutcome::Closed`]）：不登记记录、不追加
/// 事件（关闭顺序第 ① 步；与 run 准入共享同一关闭门）。
#[derive(Debug)]
pub enum PublishOutcome {
    Published(WorkflowTaskRecord),
    AlreadyKnown(WorkflowTaskRecord),
    /// 实例已关闭：关闭返回后到达的发布一律拒绝（对抗审查 F6）。
    Closed,
}

/// 执行 claim 结果：只有 [`ClaimOutcome::Claimed`] 允许启动执行（唯一 claim）。
///
/// 其他分支说明消费者重试 / kill 先到：调用方不得执行该任务。
#[derive(Debug)]
pub enum ClaimOutcome {
    /// 本次成功 claim：`published → executing`，取消句柄已登记。
    Claimed(WorkflowTaskRecord),
    /// 已被另一个消费者 claim（或有并发 claim 竞争失败）：不得重复执行。
    AlreadyExecuting(WorkflowTaskRecord),
    /// 任务已终态（kill 先于消费 / 已结算）：不得执行。
    AlreadyTerminal(WorkflowTaskRecord),
    /// 任务不存在。
    NotFound,
}

/// 终态提交的准入条件（允许结算的活跃态集合，单一权威）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleAdmission {
    /// 任意活跃态（`published` / `executing`）：内部取消路径使用（kill 覆盖排队与执行中）。
    AnyActive,
    /// 仅 `executing`：外部回填路径使用（回填只接受已被唯一 claim 的任务）。
    ExecutingOnly,
}

/// 终态提交结果（单次终态提交，compare-and-set）。
#[derive(Debug)]
pub enum SettleOutcome {
    /// 本次提交成功进入终态。
    Settled(WorkflowTaskRecord),
    /// 任务已有终态：返回既有记录（重复回填幂等；调用方对结果冲突记录告警）。
    AlreadyTerminal(WorkflowTaskRecord),
    /// 调用方传入非终态 `state`：拒绝提交，记录未变更（调用方 bug，不得静默写入）。
    InvalidState(WorkflowTaskRecord),
    /// 活跃态不满足准入条件（如回填 `published` 任务）：拒绝提交，记录未变更。
    NotAdmitted(WorkflowTaskRecord),
    /// 任务不存在（未知 taskId）。
    NotFound,
}

/// 任务事件类型（`workflow://tasks` 与 `workflow://runs/{runId}/tasks`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTaskEventKind {
    Published,
    Executing,
    Completed,
    Failed,
    Cancelled,
}

impl WorkflowTaskEventKind {
    /// 稳定事件名（`eventId` 与 serde 序列化共用的唯一字面量；不得用 `Debug`）。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Executing => "executing",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl From<WorkflowTaskState> for WorkflowTaskEventKind {
    fn from(state: WorkflowTaskState) -> Self {
        match state {
            WorkflowTaskState::Published => Self::Published,
            WorkflowTaskState::Executing => Self::Executing,
            WorkflowTaskState::Completed => Self::Completed,
            WorkflowTaskState::Failed => Self::Failed,
            WorkflowTaskState::Cancelled => Self::Cancelled,
        }
    }
}

/// 任务事件：追加不可变，携带事件时刻的任务快照。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowTaskEvent {
    /// 单调 sequence（session 级任务流）。
    pub sequence: u64,
    /// 幂等键：`{runId}:{taskId}:{kind}`。
    pub event_id: String,
    pub run_id: String,
    pub task_id: String,
    /// agent 任务的槽位身份；tool 任务省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<u64>,
    pub kind: WorkflowTaskEventKind,
    pub at_ms: i64,
    /// 事件时刻的任务快照（发布事件含参数；终态事件含结果）。
    pub task: WorkflowTaskRecord,
}

/// 终态通知面：任务进入终态（新提交或观察到既有终态）后回调。
///
/// 语义（design §5.1/§5.2 第 4 条）：**先提交任务表，再投递结果**——回调发生在
/// 状态与事件提交之后，调用方（`WorkflowRuntime`）据此向 Node 投递 `agent/result`。
///
/// 契约：回调在任务表临界区内被调用（`commit_locked` / 幂等分支），或在预留提交
/// 完成后的终态补投路径（重试被预留吸收）于锁外调用；实现必须**非阻塞**（只做移交，
/// 例如 spawn 投递任务），且不得回调进入任务表（无重入）。
pub type TerminalSink = Arc<dyn Fn(&WorkflowTaskRecord) + Send + Sync>;

// Runs once before a tool terminal is published, so retries observe the same outcome.
type ToolCommit = Arc<dyn Fn(&WorkflowTaskRecord) -> Result<(), String> + Send + Sync>;

struct TableInner {
    tasks: HashMap<(String, String), WorkflowTaskEntry>,
    /// 发布顺序（快照排序稳定）。
    order: Vec<(String, String)>,
    /// run 级 kill 栅栏：置位后该 run 新发布的任务直接转 `cancelled`（值 = 取消原因）。
    run_kills: HashMap<String, Option<String>>,
    /// agent 级 kill 栅栏：置位后该 `(run, agent)` 新发布的任务直接转 `cancelled`。
    agent_kills: HashMap<(String, u64), Option<String>>,
    /// 出现过不可确认脚本工具副作用的 run（tool 终态 `outcome_unknown` /
    /// `task_accepted`）。run 退役（`forget_run_fences`）时回收。
    unknown_side_effects: std::collections::HashSet<String>,
    /// 已退役 run：`forget_run_fences` 之后迟到的终态提交不得重新创建 run 级栅栏。
    /// 该 run 的任务记录全部淘汰后一并移除（此后提交找不到任务，也不会再写入）。
    retired_runs: std::collections::HashSet<String>,
    /// 已预留、尚未发布到任务表的 tool 终态提交数（按 run）。kill 结算必须等这些
    /// 提交落定后再读取未知副作用，否则会报告一个随后才被置位的 `false`。
    pending_commits: HashMap<String, usize>,
}

struct WorkflowTaskEntry {
    record: WorkflowTaskRecord,
    /// 执行中取消句柄（消费者经 [`WorkflowTaskTable::mark_executing`] 登记）。
    cancel: Option<CancellationToken>,
    claim_id: Option<String>,
    /// 进入终态的时刻（wall clock 毫秒；仅用于保留窗口淘汰，不序列化）。
    terminal_at_ms: Option<i64>,
    /// 已预留、等待锁外 journal 提交的终态；提交完成前对外仍保持活跃记录。
    pending_terminal: Option<PendingTerminal>,
}

/// 两阶段终态的第一阶段：在任务表锁内固定候选终态并独占该任务的提交权。
///
/// `record` 是 journal 看到的终态快照；提交成功后才写回任务表并追加事件。
struct PendingTerminal {
    reservation_id: u64,
    record: WorkflowTaskRecord,
    at_ms: i64,
    /// 预留期间有重复回填（投递重试）到达：提交完成后需再投递一次既有终态。
    redeliver: bool,
}

/// 已释放任务表锁的终态提交权；锁外完成 journal 后凭它发布唯一终态。
struct ReservedTerminal {
    key: (String, String),
    reservation_id: u64,
    record: WorkflowTaskRecord,
    cancel: Option<CancellationToken>,
}

/// 终态准备结果：无 journal 的任务立即提交，tool 任务先预留。
enum TerminalPreparation {
    Applied {
        record: WorkflowTaskRecord,
        cancel: Option<CancellationToken>,
    },
    Reserved(ReservedTerminal),
}

/// 一批取消预留：非 tool 任务已提交，tool 任务的 journal 提交须在锁外完成。
struct CancelBatch {
    cancelled: Vec<String>,
    reserved: Vec<ReservedTerminal>,
    tokens: Vec<CancellationToken>,
}

/// session 级任务表（含任务事件日志、订阅通知与关闭门）。
pub struct WorkflowTaskTable {
    inner: Mutex<TableInner>,
    /// 与 [`Self::inner`] 配对：tool 终态预留提交完成后唤醒等待中的 kill 结算。
    commits_done: Condvar,
    events: Arc<BoundedEventLog<WorkflowTaskEvent>>,
    updates: broadcast::Sender<WorkflowResourceUpdate>,
    /// 与 [`super::WorkflowRuntime`] 共享的关闭门：关闭后拒绝新发布（对抗审查 F6）。
    gate: Arc<CloseGate>,
    /// 终态通知（装配期一次绑定；见 [`TerminalSink`] 契约）。
    terminal_sink: parking_lot::RwLock<Option<TerminalSink>>,
    tool_commit: parking_lot::RwLock<Option<ToolCommit>>,
    /// 终态提交预留的单调标识（只用于核对锁外提交权）。
    reservations: AtomicU64,
}

impl WorkflowTaskTable {
    #[must_use]
    pub fn new(updates: broadcast::Sender<WorkflowResourceUpdate>, gate: Arc<CloseGate>) -> Self {
        Self {
            inner: Mutex::new(TableInner {
                tasks: HashMap::new(),
                order: Vec::new(),
                run_kills: HashMap::new(),
                agent_kills: HashMap::new(),
                unknown_side_effects: std::collections::HashSet::new(),
                retired_runs: std::collections::HashSet::new(),
                pending_commits: HashMap::new(),
            }),
            commits_done: Condvar::new(),
            events: Arc::new(BoundedEventLog::new(Self::EVENT_LOG_CAPACITY)),
            updates,
            gate,
            terminal_sink: parking_lot::RwLock::new(None),
            tool_commit: parking_lot::RwLock::new(None),
            reservations: AtomicU64::new(1),
        }
    }

    /// 绑定终态通知（`WorkflowRuntime` 构造期一次绑定；见 [`TerminalSink`] 契约）。
    pub fn set_terminal_sink(&self, sink: TerminalSink) {
        *self.terminal_sink.write() = Some(sink);
    }

    pub(super) fn set_tool_commit(&self, commit: ToolCommit) {
        *self.tool_commit.write() = Some(commit);
    }

    /// 通知终态（幂等路径也调用：重复回填是「可重试投递」的入口，Node 侧按 taskId 去重）。
    fn notify_terminal(&self, record: &WorkflowTaskRecord) {
        if let Some(sink) = self.terminal_sink.read().as_ref() {
            sink(record);
        }
    }

    /// 任务事件日志容量（保留边界随淘汰前进）。
    const EVENT_LOG_CAPACITY: usize = 512;

    /// 任务事件日志（`workflow://tasks` 的事实源）。
    #[must_use]
    pub fn events(&self) -> &Arc<BoundedEventLog<WorkflowTaskEvent>> {
        &self.events
    }

    /// 发布任务：首个发布提交并追加 `task.published` 事件；重复发布幂等。
    ///
    /// run / agent kill 栅栏已置位时（kill 与发布并发），记录直接落 `cancelled`
    /// 终态：Node 侧的迟到发布不会逃逸出本轮 kill。状态变更与事件追加在同一临界区
    /// 提交（事件顺序 == 状态提交顺序）。
    ///
    /// 关闭门票据覆盖「关闭检查 + 状态提交」整个临界区：关闭返回后到达的发布被拒绝
    /// （不登记、不产生事件），在途发布要么整体在关闭前提交、要么被拒绝
    /// （对抗审查 F6）。
    #[must_use]
    pub fn publish(&self, task_id: String, params: AgentRunParams) -> PublishOutcome {
        let run_id = params.run_id.clone();
        let agent_id = params.agent_id;
        self.publish_inner(
            task_id,
            run_id,
            Some(agent_id),
            WorkflowTaskPayload::Agent { params },
        )
    }

    /// 发布脚本工具调用任务（`tool/task`）。
    ///
    /// 与 agent 任务共用同一张表、kill 栅栏与事件流；不参与 `maxAgents` 准入
    /// （`tool()` 不注册为 agent 任务），也不占用 `maxConcurrency` 槽位。
    #[must_use]
    pub fn publish_tool(
        &self,
        task_id: String,
        run_id: &str,
        tool_name: String,
        arguments: serde_json::Map<String, serde_json::Value>,
        tool_seq: u64,
        agent_seq: u64,
    ) -> PublishOutcome {
        self.publish_inner(
            task_id,
            run_id.to_string(),
            None,
            WorkflowTaskPayload::Tool {
                tool_name,
                arguments,
                tool_seq,
                agent_seq,
            },
        )
    }

    fn publish_inner(
        &self,
        task_id: String,
        run_id: String,
        agent_id: Option<u64>,
        params: WorkflowTaskPayload,
    ) -> PublishOutcome {
        let Some(_ticket) = self.gate.admit() else {
            return PublishOutcome::Closed;
        };
        let mut inner = self.inner.lock();
        Self::trim_locked(&mut inner, now_ms());
        let key = (run_id.clone(), task_id.clone());
        if let Some(existing) = inner.tasks.get(&key) {
            // 预留中的 tool 终态已经确定，只是 journal 尚未落盘；重复发布看到同一候选。
            let record = existing
                .pending_terminal
                .as_ref()
                .map_or_else(|| existing.record.clone(), |pending| pending.record.clone());
            return PublishOutcome::AlreadyKnown(record);
        }
        let now = now_ms();
        // run 级栅栏对两种任务都生效；agent 级栅栏只命中 agent 任务。
        let kill_reason = inner.run_kills.get(&run_id).cloned().or_else(|| {
            agent_id
                .and_then(|agent_id| inner.agent_kills.get(&(run_id.clone(), agent_id)).cloned())
        });
        let record = WorkflowTaskRecord {
            task_id: task_id.clone(),
            run_id: run_id.clone(),
            agent_id,
            state: WorkflowTaskState::Published,
            params,
            published_at_ms: now,
            result: None,
            tool_outcome: None,
            reason: None,
        };
        inner.tasks.insert(
            key.clone(),
            WorkflowTaskEntry {
                record: record.clone(),
                cancel: None,
                claim_id: None,
                terminal_at_ms: None,
                pending_terminal: None,
            },
        );
        inner.order.push(key.clone());
        self.commit_locked(&mut inner, WorkflowTaskEventKind::Published, &record);
        let terminal = kill_reason.map(|reason| {
            // kill 栅栏命中：补一条终态事件（published → cancelled）。tool 任务的
            // journal 提交与普通结算走同一预留 + 锁外提交路径。
            self.prepare_terminal_locked(
                &mut inner,
                &key,
                WorkflowTaskState::Cancelled,
                TerminalPayload::Clear,
                Some(reason.unwrap_or_else(|| "workflow run killed".to_string())),
                now,
            )
        });
        drop(inner);
        match terminal {
            Some(Some(TerminalPreparation::Applied { record, .. })) => {
                // kill 栅栏命中的发布任务没有执行句柄需要触发。
                PublishOutcome::Published(record)
            }
            Some(Some(TerminalPreparation::Reserved(reservation))) => {
                match self.complete_reserved(reservation, false) {
                    SettleOutcome::Settled(record) | SettleOutcome::AlreadyTerminal(record) => {
                        PublishOutcome::Published(record)
                    }
                    _ => PublishOutcome::Published(record),
                }
            }
            _ => PublishOutcome::Published(record),
        }
    }

    /// 登记执行：`published → executing`，登记取消句柄（唯一 claim）。
    ///
    /// 只有返回 [`ClaimOutcome::Claimed`] 的调用方允许启动执行；已被他人 claim、
    /// 已终态或不存在时调用方不得执行（重试路径按返回值收敛）。
    pub fn mark_executing(
        &self,
        run_id: &str,
        task_id: &str,
        cancel: CancellationToken,
    ) -> ClaimOutcome {
        let mut inner = self.inner.lock();
        let key = (run_id.to_string(), task_id.to_string());
        let Some(entry) = inner.tasks.get_mut(&key) else {
            return ClaimOutcome::NotFound;
        };
        if let Some(pending) = &entry.pending_terminal {
            return ClaimOutcome::AlreadyTerminal(pending.record.clone());
        }
        match entry.record.state {
            WorkflowTaskState::Published => {
                entry.record.state = WorkflowTaskState::Executing;
                entry.cancel = Some(cancel);
                let record = entry.record.clone();
                self.commit_locked(&mut inner, WorkflowTaskEventKind::Executing, &record);
                ClaimOutcome::Claimed(record)
            }
            WorkflowTaskState::Executing => ClaimOutcome::AlreadyExecuting(entry.record.clone()),
            _ => ClaimOutcome::AlreadyTerminal(entry.record.clone()),
        }
    }

    /// Atomic, retry-safe MCP claim. Capacity and state are decided by the owner.
    pub fn claim_for_consumer(
        &self,
        run_id: &str,
        task_id: &str,
        claim_id: &str,
        capacity: Option<u32>,
    ) -> Option<WorkflowTaskRecord> {
        let mut inner = self.inner.lock();
        let key = (run_id.to_owned(), task_id.to_owned());
        let entry = inner.tasks.get(&key)?;
        if entry.pending_terminal.is_some() {
            return None;
        }
        if entry.record.state == WorkflowTaskState::Executing
            && entry.claim_id.as_deref() == Some(claim_id)
        {
            return Some(entry.record.clone());
        }
        // run / agent kill 栅栏在任务表锁内与取消预留一起发布；claim 必须看不到
        // 栅栏后的 Published 任务，否则消费者会在取消扫描前启动一次执行。
        if inner.run_kills.contains_key(run_id)
            || entry.record.agent_id.is_some_and(|agent_id| {
                inner
                    .agent_kills
                    .contains_key(&(run_id.to_owned(), agent_id))
            })
        {
            return None;
        }
        if entry.record.state != WorkflowTaskState::Published {
            return None;
        }
        // `maxConcurrency` 只约束引擎 agent 槽位：tool 任务不占槽位，也不参与容量门限。
        if capacity.is_some_and(|limit| {
            entry.record.kind() == WorkflowTaskKind::Agent
                && inner
                    .tasks
                    .values()
                    .filter(|entry| {
                        entry.record.run_id == run_id
                            && entry.record.state == WorkflowTaskState::Executing
                            && entry.record.kind() == WorkflowTaskKind::Agent
                    })
                    .count()
                    >= limit as usize
        }) {
            return None;
        }
        let entry = inner.tasks.get_mut(&key)?;
        entry.record.state = WorkflowTaskState::Executing;
        entry.claim_id = Some(claim_id.to_owned());
        entry.cancel = Some(CancellationToken::new());
        let record = entry.record.clone();
        self.commit_locked(&mut inner, WorkflowTaskEventKind::Executing, &record);
        Some(record)
    }

    /// 单次终态提交（CAS）：只允许一次进入终态，重复提交返回既有终态。
    ///
    /// 非终态 `state` 直接拒绝（[`SettleOutcome::InvalidState`]），不修改记录——
    /// 不依赖 `debug_assert!` 维持运行时不变量。准入条件由 `admission` 显式声明；
    /// 重复回填携带不同结果时保留首次结果并记录告警（design §5.1）。
    #[must_use]
    pub fn settle(
        &self,
        run_id: &str,
        task_id: &str,
        admission: SettleAdmission,
        state: WorkflowTaskState,
        result: Option<AgentRunResult>,
        reason: Option<String>,
    ) -> SettleOutcome {
        self.settle_inner(
            run_id,
            task_id,
            admission,
            state,
            TerminalPayload::Agent(result),
            reason,
        )
    }

    /// tool 任务的单次终态提交（与 agent 任务共用同一 CAS 路径）。
    #[must_use]
    pub fn settle_tool(
        &self,
        run_id: &str,
        task_id: &str,
        admission: SettleAdmission,
        state: WorkflowTaskState,
        outcome: Option<WorkflowToolOutcome>,
        reason: Option<String>,
    ) -> SettleOutcome {
        self.settle_inner(
            run_id,
            task_id,
            admission,
            state,
            TerminalPayload::Tool(outcome),
            reason,
        )
    }

    fn settle_inner(
        &self,
        run_id: &str,
        task_id: &str,
        admission: SettleAdmission,
        state: WorkflowTaskState,
        payload: TerminalPayload,
        reason: Option<String>,
    ) -> SettleOutcome {
        let mut inner = self.inner.lock();
        let key = (run_id.to_string(), task_id.to_string());
        let Some(entry) = inner.tasks.get_mut(&key) else {
            return SettleOutcome::NotFound;
        };
        if !state.is_terminal() {
            return SettleOutcome::InvalidState(entry.record.clone());
        }
        if entry.record.state.is_terminal() {
            if payload.conflicts_with(&entry.record) {
                warn!(
                    target: "workflow",
                    run_id,
                    task_id,
                    first_state = ?entry.record.state,
                    incoming_state = ?state,
                    first_result = payload.existing_summary(&entry.record),
                    incoming_result = payload.incoming_summary(),
                    "workflow task terminal conflict: keeping the first result (idempotent retry or conflicting late delivery)"
                );
            }
            let record = entry.record.clone();
            // 重复回填是「可重试投递」的入口（首次投递可能未达 Node）：再投递既有终态，
            // Node 侧按 taskId 去重（design §5.1）。
            self.notify_terminal(&record);
            return SettleOutcome::AlreadyTerminal(record);
        }
        if let Some(pending) = entry.pending_terminal.as_mut() {
            // 另一路已预留终态（journal 提交中）：候选终态即唯一终态，等待其发布。
            // 但这次回填仍是一次投递重试：记录请求，提交完成后补一次终态通知；
            // 不写 candidate，也不追加第二条 journal。
            pending.redeliver = true;
            return SettleOutcome::AlreadyTerminal(pending.record.clone());
        }
        if admission == SettleAdmission::ExecutingOnly
            && entry.record.state != WorkflowTaskState::Executing
        {
            return SettleOutcome::NotAdmitted(entry.record.clone());
        }
        // Fence before the terminal sink can deliver the result to the engine: a
        // generic dead result may trigger an immediate retry. Only an admitted,
        // first terminal result can install the fence; rejected reports cannot.
        let scope_failure = payload.agent_scope_failure();
        if let Some(detail) = &scope_failure {
            if !inner.retired_runs.contains(run_id) {
                inner
                    .run_kills
                    .insert(run_id.to_string(), Some(detail.clone()));
            }
        }
        let prepared =
            self.prepare_terminal_locked(&mut inner, &key, state, payload, reason, now_ms());
        let cancelled = scope_failure.map(|detail| {
            self.cancel_matching_locked(&mut inner, |record| record.run_id == run_id, Some(detail))
        });
        drop(inner);
        let outcome = match prepared {
            Some(TerminalPreparation::Applied { record, .. }) => {
                // 结算已完成：只清空句柄，不触发取消。
                SettleOutcome::Settled(record)
            }
            Some(TerminalPreparation::Reserved(reservation)) => {
                self.complete_reserved(reservation, false)
            }
            None => SettleOutcome::NotFound,
        };
        if let Some(batch) = cancelled {
            self.finish_cancellation(batch);
        }
        outcome
    }

    /// 取消单个任务：同一临界区内完成「非终态判断 + 预留终态 + 取取消句柄」，
    /// 只有本次提交成功的调用方才触发句柄。tool 任务的 journal 写入在锁外完成，
    /// 之后重新取锁核对预留并发布唯一终态。
    ///
    /// 另一路已先进入终态（或已预留终态）时返回 `AlreadyTerminal` 且**不**触发
    /// 取消（句柄仍归首次结算方所有）：不存在「token 已取出但从未触发」的窗口。
    pub fn cancel(&self, run_id: &str, task_id: &str, reason: Option<String>) -> SettleOutcome {
        let mut inner = self.inner.lock();
        let key = (run_id.to_string(), task_id.to_string());
        let Some(entry) = inner.tasks.get(&key) else {
            return SettleOutcome::NotFound;
        };
        if entry.record.state.is_terminal() {
            return SettleOutcome::AlreadyTerminal(entry.record.clone());
        }
        if let Some(pending) = &entry.pending_terminal {
            return SettleOutcome::AlreadyTerminal(pending.record.clone());
        }
        let marks_unknown = entry.record.state == WorkflowTaskState::Executing
            && entry.record.kind() == WorkflowTaskKind::Tool;
        if marks_unknown {
            // 执行中的 tool 被取消：调用可能已 dispatch，run 终态标记未知副作用。
            inner.unknown_side_effects.insert(run_id.to_string());
        }
        let prepared = self.prepare_terminal_locked(
            &mut inner,
            &key,
            WorkflowTaskState::Cancelled,
            TerminalPayload::Clear,
            reason,
            now_ms(),
        );
        drop(inner);
        match prepared {
            Some(TerminalPreparation::Applied { record, cancel }) => {
                if let Some(token) = cancel {
                    token.cancel();
                }
                SettleOutcome::Settled(record)
            }
            Some(TerminalPreparation::Reserved(reservation)) => {
                self.complete_reserved(reservation, true)
            }
            None => SettleOutcome::NotFound,
        }
    }

    /// 取消某 run 下全部未终态任务（run kill / 会话关闭路径），返回受影响 taskId。
    ///
    /// 先原子置 run 级 kill 栅栏，再取未终态任务：kill 期间（Node 仍可能）发布的新
    /// 任务命中栅栏，直接落 `cancelled`，不逃逸出本轮 kill。
    pub fn cancel_run(&self, run_id: &str, reason: Option<String>) -> Vec<String> {
        let batch = {
            let mut inner = self.inner.lock();
            if !inner.retired_runs.contains(run_id) {
                inner.run_kills.insert(run_id.to_string(), reason.clone());
            }
            self.cancel_matching_locked(&mut inner, |record| record.run_id == run_id, reason)
        };
        let cancelled = self.finish_cancellation(batch);
        // 另一路已预留的取消/终态提交可能随后把工具判为 `outcome_unknown`；
        // 等它们发布后再返回，调用方（kill 结算）读到的未知副作用才是终值。
        self.await_pending_commits(run_id);
        cancelled
    }

    /// 取消某 run 下指定 agent 的全部未终态任务（单 agent kill 路径）。
    ///
    /// 与 [`Self::cancel_run`] 同构：先置 agent 级 kill 栅栏，再取消已登记任务。
    pub fn cancel_agent(&self, run_id: &str, agent_id: u64, reason: Option<String>) -> Vec<String> {
        let batch = {
            let mut inner = self.inner.lock();
            if !inner.retired_runs.contains(run_id) {
                inner
                    .agent_kills
                    .insert((run_id.to_string(), agent_id), reason.clone());
            }
            self.cancel_matching_locked(
                &mut inner,
                |record| record.run_id == run_id && record.agent_id == Some(agent_id),
                reason,
            )
        };
        let cancelled = self.finish_cancellation(batch);
        self.await_pending_commits(run_id);
        cancelled
    }

    /// 记录该 run 存在不可确认的脚本工具副作用（幂等；不改变任务状态）。
    pub fn mark_unknown_tool_side_effect(&self, run_id: &str) {
        let mut inner = self.inner.lock();
        if !inner.retired_runs.contains(run_id) {
            inner.unknown_side_effects.insert(run_id.to_string());
        }
    }

    /// 该 run 是否已记录不可确认的脚本工具副作用。
    #[must_use]
    pub fn run_unknown_side_effects(&self, run_id: &str) -> bool {
        self.inner.lock().unknown_side_effects.contains(run_id)
    }

    /// 回收某 run 的 run / agent 级取消栅栏。
    ///
    /// 仅在 run 退役且生产者结束后调用：此后不会再有迟到发布，栅栏不再承担取消
    /// 约束（#468）。终态任务记录仍按自身保留窗口淘汰，聚合视图不提前丢失摘要。
    pub fn forget_run_fences(&self, run_id: &str) {
        let mut inner = self.inner.lock();
        inner.run_kills.remove(run_id);
        inner.unknown_side_effects.remove(run_id);
        // 迟到的 tool journal 失败仍要发布任务终态，但不得在已退役 run 上重建
        // run 级簿记（progress store 已不再回收它）。
        inner.retired_runs.insert(run_id.to_string());
        inner
            .agent_kills
            .retain(|(run_id_key, _), _| run_id_key != run_id);
    }

    /// 单次临界区内取消全部命中任务：CAS → 追加事件 → 收集取消句柄（锁外触发）。
    ///
    /// tool 任务的 journal 落盘不能在表锁内做：这里只登记候选终态并返回预留，
    /// 调用方释放锁后经 [`Self::finish_cancellation`] 完成提交。
    fn cancel_matching_locked(
        &self,
        inner: &mut TableInner,
        predicate: impl Fn(&WorkflowTaskRecord) -> bool,
        reason: Option<String>,
    ) -> CancelBatch {
        let now = now_ms();
        let keys: Vec<(String, String)> = inner
            .order
            .iter()
            .filter(|key| {
                inner.tasks.get(*key).is_some_and(|entry| {
                    !entry.record.state.is_terminal() && predicate(&entry.record)
                })
            })
            .cloned()
            .collect();
        let mut batch = CancelBatch {
            cancelled: Vec::new(),
            reserved: Vec::new(),
            tokens: Vec::new(),
        };
        for key in keys {
            let Some(entry) = inner.tasks.get(&key) else {
                continue;
            };
            if entry.record.state.is_terminal() {
                continue;
            }
            if let Some(pending) = &entry.pending_terminal {
                // 另一路已预留取消：提交权归它，但本次 kill 的结算必须包含这条
                // 尚未落定的事实；非取消预留（正常结果）不算本轮取消。
                if pending.record.state == WorkflowTaskState::Cancelled {
                    batch.cancelled.push(entry.record.task_id.clone());
                }
                continue;
            }
            // 取消一个**执行中**的 tool 任务 = MCP 调用可能已 dispatch 且不强行中断：
            // run 终态必须带「未知副作用」（kill 路径的置位来源）。
            let marks_unknown = entry.record.state == WorkflowTaskState::Executing
                && entry.record.kind() == WorkflowTaskKind::Tool;
            if marks_unknown {
                inner.unknown_side_effects.insert(key.0.clone());
            }
            match self.prepare_terminal_locked(
                inner,
                &key,
                WorkflowTaskState::Cancelled,
                TerminalPayload::Clear,
                reason.clone(),
                now,
            ) {
                Some(TerminalPreparation::Applied { record, cancel }) => {
                    batch.cancelled.push(record.task_id);
                    if let Some(token) = cancel {
                        batch.tokens.push(token);
                    }
                }
                Some(TerminalPreparation::Reserved(reservation)) => {
                    batch.reserved.push(reservation);
                }
                None => {}
            }
        }
        batch
    }

    /// 锁外完成一批取消：先触发已提交任务的取消句柄，再逐条提交预留的 journal。
    fn finish_cancellation(&self, mut batch: CancelBatch) -> Vec<String> {
        for token in batch.tokens.drain(..) {
            token.cancel();
        }
        for reservation in batch.reserved {
            if let SettleOutcome::Settled(record) = self.complete_reserved(reservation, true) {
                batch.cancelled.push(record.task_id);
            }
        }
        batch.cancelled
    }

    /// 在任务表锁内准备终态：无 journal 的任务直接提交；tool 任务只预留提交权。
    ///
    /// tool 的 `write_all`/`sync_data` 可能很慢，不能在会话级任务表锁内执行；
    /// 预留期间记录仍保持活跃，但 claim / 取消 / 再次结算都会读到候选终态并被拒绝。
    fn prepare_terminal_locked(
        &self,
        inner: &mut TableInner,
        key: &(String, String),
        state: WorkflowTaskState,
        payload: TerminalPayload,
        reason: Option<String>,
        now: i64,
    ) -> Option<TerminalPreparation> {
        let entry = inner.tasks.get_mut(key)?;
        if entry.record.state.is_terminal() || entry.pending_terminal.is_some() {
            return None;
        }
        let record = Self::terminal_record(&entry.record, state, payload, reason);
        let cancel = entry.cancel.take();
        if record.params.tool_call().is_some() && self.tool_commit.read().is_some() {
            let reservation_id = self.reservations.fetch_add(1, Ordering::Relaxed);
            *inner
                .pending_commits
                .entry(record.run_id.clone())
                .or_insert(0) += 1;
            entry.pending_terminal = Some(PendingTerminal {
                reservation_id,
                record: record.clone(),
                at_ms: now,
                redeliver: false,
            });
            return Some(TerminalPreparation::Reserved(ReservedTerminal {
                key: key.clone(),
                reservation_id,
                record,
                cancel,
            }));
        }
        entry.record = record.clone();
        entry.terminal_at_ms = Some(now);
        self.commit_locked(inner, record.state.into(), &record);
        Some(TerminalPreparation::Applied { record, cancel })
    }

    /// 应用终态载荷到记录副本；不改任务表状态。
    fn terminal_record(
        record: &WorkflowTaskRecord,
        state: WorkflowTaskState,
        payload: TerminalPayload,
        reason: Option<String>,
    ) -> WorkflowTaskRecord {
        let mut record = record.clone();
        record.state = state;
        match payload {
            TerminalPayload::Agent(result) => {
                record.result = result;
                record.tool_outcome = None;
            }
            TerminalPayload::Tool(outcome) => {
                record.result = None;
                record.tool_outcome = outcome;
            }
            TerminalPayload::Clear => {
                record.result = None;
                record.tool_outcome = None;
            }
        }
        record.reason = reason;
        record
    }

    /// 锁外完成 tool journal 提交，再取锁核对预留并发布唯一终态。
    fn complete_reserved(
        &self,
        reservation: ReservedTerminal,
        trigger_cancel: bool,
    ) -> SettleOutcome {
        let commit = self
            .tool_commit
            .read()
            .as_ref()
            .map_or(Ok(()), |commit| commit(&reservation.record));
        self.finish_reserved_terminal(reservation, commit, trigger_cancel)
    }

    /// 第二阶段：核对提交权 → 写入终态 → 追加事件。
    ///
    /// journal 失败时把候选记录改写为 `failed` + `outcome_unknown`；未退役的 run
    /// 还会置位未知副作用与取消栅栏，并取消其余未终态任务。这样即使日志未落盘，
    /// 恢复也不会把未确认的工具结果当成已提交前缀复用。已退役 run 只发布任务终态。
    fn finish_reserved_terminal(
        &self,
        reservation: ReservedTerminal,
        commit: Result<(), String>,
        trigger_cancel: bool,
    ) -> SettleOutcome {
        let (record, fence_run, redeliver) = {
            let mut inner = self.inner.lock();
            let (mut record, at_ms, redeliver) = {
                let Some(entry) = inner.tasks.get_mut(&reservation.key) else {
                    self.finish_pending_commit(&mut inner, &reservation.key.0);
                    return SettleOutcome::NotFound;
                };
                let Some(pending) = entry.pending_terminal.take() else {
                    warn!(
                        target: "workflow",
                        task_id = %reservation.key.1,
                        "workflow task terminal reservation disappeared"
                    );
                    let outcome = if entry.record.state.is_terminal() {
                        SettleOutcome::AlreadyTerminal(entry.record.clone())
                    } else {
                        SettleOutcome::NotFound
                    };
                    self.finish_pending_commit(&mut inner, &reservation.key.0);
                    return outcome;
                };
                if pending.reservation_id != reservation.reservation_id {
                    warn!(
                        target: "workflow",
                        task_id = %reservation.key.1,
                        "workflow task terminal reservation changed before commit"
                    );
                    let outcome = SettleOutcome::AlreadyTerminal(entry.record.clone());
                    entry.pending_terminal = Some(pending);
                    self.finish_pending_commit(&mut inner, &reservation.key.0);
                    return outcome;
                }
                (pending.record, pending.at_ms, pending.redeliver)
            };

            let mut fence_run = None;
            if let Err(detail) = commit {
                let tool_name = record
                    .params
                    .tool_call()
                    .map_or_else(String::new, |(name, _)| name.to_owned());
                record.tool_outcome = Some(WorkflowToolOutcome::error(
                    crate::protocol::WorkflowToolErrorCode::OutcomeUnknown,
                    &tool_name,
                    &detail,
                ));
                record.state = WorkflowTaskState::Failed;
                record.reason = Some(detail.clone());
                // 已退役 run 的簿记不再被 progress store 回收；只发布任务终态。
                if !inner.retired_runs.contains(&record.run_id) {
                    inner.unknown_side_effects.insert(record.run_id.clone());
                    if let std::collections::hash_map::Entry::Vacant(fence) =
                        inner.run_kills.entry(record.run_id.clone())
                    {
                        fence.insert(Some(detail.clone()));
                        fence_run = Some(detail);
                    }
                }
            }
            if let Some(entry) = inner.tasks.get_mut(&reservation.key) {
                entry.record = record.clone();
                entry.cancel = None;
                entry.terminal_at_ms = Some(at_ms);
            }
            self.commit_locked(&mut inner, record.state.into(), &record);
            self.finish_pending_commit(&mut inner, &record.run_id);
            (record, fence_run, redeliver)
        };

        if redeliver {
            // 预留期间被吸收的投递重试：提交已发布，补一次既有终态通知
            // （不写 candidate、不追加 journal；Node 按 taskId 去重）。
            self.notify_terminal(&record);
        }
        if trigger_cancel {
            if let Some(token) = reservation.cancel {
                token.cancel();
            }
        }
        if let Some(detail) = fence_run {
            // 日志失败后的取消栅栏在锁外收敛其余任务（各自仍走预留 + 锁外提交）。
            self.cancel_run(&record.run_id, Some(detail));
        }
        SettleOutcome::Settled(record)
    }

    /// 终态已发布：归还 run 的待提交计数，并唤醒等待中的 kill 结算。
    fn finish_pending_commit(&self, inner: &mut TableInner, run_id: &str) {
        if let Some(count) = inner.pending_commits.get_mut(run_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                inner.pending_commits.remove(run_id);
            }
        }
        self.commits_done.notify_all();
    }

    /// 等待该 run 已预留的终态提交全部发布；调用方不得持有任务表锁。
    fn await_pending_commits(&self, run_id: &str) {
        let mut inner = self.inner.lock();
        while inner
            .pending_commits
            .get(run_id)
            .is_some_and(|count| *count > 0)
        {
            self.commits_done.wait(&mut inner);
        }
    }

    /// 测试用：只安装 run 栅栏、不取消任务，用于观察「栅栏已发布、取消扫描
    /// 尚未开始」的窗口里 claim 的行为。
    #[cfg(test)]
    pub(crate) fn fence_run_for_test(&self, run_id: &str) {
        self.inner
            .lock()
            .run_kills
            .insert(run_id.to_string(), Some("test fence".into()));
    }

    pub fn get(&self, run_id: &str, task_id: &str) -> Option<WorkflowTaskRecord> {
        self.inner
            .lock()
            .tasks
            .get(&(run_id.to_string(), task_id.to_string()))
            .map(|entry| entry.record.clone())
    }

    /// 某 run 下的全部任务（发布顺序）。
    #[must_use]
    pub fn for_run(&self, run_id: &str) -> Vec<WorkflowTaskRecord> {
        let inner = self.inner.lock();
        inner
            .order
            .iter()
            .filter(|(run, _)| run == run_id)
            .filter_map(|key| inner.tasks.get(key).map(|entry| entry.record.clone()))
            .collect()
    }

    /// 某 run 下未终态的 **agent** 任务数（`maxAgents` 门限用；只计数，不 clone
    /// 记录）。tool 任务不是 agent 槽位，不计入。
    ///
    /// 只返回计数：准入判定不需要任务正文。计数与 [`Self::publish`] 分属不同临界区，
    /// 结果仅作为发布前的准入提示；幂等与 kill 栅栏仍由发布路径在自身临界区裁决。
    #[must_use]
    pub fn active_count_for_run(&self, run_id: &str) -> usize {
        let inner = self.inner.lock();
        Self::count_states_locked(&inner, run_id, |record| {
            record.kind() == WorkflowTaskKind::Agent && !record.state.is_terminal()
        })
    }

    /// 某 run 下执行中（`executing`）的 **agent** 任务数（`maxConcurrency` 容量用；
    /// 只计数，不 clone 记录）。
    ///
    /// `maxConcurrency` 只约束引擎 agent 槽位：脚本工具调用不受它约束（issue #407）。
    /// 与 [`Self::mark_executing`] 分属不同临界区：返回值用于容量门限，唯一 claim
    /// 仍由 `mark_executing` 的临界区裁决（计数不构成准入保证）。
    #[must_use]
    pub fn executing_count_for_run(&self, run_id: &str) -> usize {
        let inner = self.inner.lock();
        Self::count_states_locked(&inner, run_id, |record| {
            record.kind() == WorkflowTaskKind::Agent && record.state == WorkflowTaskState::Executing
        })
    }

    /// 某 run 下执行中的 **tool** 任务数（run 终态「未知副作用」判定用）。
    #[must_use]
    pub fn executing_tool_count_for_run(&self, run_id: &str) -> usize {
        let inner = self.inner.lock();
        Self::count_states_locked(&inner, run_id, |record| {
            record.kind() == WorkflowTaskKind::Tool && record.state == WorkflowTaskState::Executing
        })
    }

    /// 持锁内的按 run 状态计数：遍历 `order` 用 `tasks.get` 借用过滤，不 clone 记录。
    fn count_states_locked(
        inner: &TableInner,
        run_id: &str,
        matches: impl Fn(&WorkflowTaskRecord) -> bool,
    ) -> usize {
        inner
            .order
            .iter()
            .filter(|(run, _)| run == run_id)
            .filter(|key| {
                inner
                    .tasks
                    .get(*key)
                    .is_some_and(|entry| matches(&entry.record))
            })
            .count()
    }

    /// 某 run 下指定 agent 的任务（单 agent kill 路径）。
    #[must_use]
    pub fn for_agent(&self, run_id: &str, agent_id: u64) -> Vec<WorkflowTaskRecord> {
        self.for_run(run_id)
            .into_iter()
            .filter(|record| record.agent_id == Some(agent_id))
            .collect()
    }

    /// session 级快照（发布顺序；读取前先按保留窗口淘汰过期终态任务）。
    #[must_use]
    pub fn snapshot(&self) -> Vec<WorkflowTaskRecord> {
        let mut inner = self.inner.lock();
        Self::trim_locked(&mut inner, now_ms());
        inner
            .order
            .iter()
            .filter_map(|key| inner.tasks.get(key).map(|entry| entry.record.clone()))
            .collect()
    }

    /// 全部未终态任务（消费者基线扫描）。
    #[must_use]
    pub fn active(&self) -> Vec<WorkflowTaskRecord> {
        self.baseline(None).active_tasks
    }

    /// 任务基线：未终态任务集合 + **同一临界区**读取的已提交上界
    /// （design §4.3 补读协议第 1/4 条：订阅确认后以全量扫描未终态任务建立基线；
    /// 游标早于保留边界时重新建立快照）。
    ///
    /// `active_tasks` 与 `head_sequence` 在一次表锁内读取：提交路径恒为
    /// 「持表锁 → 追加事件」，因此 `head_sequence` 水位内的状态变更都已在快照中
    /// 可见。事件日志保留窗口淘汰发布事件后，基线仍能完整找回活跃任务——
    /// 只读事件页会把「长期 published、发布事件已被淘汰」的任务永久漏掉
    /// （对抗审查 F3）。`run_id` 为 `None` 时是 session 级全量扫描。
    #[must_use]
    pub fn baseline(&self, run_id: Option<&str>) -> TaskBaseline {
        let mut inner = self.inner.lock();
        Self::trim_locked(&mut inner, now_ms());
        let active_tasks = inner
            .order
            .iter()
            .filter_map(|key| inner.tasks.get(key))
            .filter(|entry| !entry.record.state.is_terminal())
            .filter(|entry| run_id.is_none_or(|id| entry.record.run_id == id))
            .map(|entry| entry.record.clone())
            .collect();
        TaskBaseline {
            active_tasks,
            head_sequence: self.events.head_sequence(),
            truncated_before: self.events.truncated_before(),
        }
    }

    /// 保留窗口淘汰 + 硬上界淘汰（有界内存；只淘汰终态任务，活跃任务永不淘汰）。
    ///
    /// 运行期状态不需要 journal 耐久性：终态任务超过保留窗口即从快照表移除
    /// （事件日志是另一条有界流），与 progress store 的 run 清理窗口同量级。
    fn trim_locked(inner: &mut TableInner, now: i64) {
        let before = inner.tasks.len();
        if before == 0 {
            inner.retired_runs.clear();
            return;
        }
        inner.tasks.retain(|_, entry| {
            entry
                .terminal_at_ms
                .map(|at| now.saturating_sub(at) < TASK_RETENTION_MS)
                .unwrap_or(true)
        });
        // 退役标记只需覆盖仍有任务记录的 run；记录全部淘汰后，迟到的提交
        // 找不到任务，也不可能再写入 run 级簿记。
        if !inner.retired_runs.is_empty() {
            let active_runs: std::collections::HashSet<&String> =
                inner.tasks.keys().map(|(run_id, _)| run_id).collect();
            inner
                .retired_runs
                .retain(|run_id| active_runs.contains(run_id));
        }
        if inner.tasks.len() > MAX_TASK_RECORDS || inner.tasks.len() != before {
            inner.order.retain(|key| inner.tasks.contains_key(key));
        }
        if inner.tasks.len() > MAX_TASK_RECORDS {
            let excess = inner.tasks.len() - MAX_TASK_RECORDS;
            let victims: Vec<(String, String)> = inner
                .order
                .iter()
                .filter(|key| {
                    inner
                        .tasks
                        .get(*key)
                        .is_some_and(|entry| entry.record.state.is_terminal())
                })
                .take(excess)
                .cloned()
                .collect();
            for key in victims {
                inner.tasks.remove(&key);
            }
            inner.order.retain(|key| inner.tasks.contains_key(key));
        }
    }

    /// 持锁内的事件提交：追加任务事件 → 发订阅唤醒（先可见后通知）。
    ///
    /// 与状态变更在同一临界区完成，保证事件顺序 == 状态提交顺序（无锁外反序窗口）。
    /// 调用方必须已持有 `inner`（参数仅用于声明该前置条件）；锁序恒为
    /// 「任务表 → 事件日志」，无反向路径。
    fn commit_locked(
        &self,
        _inner: &mut TableInner,
        kind: WorkflowTaskEventKind,
        record: &WorkflowTaskRecord,
    ) {
        self.events.append_with(|sequence| WorkflowTaskEvent {
            sequence,
            event_id: format!(
                "{}:{}:task.{}",
                record.run_id,
                record.task_id,
                kind.as_str()
            ),
            run_id: record.run_id.clone(),
            task_id: record.task_id.clone(),
            agent_id: record.agent_id,
            kind,
            at_ms: now_ms(),
            task: record.clone(),
        });
        let _ = self.updates.send(WorkflowResourceUpdate::Tasks);
        let _ = self.updates.send(WorkflowResourceUpdate::RunTasks {
            run_id: record.run_id.clone(),
        });
        // 先可见后通知：终态提交已落事件与订阅唤醒，最后通知投递面（`agent/result`）。
        if record.state.is_terminal() {
            self.notify_terminal(record);
        }
    }
}

/// 结果摘要（只用于日志，不承载语义）：`ok` / `skipped` / `dead`。
fn result_summary(result: Option<&AgentRunResult>) -> Option<&'static str> {
    match result? {
        AgentRunResult::Ok { .. } => Some("ok"),
        AgentRunResult::Skipped => Some("skipped"),
        AgentRunResult::Dead { .. } => Some("dead"),
    }
}

/// tool 结果摘要（只用于日志）：`ok` / `error`。
fn tool_outcome_summary(outcome: Option<&WorkflowToolOutcome>) -> Option<&'static str> {
    match outcome? {
        WorkflowToolOutcome::Ok { .. } => Some("ok"),
        WorkflowToolOutcome::Error { .. } => Some("error"),
    }
}

/// 终态载荷：agent 结果 / tool 结果 / 无载荷（取消路径）。
enum TerminalPayload {
    Agent(Option<AgentRunResult>),
    Tool(Option<WorkflowToolOutcome>),
    /// 取消：任务表不写结果事实（不是一次执行产出）。
    Clear,
}

impl TerminalPayload {
    /// 重复回填是否与既有终态冲突（同一 task 的重试应等同；不同则以首次为准）。
    fn conflicts_with(&self, record: &WorkflowTaskRecord) -> bool {
        match self {
            Self::Agent(incoming) => incoming
                .as_ref()
                .is_some_and(|incoming| record.result.as_ref() != Some(incoming)),
            Self::Tool(incoming) => incoming
                .as_ref()
                .is_some_and(|incoming| record.tool_outcome.as_ref() != Some(incoming)),
            Self::Clear => false,
        }
    }

    fn existing_summary(&self, record: &WorkflowTaskRecord) -> Option<&'static str> {
        match self {
            Self::Tool(_) => tool_outcome_summary(record.tool_outcome.as_ref()),
            Self::Agent(_) | Self::Clear => result_summary(record.result.as_ref()),
        }
    }

    fn incoming_summary(&self) -> Option<&'static str> {
        match self {
            Self::Agent(result) => result_summary(result.as_ref()),
            Self::Tool(outcome) => tool_outcome_summary(outcome.as_ref()),
            Self::Clear => None,
        }
    }

    /// 子作用域未结清的 agent 结果必须把 run 置失败（tool 结果没有该事实）。
    fn agent_scope_failure(&self) -> Option<String> {
        match self {
            Self::Agent(result) => result
                .as_ref()
                .and_then(AgentRunResult::unsettled_scope_error)
                .map(str::to_owned),
            Self::Tool(_) | Self::Clear => None,
        }
    }
}

/// wall clock 毫秒（事件时间戳，供展示与排序参考；不作为生命周期判定依据）。
pub(crate) fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
#[path = "tasks_test.rs"]
mod tests;

impl Debug for WorkflowTaskTable {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkflowTaskTable")
            .finish_non_exhaustive()
    }
}
