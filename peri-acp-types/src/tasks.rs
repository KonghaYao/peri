//! 后台任务契约（自 peri-agent 迁入；`peri-agent::agent::async_tasks` 保留 re-export）。
//!
//! 仅承载跨层数据契约（kind / registry 事件 / 管理接口）；
//! `TaskManager` / `BackgroundTaskRegistry` 等运行时实现留在 peri-agent
//! （per-session 聚合，生命周期/取消/事件跟随 session，§2 async tasks manager）。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::event::BackgroundTaskResult;
use crate::session::MessageSource;

/// Last check before a live child releases the parent's route to its inbox.
pub type PendingAgentWork<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// Runtime evidence owned by a task producer, never reconstructed from a task ID.
/// Implementations live with the task registry; adapters only retain the ticket.
pub trait TaskRegistrationReceipt: Send + Sync {
    fn task_id(&self) -> &str;
    fn owner_id(&self) -> uuid::Uuid;
    fn is_settled(&self) -> bool;
    fn source_identity(&self) -> Option<&str>;
    fn initiator_session_id(&self) -> Option<String>;
    fn retain_agent_inbox<'a>(&'a self, pending: PendingAgentWork<'a>) -> PendingAgentWork<'a> {
        pending
    }
}

/// One registration's completion capability and retained acceptance evidence.
///
/// Clone the original ticket for retries. Dropping a UI row does not revoke it;
/// an opaque task ID cannot recreate it. Producers release it after their final
/// callback / source acknowledgement, so settled evidence needs no global log.
#[derive(Clone)]
pub struct TaskRegistrationTicket(Arc<dyn TaskRegistrationReceipt>);

impl TaskRegistrationTicket {
    #[must_use]
    pub fn from_receipt(receipt: Arc<dyn TaskRegistrationReceipt>) -> Self {
        Self(receipt)
    }
    pub fn task_id(&self) -> &str {
        self.0.task_id()
    }
    pub fn owner_id(&self) -> uuid::Uuid {
        self.0.owner_id()
    }
    pub fn is_settled(&self) -> bool {
        self.0.is_settled()
    }
    pub fn source_identity(&self) -> Option<&str> {
        self.0.source_identity()
    }
    pub fn initiator_session_id(&self) -> Option<String> {
        self.0.initiator_session_id()
    }
    pub fn same_registration(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    /// Serialize the final check with sends to this registration, even when a
    /// later execution reuses its child ID.
    pub async fn retain_agent_inbox(&self, pending: impl Future<Output = bool> + Send) -> bool {
        self.0.retain_agent_inbox(Box::pin(pending)).await
    }
}

impl std::fmt::Debug for TaskRegistrationTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskRegistrationTicket")
            .field("task_id", &self.task_id())
            .field("settled", &self.is_settled())
            .finish()
    }
}

/// Keep exact registrations across a handoff. Task IDs alone may be reused.
pub type TaskRegistrations = std::collections::HashMap<String, TaskRegistrationTicket>;

/// 后台任务类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BgTaskKind {
    Shell,
    Agent,
    Workflow,
    Mcp,
}

/// 取消通道的契约分类；执行侧按通道分发，不再按 kind 重排分支。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskCancelChannel {
    /// 进程句柄：pid 交给执行环境换取取消回调。
    Process,
    /// 生产方提供的 kill 闭包。
    Closure,
    /// 外部 owner 承担的异步取消。
    External,
}

impl BgTaskKind {
    /// 稳定标签（并发上限错误、诊断与持久化投影使用）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Agent => "agent",
            Self::Workflow => "workflow",
            Self::Mcp => "mcp",
        }
    }

    /// 注册簿记中的历史展示名；`Shell` 保持 legacy `bg-shell`，不改既存投影。
    pub const fn task_agent_name(self) -> &'static str {
        match self {
            Self::Shell => "bg-shell",
            Self::Agent => "agent",
            Self::Workflow => "workflow",
            Self::Mcp => "mcp",
        }
    }

    /// 提醒来源标签；完成通知与失败降级共用同一映射。
    pub const fn reminder_source(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Agent => "subagent",
            Self::Workflow => "workflow",
            Self::Mcp => "mcp",
        }
    }

    /// 完成消息来源；与 [`MessageSource::is_background_completion`] 的集合一致。
    pub const fn completion_source(self) -> MessageSource {
        match self {
            Self::Shell => MessageSource::ShellComplete,
            Self::Agent => MessageSource::SubAgentComplete,
            Self::Workflow => MessageSource::WorkflowComplete,
            Self::Mcp => MessageSource::McpNotification,
        }
    }

    /// 归一化排序值（契约声明顺序）；canonical handoff 身份依赖该顺序。
    pub const fn rank(self) -> u8 {
        match self {
            Self::Shell => 0,
            Self::Agent => 1,
            Self::Workflow => 2,
            Self::Mcp => 3,
        }
    }

    /// 取消通道分类。
    pub const fn cancel_channel(self) -> TaskCancelChannel {
        match self {
            Self::Shell => TaskCancelChannel::Process,
            Self::Agent | Self::Workflow => TaskCancelChannel::Closure,
            Self::Mcp => TaskCancelChannel::External,
        }
    }
}

/// 外部任务 owner 的带类型句柄。
///
/// 每个变体只在其服务作用域内有效；宿主 `task_id` 不能替代服务端 ID，
/// 也不得由任一 ID 推导另一 ID。`after_seq` 只来自同一 monitor 已处理页面的
/// `nextSeq`，告警命中序号不构成游标。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskOwnerHandle {
    /// Workflow 服务端运行 ID（`WorkflowStatus` / `WorkflowKill` 的 `runId`）。
    Workflow { run_id: String },
    /// Monitor 端任务 ID（`monitor_read` / `monitor_stop` 的 `task_id`）。
    Monitor {
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_seq: Option<u64>,
    },
    /// 其他 MCP owner 的任务 ID。
    Mcp { server: String, task_id: String },
}

impl TaskOwnerHandle {
    /// 服务端任务 ID；宿主任务 ID 不是它的替代。
    #[must_use]
    pub fn owner_task_id(&self) -> &str {
        match self {
            Self::Workflow { run_id } => run_id,
            Self::Monitor { task_id, .. } | Self::Mcp { task_id, .. } => task_id,
        }
    }

    /// 句柄所属服务标签（诊断与稳定身份使用）。
    #[must_use]
    pub fn service(&self) -> &'static str {
        match self {
            Self::Workflow { .. } => "workflow",
            Self::Monitor { .. } => "monitor",
            Self::Mcp { .. } => "mcp",
        }
    }

    /// 句柄是否可作为该任务的恢复目标；MCP shell 仍可使用 MCP owner ID。
    #[must_use]
    pub fn matches_kind(&self, kind: BgTaskKind) -> bool {
        match self {
            Self::Workflow { .. } => kind == BgTaskKind::Workflow,
            Self::Monitor { .. } | Self::Mcp { .. } => {
                matches!(kind, BgTaskKind::Mcp | BgTaskKind::Shell)
            }
        }
    }

    /// 两个句柄是否指向同一服务端目标；`after_seq` 不改变目标身份。
    #[must_use]
    pub fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Workflow { run_id: left }, Self::Workflow { run_id: right }) => left == right,
            (Self::Monitor { task_id: left, .. }, Self::Monitor { task_id: right, .. }) => {
                left == right
            }
            (
                Self::Mcp {
                    server: left_server,
                    task_id: left_task,
                },
                Self::Mcp {
                    server: right_server,
                    task_id: right_task,
                },
            ) => left_server == right_server && left_task == right_task,
            _ => false,
        }
    }
}

/// 可信回执中的产物/版本引用；生产者没有回执时保持未知。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskArtifactRef {
    /// 稳定引用（路径、提交、PR 或产物 ID）。
    pub reference: String,
    /// 该引用对应的版本；回执未给出时保持未知。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// 一次外部注册携带的作用域句柄与产物引用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalTaskOwner {
    pub handle: TaskOwnerHandle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_ref: Option<TaskArtifactRef>,
}

impl ExternalTaskOwner {
    #[must_use]
    pub fn new(handle: TaskOwnerHandle) -> Self {
        Self {
            handle,
            artifact_ref: None,
        }
    }

    #[must_use]
    pub fn workflow(run_id: impl Into<String>) -> Self {
        Self::new(TaskOwnerHandle::Workflow {
            run_id: run_id.into(),
        })
    }

    #[must_use]
    pub fn monitor(task_id: impl Into<String>) -> Self {
        Self::new(TaskOwnerHandle::Monitor {
            task_id: task_id.into(),
            after_seq: None,
        })
    }

    #[must_use]
    pub fn mcp(server: impl Into<String>, task_id: impl Into<String>) -> Self {
        Self::new(TaskOwnerHandle::Mcp {
            server: server.into(),
            task_id: task_id.into(),
        })
    }

    /// Attach a handled-page `nextSeq` cursor. Only valid for Monitor owners;
    /// other owner kinds are unchanged. Never invents `0` — callers must pass
    /// a real page cursor.
    #[must_use]
    pub fn with_after_seq(mut self, after_seq: u64) -> Self {
        if let TaskOwnerHandle::Monitor {
            after_seq: cursor, ..
        } = &mut self.handle
        {
            *cursor = Some(after_seq);
        }
        self
    }

    #[must_use]
    pub fn with_artifact(mut self, artifact_ref: TaskArtifactRef) -> Self {
        self.artifact_ref = Some(artifact_ref);
        self
    }
}

/// 后台任务注册表事件（registry → executor 事件推送通道）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
// BackgroundTaskResult is the canonical completion DTO and must remain
// non-boxed for existing event consumers; keep the enum wire-compatible.
#[allow(clippy::large_enum_variant)]
pub enum BgRegistryEvent {
    Started {
        task_id: String,
        kind: BgTaskKind,
        summary: String,
        started_at: String,
        /// 后台 Agent 任务的 child thread 身份（= TUI `SubagentStarted.instance_id`）。
        /// 与 `task_id` 是独立身份；消费端据此精确配对任务行与 child，不依赖到达顺序。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_thread_id: Option<String>,
    },
    Completed {
        task_id: String,
        kind: Option<BgTaskKind>,
        success: bool,
        output_preview: String,
        duration_ms: u64,
        result: BackgroundTaskResult,
    },
    Cancelled {
        task_id: String,
        reason: String,
    },
    Updated {
        task_id: String,
        status: String,
    },
}

/// One change in a session task stream. Subscribe before reading a snapshot,
/// then discard changes at or below its revision.
#[derive(Debug, Clone)]
pub struct TaskChange {
    pub revision: u64,
    pub event: BgRegistryEvent,
}

/// A read-only task projection; task and child-thread identities remain independent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub task_id: String,
    pub kind: BgTaskKind,
    pub summary: String,
    pub started_at: String,
    pub status: String,
    pub duration_ms: u64,
    pub output_preview: Option<String>,
    /// 投递归属（直接发起会话）；`None` = 未记录（本地 owner 任务或测试投影）。
    /// 快照/增量事件携带它，root 面板据此归属子会话发起的任务（只读投影）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiator_session_id: Option<String>,
    /// 后台 Agent 任务的 child thread 身份（注册时从 live inbox 取的真实值）。
    ///
    /// 与 `task_id` 是两个领域身份：`task_id` 形如 `bg-{uuid}` 是任务账本身份，
    /// 本字段是 Agent 会话（线程）身份，恢复该子会话必须用它；**不得由 `bg-` 前缀
    /// 推导或互相改写**（两值独立生成，仅前段相同）。`None` = 非 Agent 任务
    /// （Shell / Workflow / Mcp）或注册时没有 live inbox。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_thread_id: Option<String>,
    /// 可信注册端提供的服务作用域句柄与产物引用；`None` = 旧投影或本地 owner
    /// 任务，不得从 `task_id`、summary 或 kind 猜测补齐。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_owner: Option<ExternalTaskOwner>,
}

/// A task projection at one revision, paired with the incremental change stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub revision: u64,
    pub tasks: Vec<TaskRecord>,
}

/// Asynchronous cancellation supplied by the owner of an external task.
pub type ExternalCancelFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;
/// Terminal delivery hook. Delivery is durable and confirmed before the task
/// projection publishes a terminal state, so it cannot be a synchronous
/// fire-and-forget call: callers await the returned future and keep the task
/// unsettled when it fails.
pub type ExternalNotifyFn = Arc<
    dyn Fn(
            &BackgroundTaskResult,
            crate::messages::MessageId,
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

/// Terminal-reminder route into the session that initiated a current task.
///
/// Local routes may acknowledge synchronous queue acceptance. Asynchronous
/// routes must be awaited by their owner before acknowledging delivery.
pub trait TaskTerminalDelivery: Send + Sync {
    /// Accept a reminder synchronously, or explicitly reject this capability.
    /// Failure leaves the task unsettled; it must not start detached delivery.
    fn accept(
        &self,
        _delivery_id: crate::messages::MessageId,
        _reminder: &crate::system_reminder::TrustedSystemReminder,
        _source: crate::session::MessageSource,
    ) -> Result<(), String> {
        Err("terminal route requires owner-awaited asynchronous delivery".into())
    }

    fn deliver<'a>(
        &'a self,
        delivery_id: crate::messages::MessageId,
        reminder: &'a crate::system_reminder::TrustedSystemReminder,
        source: crate::session::MessageSource,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

/// Identity is supplied by the trusted connection adapter, never tool input.
pub struct ExternalTaskRegistration {
    /// Session that owns the task projection, scope and recovery reconciliation.
    pub session_id: String,
    /// Session that initiated the tool call. A known initiator is immutable;
    /// discovery without one cannot replace its route. An unknown initiator
    /// is unroutable and never implies delivery to a parent or root session.
    pub initiator_session_id: Option<String>,
    pub owner_identity: String,
    /// Trusted service-side handle; its ID is not interchangeable with the host task ID.
    pub owner: ExternalTaskOwner,
    pub kind: BgTaskKind,
    pub summary: String,
    /// Owner creation timestamp (RFC3339); absent only when the owner omits it.
    pub started_at: Option<String>,
    pub cancel: ExternalCancelFn,
    pub on_terminal: ExternalNotifyFn,
}

impl ExternalTaskRegistration {
    /// 服务端 owner 任务 ID；宿主任务 ID 由注册表另行分配。
    #[must_use]
    pub fn owner_task_id(&self) -> &str {
        self.owner.handle.owner_task_id()
    }
}

/// 后台任务注册请求（middleware / workflow 发起面 → `TaskManager::register` 的
/// 输入契约；具体任务簿记字段——agent_name / status / cancel_handle——由实现方
/// 按 kind 补全，发起方不触碰实现细节）。
pub struct BgTaskRegistration {
    /// 任务标识（uuid7）。
    pub task_id: String,
    /// 任务类别（Shell / Workflow 按 kind 独立并发上限；Agent 类不限额）。
    pub kind: BgTaskKind,
    /// 任务摘要（prompt_summary / 命令摘要）。
    pub summary: String,
    /// OS 进程 PID（bg shell 有效；None = 无进程句柄）。
    pub pid: Option<u32>,
    /// kill 闭包（`TaskCancelChannel::Closure` 类任务的取消转发；None = kill
    /// 通道不可用，任务保留到自然完成）。
    pub kill: Option<Box<dyn FnOnce() + Send + Sync>>,
}

/// A live Agent registration includes its revocable message route, not only a UI task.
pub struct LiveAgentRegistration {
    pub task_id: String,
    pub child_thread_id: String,
    pub summary: String,
    pub queue: crate::session::MessageQueue,
    pub cancel: tokio_util::sync::CancellationToken,
}

/// 确认终态已发布到接收方；失败或 panic 时 owner 保留原结果，不能提前完成任务。
/// `Ok(())` 确认接纳，不表示 Receive 或模型已经处理。
pub type OnBgCompleteFn =
    Arc<dyn Fn(&BackgroundTaskResult, BgTaskKind) -> Result<(), String> + Send + Sync>;

/// Cleanup evidence for a session's background execution scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskShutdownReport {
    Complete,
    Incomplete,
}

/// A session-owned task that can move between executor threads.
pub type OwnedTaskFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Keeps external execution in the session scope until its caller proves cleanup.
/// Dropping without confirmation leaves shutdown incomplete.
pub trait ExternalExecutionGuard: Send {
    fn confirm_stopped(&mut self);
}

/// 后台 shell 启动结果（`TaskManager::spawn_shell` 返回值）。
///
/// 这是执行环境侧的产品：pid 与输出日志路径供宿主/面板与本地执行环境使用。
/// 经 MCP Tasks 暴露给模型时，模型面回执只携带 opaque task id（`mcp-` 前缀，
/// 见 `McpToolBridge`）；完成提醒携带退出信息与输出文件引用，不承诺 pid。
#[derive(Debug, Clone)]
pub struct BgShellHandle {
    /// 任务标识（`shell-{uuid v7}`）。
    pub task_id: String,
    /// OS 进程 PID（Unix 下为进程组组长：`kill -- -{pid}` 可杀整组含子进程，
    /// 本地执行环境取消会先 TERM，再有界等待并升级 KILL）。
    /// `None` = 进程 spawn 失败（任务注册后立即按失败收尾，失败通知仍会到达）。
    pub pid: Option<u32>,
    /// stdout 实时输出日志文件路径（运行期间持续追加，agent 可用 Read 读取；
    /// 完成后文件保留）。`None` = 日志不可用（spawn 失败或文件创建失败）。
    pub stdout_log: Option<String>,
    /// stderr 实时输出日志文件路径（同上）。
    pub stderr_log: Option<String>,
}

/// 后台任务管理接口（跨层面：ACP session 生命周期、/bg 并发预检、
/// middleware 的 shell 发起与完成收尾使用）。
///
/// 生命周期实现（registry 簿记、准入、完成与关闭证据）留在 peri-agent
/// `TaskManager`；shell 执行与输出由注入的执行环境承担。本 trait 只承载跨层操作，
/// `Arc<dyn TaskManager>` 由 Agent 层实现、经装配注入到 ACP / middlewares。
pub trait TaskManager: std::any::Any + Send + Sync {
    /// 只在当前 owning 会话子树中解析资源，不接受任意会话身份作为授权。
    fn child_task_manager(&self, _child_id: &str) -> Option<Arc<dyn TaskManager>> {
        None
    }

    fn close_child_resources(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }
    fn register_external_terminal(
        &self,
        _request: ExternalTaskRegistration,
    ) -> Result<TaskRegistrationTicket, String> {
        Err("external terminal registration is unavailable".into())
    }
    fn refresh_external(
        &self,
        _ticket: &TaskRegistrationTicket,
        _request: ExternalTaskRegistration,
    ) -> Result<(), String> {
        Err("external task callback refresh is unavailable".into())
    }
    fn external_task_ids(&self) -> Vec<String> {
        Vec::new()
    }
    fn has_unsettled_external(&self) -> bool {
        false
    }
    fn mark_external_lost(&self, _task_id: &str) -> bool {
        false
    }
    fn mark_external_running(&self, _task_id: &str) -> bool {
        false
    }
    /// Update a Monitor owner's `after_seq` from a handled `monitor_read` page's
    /// `nextSeq`. Matches by monitor-side `task_id` (not the host `mcp-…` id).
    /// Returns whether any matching owner was updated. Non-monitor owners are
    /// ignored; never invent a cursor.
    fn update_monitor_after_seq(&self, _monitor_task_id: &str, _after_seq: u64) -> bool {
        false
    }
    fn snapshot(&self) -> TaskSnapshot {
        TaskSnapshot {
            revision: 0,
            tasks: Vec::new(),
        }
    }
    fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<TaskChange> {
        let (tx, rx) = tokio::sync::broadcast::channel(1);
        drop(tx);
        rx
    }
    fn register_external(
        &self,
        _request: ExternalTaskRegistration,
    ) -> Result<TaskRegistrationTicket, String> {
        Err("external tasks are unavailable".into())
    }
    fn settle_external(
        &self,
        _ticket: &TaskRegistrationTicket,
        _terminal_transition_id: &str,
        _result: BackgroundTaskResult,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + '_>> {
        Box::pin(async { Err("external terminal delivery is unavailable".into()) })
    }

    /// Terminal give-up for an external task whose owner stays unobservable for
    /// the whole bounded retry window. Delivers one final, explicitly marked
    /// reminder and settles the projection, so a lost task can neither stay
    /// active forever nor disappear silently. Returns whether a terminal record
    /// was published.
    fn abandon_external(
        &self,
        _ticket: &TaskRegistrationTicket,
        _reason: &str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + '_>> {
        Box::pin(async { Ok(false) })
    }
    fn cancel_async(
        &self,
        task_id: &str,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + '_>> {
        let task_id = task_id.to_owned();
        Box::pin(async move { self.cancel(&task_id) })
    }
    /// Record actual external drain without changing notification delivery or UI state.
    /// Call only after the registered execution and its children have joined.
    fn confirm_external_execution_stopped(&self, _ticket: &TaskRegistrationTicket) {}
    /// No owned execution or unresolved external cleanup remains. UI task count is insufficient.
    fn is_execution_idle(&self) -> bool {
        false
    }
    /// Host retirement must include child resources and in-flight delivery,
    /// even when no task is visible as running.
    fn requires_live_host(&self) -> bool {
        self.active_count_including_children() > 0
            || self.has_unsettled_external()
            || self.has_pending_deliveries()
    }
    /// Transfer a live host lease to registrations that outlived the caller.
    /// Release it when their execution and delivery are both settled.
    fn retain_task_host(&self, _lease: &Arc<dyn Send + Sync>) {}
    fn registrations(&self) -> TaskRegistrations {
        TaskRegistrations::new()
    }
    /// A caller can exclude earlier registrations without cancelling their delivery.
    fn expects_delivery_except(&self, _earlier: &TaskRegistrations) -> bool {
        self.expects_delivery()
    }
    fn expects_delivery(&self) -> bool {
        self.active_count() > 0 || self.has_pending_deliveries()
    }
    /// 向下转型（装配面需要具体类型时用，如 /bg 的 SubAgent 发起）。
    fn as_any(&self) -> &dyn std::any::Any;

    /// 转为 `Arc<dyn Any + Send + Sync>`（供 `Arc::downcast` 还原具体类型）。
    fn as_arc_any(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync>
    where
        Self: Sized,
    {
        self
    }
    /// 事件桥接（过渡态）：注入 BgRegistryEvent 推送通道（ACP executor 的
    /// registry 事件泵消费；随 M-event-chain 归一收口）。
    fn set_event_sender(
        &self,
        sender: tokio::sync::mpsc::UnboundedSender<BgRegistryEvent>,
        session_id: String,
    );

    /// 当前活跃任务数（/bg 并发限制预检）。
    fn active_count(&self) -> usize;

    /// 当前活跃任务数，含 child-owned 子会话（递归）。
    ///
    /// 默认只看本管理器；聚合实现覆盖它以汇总子会话，避免父 turn 把
    /// 「子会话仍有未结算任务」误判为已结算。
    fn active_count_including_children(&self) -> usize {
        self.active_count()
    }

    /// 按类型注册任务（Shell / Workflow 有 kind 独立并发上限；Agent 类不限额；
    /// middleware 发起面调用，错误语义经 String 表达——并发上限 / 注册失败）。
    fn register(&self, request: BgTaskRegistration) -> Result<TaskRegistrationTicket, String>;

    /// Rebuild current execution control and message admission together.
    fn register_live_agent(
        &self,
        _request: LiveAgentRegistration,
    ) -> Result<TaskRegistrationTicket, String> {
        Err("live Agent registration is unavailable".into())
    }

    /// 仅结算无需通知接收方的 execution-only 任务，或已确认交付的外部任务。
    /// 需要通知接收方的 owned 任务必须使用 settle_completed。
    fn complete(&self, ticket: &TaskRegistrationTicket, result: BackgroundTaskResult) -> bool;

    /// 需要通知接收方的 owned 任务统一由 owner 执行交付后结算。
    /// 交付失败保持 delivery_pending；重复已完成结算返回 false。
    fn settle_completed(
        &self,
        ticket: &TaskRegistrationTicket,
        result: BackgroundTaskResult,
        delivery: OnBgCompleteFn,
    ) -> Result<bool, String>;

    /// Whether the synchronous retry pass may have work. Implementations without a
    /// queue probe retain their existing retry behavior.
    fn has_pending_deliveries(&self) -> bool {
        true
    }

    /// 重试保留的结果，返回已成功交付的数量，不重跑任务执行。
    fn retry_pending_deliveries(&self) -> usize;

    /// 取消任务（ACP session/cancel_task 定位转发；错误语义经 String 表达，
    /// ACP 侧包 context 为协议错误）。
    fn cancel(&self, task_id: &str) -> Result<(), String>;

    /// 取消全部 owned 任务（session 销毁 / close_session 时调用）。
    fn cancel_all(&self);

    /// Signals session shutdown to owned work without a user-visible task entry.
    /// Cancellation requests cleanup; `spawn_owned` still tracks its completion.
    fn execution_cancel_token(&self) -> Option<tokio_util::sync::CancellationToken> {
        None
    }

    /// Spawn within the session's tracked scope; reject after shutdown starts.
    fn spawn_owned(&self, _task: OwnedTaskFuture) -> Result<tokio::task::JoinHandle<()>, String> {
        Err("task manager does not support owned execution".into())
    }

    /// Keep an external call inside this session's execution evidence until the
    /// caller proves cleanup. `scope` identifies the external owner (for
    /// example the MCP server name, or `workspace` for injected shell
    /// execution) so a conclusive reconciliation of that owner can clear only
    /// its own uncertainty.
    fn begin_external_execution(
        &self,
        _scope: &str,
    ) -> Result<Box<dyn ExternalExecutionGuard>, String> {
        Err("task manager does not support external execution ownership".into())
    }

    /// Clear uncertainty recorded for `scope` after a conclusive reconciliation
    /// (for example a fully applied task snapshot for that owner). Returns how
    /// many records were cleared. Callers must hold real evidence; without it
    /// the scope must stay non-idle.
    fn resolve_external_execution_evidence(&self, _scope: &str) -> usize {
        0
    }

    /// Stop admission and await actual cleanup. A cancellation request is not completion.
    fn shutdown(&self) -> Pin<Box<dyn Future<Output = TaskShutdownReport> + Send + '_>> {
        self.cancel_all();
        Box::pin(async { TaskShutdownReport::Incomplete })
    }

    /// 启动后台 shell 任务（run_in_background 路径；Agent 管理准入和生命周期，
    /// 注入的执行环境管理进程 spawn / 进程组 / 超时 / 输出收集）。
    ///
    /// 返回 [`BgShellHandle`]（task_id + 进程 PID）：工具层回显给 LLM，
    /// 使 LLM 能经另一个 shell 杀进程组（`kill -- -{pid}`）或凭 task_id 监控。
    fn spawn_shell(
        &self,
        command: String,
        cwd: String,
        timeout_ms: Option<u64>,
        on_bg_complete: Option<OnBgCompleteFn>,
    ) -> Result<BgShellHandle, Box<dyn std::error::Error + Send + Sync>>;

    /// 后台 shell 完成收尾：接收已写入的输出文件引用，认领完成后通知并提交终态。
    #[allow(clippy::too_many_arguments)] // 收尾参数集为跨层固定契约，不分组
    fn finalize_bg_shell(
        &self,
        on_bg_complete: Option<&OnBgCompleteFn>,
        ticket: TaskRegistrationTicket,
        prompt_summary: String,
        success: bool,
        output: String,
        duration_ms: u64,
        timed_out: bool,
        shell_output: Option<crate::event::ShellOutput>,
    );
}

/// 空实现（fallback：session 未注入 TaskManager 时——print 模式等无 bg 场景）。
pub struct NoopTaskManager;

impl TaskManager for NoopTaskManager {
    fn is_execution_idle(&self) -> bool {
        true
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn set_event_sender(
        &self,
        _sender: tokio::sync::mpsc::UnboundedSender<BgRegistryEvent>,
        _session_id: String,
    ) {
    }

    fn active_count(&self) -> usize {
        0
    }

    fn register(&self, _request: BgTaskRegistration) -> Result<TaskRegistrationTicket, String> {
        Err("no task manager configured".to_string())
    }

    fn complete(&self, _ticket: &TaskRegistrationTicket, _result: BackgroundTaskResult) -> bool {
        false
    }

    fn settle_completed(
        &self,
        _ticket: &TaskRegistrationTicket,
        _result: BackgroundTaskResult,
        _delivery: OnBgCompleteFn,
    ) -> Result<bool, String> {
        Err("task completion delivery is unavailable".into())
    }

    fn has_pending_deliveries(&self) -> bool {
        false
    }

    fn retry_pending_deliveries(&self) -> usize {
        0
    }

    fn cancel(&self, _task_id: &str) -> Result<(), String> {
        Err("no task manager configured".to_string())
    }

    fn cancel_all(&self) {}

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = TaskShutdownReport> + Send + '_>> {
        Box::pin(async { TaskShutdownReport::Complete })
    }

    fn spawn_shell(
        &self,
        _command: String,
        _cwd: String,
        _timeout_ms: Option<u64>,
        _on_bg_complete: Option<OnBgCompleteFn>,
    ) -> Result<BgShellHandle, Box<dyn std::error::Error + Send + Sync>> {
        Err("no task manager configured".into())
    }

    fn finalize_bg_shell(
        &self,
        _on_bg_complete: Option<&OnBgCompleteFn>,
        _ticket: TaskRegistrationTicket,
        _prompt_summary: String,
        _success: bool,
        _output: String,
        _duration_ms: u64,
        _timed_out: bool,
        _shell_output: Option<crate::event::ShellOutput>,
    ) {
    }
}

#[cfg(test)]
#[path = "tasks_test.rs"]
mod tests;
