//! 事件契约（自 peri-agent 迁入；`peri-agent::agent::events` 保留 re-export）。
//!
//! v1 `ExecutorEvent` 中间态 + 事件载荷类型（BackgroundTaskResult / Todo /
//! Workflow 进度 / Stage 等）。v1 兼容映射（v2 → ExecutorEvent）见
//! [`crate::event_v2`]，随 ExecutorEvent 全量退役（`2026-07-18-executor-event-retirement.md`）
//! 一起删除。

pub use crate::event_origin::{ChildEventOrigin, ChildEventStream, OriginatedExecutorEvent};

/// 事件 sink 的发送结果。只有 transport 确认写出后才允许调用方确认交付。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventSinkError {
    pub message: String,
}

impl EventSinkError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for EventSinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EventSinkError {}

/// 事件发射端口（L5：自 `peri-acp/src/session/event_sink.rs` 迁入）。
///
/// 接收 [`ExecutorEvent`] 并路由到对应 transport。实现方为 ACP 协议面
/// （TransportEventSink 等）：v1 `ExecutorEvent` 中间态已退役，
/// 本 trait 是 ACP 协议序列化面入口——输入为协议化载体事件（由 v2 事件经
/// `event_v2::*_event_to_executor` 转换而来，或命令/bg 等无 v2 等价物的
/// 功能载体事件），输出为 ACP wire 通知（SessionUpdate / AcpEvent）。
/// Agent 层命令执行体（`session::exec::*`）经本端口发射，不触碰协议实现。
#[async_trait::async_trait]
pub trait EventSink: Send + Sync {
    /// Push a single executor event. Called from the background pump task.
    ///
    /// `Err` 表示 transport 未确认写出；调用方不得删除尚未确认的交付日志。
    async fn push_event(
        &self,
        session_id: &str,
        event: &ExecutorEvent,
        context_window: u32,
    ) -> Result<(), EventSinkError>;

    /// Push a canonical System Reminder. Implementations capability-gate the rich DTO and
    /// must never serialize trusted provenance.
    ///
    /// `source_agent_id` 为转发展示归属（子 Agent child_thread_id）；None 表示提醒
    /// 由当前会话自身产生。它只影响客户端展示标注，不改变受众、投递与消费方。
    async fn push_system_reminder(
        &self,
        _session_id: &str,
        _reminder: &crate::system_reminder::SystemReminder,
        _replay: bool,
        _source_agent_id: Option<&str>,
    ) -> Result<(), EventSinkError> {
        Ok(())
    }

    /// Signal that the agent execution stream has ended (no more events).
    ///
    /// `request_id` 为可选的本轮 prompt requestId（TUI 提交时生成、经
    /// `session/prompt` params 传入、此处透传回带）。TUI 侧用它做 stale
    /// `TurnInterrupted` 配对判定（Issue 2026-08-05）；缺失路径传 None。
    async fn push_done(&self, session_id: &str, stop_reason: &str, request_id: Option<&str>);

    /// Push an unstable event (peri/unstable-event) directly to the transport.
    ///
    /// Used to inject terminal signals (e.g. "turn-done") that don't originate
    /// from an ExecutorEvent variant. Default: no-op (for non-TUI sinks like
    /// TransportEventSink that don't support the unstable-event channel).
    async fn push_unstable_event(
        &self,
        _session_id: &str,
        _event: String,
        _data: serde_json::Value,
    ) {
    }

    /// Push an arbitrary `session/update` notification to the transport.
    ///
    /// Used for events that don't originate from `ExecutorEvent` — e.g. bg agent
    /// completion synthetic user messages. Default: no-op (non-TUI sinks have no
    /// need for ad-hoc session/update emission).
    async fn push_session_update(&self, _session_id: &str, _update: serde_json::Value) {}
}

/// 事件发布端口（L5：执行体迁入 Agent 层的统一发射面）。
///
/// 实现方为 ACP/Controller 适配层（语义对齐 `Controller::publish_event`：
/// 补打 session_id / session_seq 后广播到订阅者）；Agent 层执行体
/// （`session::exec::*`）经本端口发射，不触碰 Controller 实现。
pub trait EventPublisher: Send + Sync {
    /// 发射一条协议化前事件（携带事件源身份 [`crate::runtime::UnstampedEvent`]）。
    ///
    /// 返回发布时补打的 `session_seq`；补打失败返回 `None`（事件仍以
    /// fallback 身份发出，但不参与交付日志的顺序对齐）。
    fn publish_event(
        &self,
        session_id: &str,
        source: &crate::runtime::UnstampedEvent,
        event: ExecutorEvent,
    ) -> Option<crate::identity::SessionSeq>;
}

/// 事件订阅错误（[`EventSubscriber::recv`] 流语义）。
///
/// 与 Controller 侧 `SubscriptionError` 枚举镜像（L5：契约层定义，避免
/// Agent 层引用 Controller）；`Lagged` 为可恢复错误（可继续 recv），
/// `Closed` 为终态（事件流终止）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionError {
    /// 慢消费者错过事件（可继续 recv；错过条数可观测）。
    Lagged(u64),
    /// 事件流已终止（广播通道关闭）。
    Closed,
}

/// 事件订阅端口（L5：事件泵迁入 Agent 层的消费面）。
///
/// 实现方为 ACP 适配层（包装 Controller `Subscription`）；泵经本端口消费
/// 广播事件（按 [`EventMessage::envelope`] 的 session_id 过滤），`recv`
/// 阻塞接收 / `try_recv` 排干在途事件，两态语义对齐 §9 事件契约 Broadcast 类。
#[async_trait::async_trait]
pub trait EventSubscriber: Send + Sync {
    /// 当前订阅所属会话的内存健康度；无宿主绑定时由泵自行维护。
    fn health_handle(&self) -> Option<std::sync::Arc<crate::event_v2::BusHealth>> {
        None
    }

    /// 接收下一条事件。
    async fn recv(&mut self) -> Result<EventMessage, SubscriptionError>;

    /// 非阻塞取一条事件（空返回 `None`；用于事件源结束后排干在途事件）。
    fn try_recv(&mut self) -> Result<Option<EventMessage>, SubscriptionError>;
}

/// 后台任务完成通知（注入到主 agent 消息流中）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BackgroundTaskResult {
    pub task_id: String,
    pub agent_name: String,
    pub prompt_summary: String,
    pub success: bool,
    pub output: String,
    pub tool_calls_count: usize,
    pub duration_ms: u64,
    /// 后台任务是否因超时被终止（进程组已终止，逃逸子进程可能存活）
    #[serde(default)]
    pub timed_out: bool,
    /// SQLite child thread ID（uuid7），用于 TUI 聚焦时 load_messages
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_thread_id: Option<String>,
    /// Safe child failure facts retained for the parent model and ACP
    /// projections. Raw child errors never enter this DTO.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_failure: Option<crate::error::SafeSubagentFailure>,
    /// Durable stdout/stderr references for shell tasks. The DTO contains
    /// evidence only; file I/O remains in the Agent shell collector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_output: Option<Box<ShellOutput>>,
}

/// Typed evidence for a shell's durable output files.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ShellOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_path: Option<String>,
    /// True only when both files were created and all pipe reads/writes ended
    /// without an observed error.
    #[serde(default)]
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Exit code is absent for signal termination or an unknown wait failure;
    /// it must never be guessed from the success flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}

/// `abandon_external` 写入 `output` 的放弃标记（owner 不可观测，终态未解析）。
///
/// 见 `peri-agent/src/agent/async_tasks/manager.rs::abandon_external`。
const UNRESOLVED_OUTPUT_MARKER: &str = "abandoned as unresolved";
/// 取消/中断收尾写入 `output` 的标记。
///
/// - shell：`settle_completed` 的取消清理；
/// - subagent：`background.rs` 的 `LoopResult::Interrupted`。
const CANCELLED_OUTPUT_MARKERS: &[&str] = &[
    "Shell command cancelled",
    "Background sub-agent was interrupted",
];

/// 命令/提示摘要上界（字符数）。超出时截断并显式标注。
const NOTIFICATION_SUMMARY_LIMIT: usize = 200;
/// 诊断上界（字符数）。超出时截断并显式标注。
const NOTIFICATION_DIAGNOSTIC_LIMIT: usize = 400;
/// 后台子代理报告注入父会话的正文上限（tokens，按 chars/4 估算）。
///
/// 固定在单步工具预算上限以下，避免完成提醒绕开单步工具预算把父会话一次推回
/// 压缩阈值；完整报告仍保留在子线程中，可经 `resume` 取回。
const NOTIFICATION_REPORT_MAX_TOKENS: usize = 4_000;

impl BackgroundTaskResult {
    /// 终态标签：通知正文与提醒标题的单一权威。
    ///
    /// 映射顺序固定，避免失败/超时被投影成成功：
    /// `success && !timed_out` → `succeeded`；显式放弃标记 → `unresolved`；
    /// `timed_out` → `timed_out`；显式取消标记 → `cancelled`；其余 → `failed`。
    /// 取消收尾不携带 `timed_out`，因此取消标记在超时判定之后仍能命中。
    ///
    /// 本 DTO 尚无显式终态字段：`unresolved`（外部 owner 不可观测后放弃）与
    /// `cancelled`（用户取消后的收尾）由 peri-agent 的终态产出点写入 `output`。
    /// 这里只投影这两个既有标记；DTO 增加显式终态字段后删除标记匹配。
    pub fn outcome_label(&self) -> &'static str {
        if self.success && !self.timed_out {
            return "succeeded";
        }
        if self.output.contains(UNRESOLVED_OUTPUT_MARKER) {
            return "unresolved";
        }
        if self.timed_out {
            return "timed_out";
        }
        if CANCELLED_OUTPUT_MARKERS
            .iter()
            .any(|marker| self.output.contains(marker))
        {
            return "cancelled";
        }
        "failed"
    }

    /// 格式化为注入到 LLM 消息流的自足通知文本。
    ///
    /// 关联线索不依赖原始启动工具调用仍在上下文：完整公开 `task_id`、有界命令
    /// 摘要、终态、已知 `exit_code`、stdout/stderr 引用全部内联。完整 ID、状态、
    /// 已知退出码与输出引用不截断；命令和诊断过长时截断并标注。
    pub fn to_notification(&self) -> String {
        let state = self.outcome_label();
        let mut text = String::from("后台任务结果");
        text.push_str(&format!("\ntask_id: {}", self.task_id));
        text.push_str(&format!("\nagent: {}", self.agent_name));
        if self.is_shell_task() {
            text.push_str(&format!(
                "\ncommand: {}",
                bounded_notification_field(&self.prompt_summary, NOTIFICATION_SUMMARY_LIMIT)
            ));
        }
        text.push_str(&format!("\nstate: {state}"));
        text.push_str(&format!("\nexit_code: {}", self.exit_code_label()));
        text.push_str(&format!("\nstdout: {}", self.stdout_reference()));
        text.push_str(&format!("\nstderr: {}", self.stderr_reference()));
        if let Some(diagnostic) = self.notification_diagnostic(state) {
            text.push_str(&format!("\ndiagnostic: {diagnostic}"));
        }
        if let Some(shell) = &self.shell_output {
            if shell.complete {
                // 指引指代 builtin 文件工具时必须用**模型面名字**（裸名已无提供面）；
                // 查表未命中的兜底不含工具名，不得回落到裸名。
                let read_lead = crate::builtin_mcp::model_tool_name_of("workspace", "Read")
                    .map_or("请按需读取输出文件".to_string(), |name| {
                        format!("请使用 `{name}` 工具按需读取")
                    });
                text.push_str(&format!(
                    "\n完整输出已保存到文件系统。需要检查结果时，{read_lead}；大文件分段读取。"
                ));
            } else {
                text.push_str("\n输出文件不完整或不可用，请检查文件路径和错误信息后再读取。");
            }
        } else if self.success {
            // 非 shell 任务（subagent 等）没有输出文件，结果正文是唯一交付。
            text.push_str("\nresult:\n");
            text.push_str(&self.notification_result_report());
        }
        // child_thread_id 存在时追加恢复提示行：
        // 主 agent 从 bg 完成/失败通知中得知被中断的 subagent 可凭 thread_id 恢复
        if let Some(id) = &self.child_thread_id {
            text.push_str(&format!(
                "\nchild_thread_id: {} (resume with Agent(resume_thread_id: {}))",
                id, id
            ));
        }
        if let Some(failure) = &self.subagent_failure {
            text.push_str("\nmodel-visible failure facts:\n");
            text.push_str(&failure.render_model_summary());
        }
        text
    }

    fn notification_result_report(&self) -> String {
        let max_chars = NOTIFICATION_REPORT_MAX_TOKENS.saturating_mul(4);
        let total_chars = self.output.chars().count();
        let Some(child_thread_id) = self.child_thread_id.as_deref() else {
            return self.output.clone();
        };
        if total_chars <= max_chars {
            return self.output.clone();
        }
        let total_tokens = total_chars.div_ceil(4);
        // 预留标记的最大字符长度（数字按 total_tokens 的最坏位数估算）。
        let marker_probe = format!(
            "\n\n[Report truncated for the parent context budget: showed 0/{total_tokens} tokens (head and tail); full report remains in the child thread, resume with Agent(resume_thread_id: {child_thread_id}) if omitted details are needed.]\n\n"
        );
        let marker_budget = marker_probe.chars().count().saturating_add(16);
        let keep_chars = max_chars.saturating_sub(marker_budget);
        let head_chars = keep_chars.saturating_mul(3) / 4;
        let tail_chars = keep_chars.saturating_sub(head_chars);
        let head: String = self.output.chars().take(head_chars).collect();
        let tail: String = self
            .output
            .chars()
            .rev()
            .take(tail_chars)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let shown_tokens = (head_chars + tail_chars).div_ceil(4);
        format!(
            "{head}\n\n[Report truncated for the parent context budget: showed {shown_tokens}/{total_tokens} tokens (head and tail); full report remains in the child thread, resume with Agent(resume_thread_id: {child_thread_id}) if omitted details are needed.]\n\n{tail}"
        )
    }

    fn is_shell_task(&self) -> bool {
        self.shell_output.is_some() || self.agent_name == "bg-shell"
    }

    fn exit_code_label(&self) -> String {
        // `None` 表示信号终止或等待失败；绝不从 success 反推数值。
        self.shell_output
            .as_ref()
            .and_then(|shell| shell.exit_code)
            .map_or_else(|| "unknown".to_string(), |code| code.to_string())
    }

    fn stdout_reference(&self) -> &str {
        self.shell_output
            .as_ref()
            .and_then(|shell| shell.stdout_path.as_deref())
            .unwrap_or("unknown")
    }

    fn stderr_reference(&self) -> &str {
        self.shell_output
            .as_ref()
            .and_then(|shell| shell.stderr_path.as_deref())
            .unwrap_or("unknown")
    }

    fn notification_diagnostic(&self, state: &str) -> Option<String> {
        let mut parts = Vec::new();
        match state {
            "unresolved" => parts.push(
                "结果未知：任务终态不可观测，远端副作用未知；不要假定远端已停止，需要时直接检查 owner。"
                    .to_string(),
            ),
            "cancelled" => parts.push("任务已取消，未按正常完成交付。".to_string()),
            "timed_out" if self.shell_output.is_some() => parts
                .push("超时被终止；进程组已终止，逃逸子进程可能存活。".to_string()),
            "timed_out" => parts.push("任务超时终止。".to_string()),
            "failed" => {
                if self.shell_output.is_some() {
                    // shell 输出只留在文件：正文重复原文会突破通知大小边界，
                    // 也违背“通知只携带状态/命令/输出位置”的约束。
                    parts.push("任务失败；请结合 exit_code 与 stderr 输出文件诊断。".to_string());
                } else {
                    parts.push(bounded_notification_field(
                        &self.output,
                        NOTIFICATION_DIAGNOSTIC_LIMIT,
                    ));
                }
            }
            _ => {}
        }
        if let Some(error) = self
            .shell_output
            .as_ref()
            .and_then(|shell| shell.error.as_deref())
        {
            parts.push(format!(
                "落盘诊断：{}",
                bounded_notification_field(error, NOTIFICATION_DIAGNOSTIC_LIMIT)
            ));
        }
        (!parts.is_empty()).then(|| parts.join("；"))
    }
}

/// 单行化并按字符数截断字段；空值显示 `unknown`，截断显式标注。
fn bounded_notification_field(text: &str, limit: usize) -> String {
    let normalized = text.replace(['\r', '\n'], " ");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    let mut bounded: String = trimmed.chars().take(limit).collect();
    bounded.push_str("…[truncated]");
    bounded
}

/// Compact 保留的文件信息摘要
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CompactFileInfo {
    pub path: String,
    pub lines: usize,
}

#[cfg(test)]
#[path = "event_background_result_test.rs"]
mod tests;

/// Todo 列表条目（用于 ExecutorEvent::TodoUpdate）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct TodoEntry {
    pub content: String,
    #[serde(
        default,
        rename = "activeForm",
        skip_serializing_if = "Option::is_none"
    )]
    pub active_form: Option<String>,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// Workflow 进度更新载荷（从 WorkflowRunner 推送到 TUI）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkflowProgressPayload {
    /// Run ID (UUID v7)
    pub run_id: String,
    /// Workflow 名称
    pub workflow_name: String,
    /// 事件类型（run_started / phase_started / phase_done / agent_started / agent_progress / agent_done / run_done）
    pub event_type: String,
    /// Agent ID（仅 agent_* 事件有值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<u64>,
    /// Phase 名称（仅 phase_* 事件有值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Agent 标签
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Agent 状态（started/progress/done/dead/skipped）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_status: Option<String>,
    /// Token 计数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_count: Option<u64>,
    /// 工具调用计数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u64>,
    /// Run 状态（completed/failed/killed）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_status: Option<String>,
    /// 日志消息
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// ReAct 循环 4 阶段
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Compact,
    Receive,
    Reason,
    Act,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Done,
    Skipped,
    Error,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Done,
    Interrupted,
    Error,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttemptErrorKind {
    Interrupted,
    Timeout,
    Internal,
    LlmFailure,
    ToolFailure,
    RateLimit,
    MaxIterations,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompactStrategy {
    Async,
    /// 跳过 compact（cache-aware delay 或预算充足）
    Skip,
    Micro,
    Full,
    Smart,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompactTrigger {
    /// Missing trigger fields in older events default to automatic compaction.
    #[default]
    Auto,
    Manual,
}

fn default_compact_strategy() -> CompactStrategy {
    CompactStrategy::Async
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompactThreshold {
    Micro,
    Full,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareHook {
    BeforeInput,
    BeforeReasonCatalog,
    BeforeToolsBatch,
    AfterTool,
    AfterToolsBatch,
    AfterAgent,
}

/// Agent 执行过程中的增量事件（v1 协议化载体）
///
/// 历史名 `AgentEvent`，因与 `peri-tui::app::events::AgentEvent` 同名造成歧义，
/// 重命名为 `ExecutorEvent`（更准确地反映其作为 executor 层事件类型的角色）。
/// serde tag/content 序列化不含 enum 名，wire format 零变化。
///
/// **v1 中间态已退役**（批 2「v1-retire」）：Agent 层事件发射统一 v2 形态
/// （`event_v2` 三层事件，ObserveEvent 身份透传）；本类型仅保留为 ACP 协议
/// 序列化面需要的最小映射载体——由 `event_v2::*_event_to_executor` 从 v2 事件
/// 转换后经 `EventSink`/`map_event` 协议化（SessionUpdate / AcpEvent），
/// wire format 保持不变。不承载 peri-agent 内部业务事件发射。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ExecutorEvent {
    /// Runtime provenance around a child display event; never stored in transcript.
    Originated(Box<OriginatedExecutorEvent>),
    /// Mailbox 执行身份已建立，用于客户端交互生命周期准入。
    UserInputRunStarted {
        generation: String,
        request_id: String,
    },
    /// 来自 Agent mailbox 的会话队列投影。
    UserInputQueueChanged(crate::session::UserInputQueueSnapshot),
    /// 已进入 transcript 的真实用户输入，稳定身份供既有聊天投影去重。
    UserInputDelivered {
        generation: String,
        input_id: String,
        content: crate::messages::MessageContent,
    },
    /// Canonical System Reminder display payload; trusted provenance is never serialized.
    ///
    /// `source_agent_id` 为转发展示归属：Some 表示该提醒来自子 Agent 运行、经父会话
    /// 转发展示；只影响客户端展示标注，不代表消费方变化。
    SystemReminder {
        reminder: crate::system_reminder::SystemReminder,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_agent_id: Option<String>,
    },
    /// 系统级通知文本（MCP 上下线、连接状态变化等），经 peri/agent_event
    /// 通道送达 TUI 显示为 system-notification 通知。
    ///
    /// 由 middlewares（如 McpMiddleware）通过 session 级事件发送端注入；
    /// level 取值与 TUI `SystemNotification.level` 一致（info/warn/error）。
    SystemNotification {
        text: String,
        #[serde(default)]
        level: String,
    },
    /// MCP OAuth 授权需要用户交互（展示授权 URL / 弹 popup）。
    ///
    /// 由 McpClientPool 授权流程（`OAuthFlowManager`）经 host 装配面事件
    /// 回调产生，经 peri/agent_event 通道送达 TUI 打开 OAuthPopup。
    OauthNeeded {
        server_name: String,
        auth_url: String,
    },
    /// MCP OAuth 授权完成（服务器已成功重连或恢复凭证）。
    OauthCompleted { server_name: String },
    /// MCP OAuth 授权失败/取消/超时。
    OauthFailed { server_name: String, error: String },
    /// AI 推理内容（reasoning/思考过程），携带所属 AI 消息的 message_id
    AiReasoning {
        message_id: crate::messages::MessageId,
        text: String,
        source_agent_id: Option<String>,
    },
    /// LLM 输出最终文字（非流式，整段答案），携带所属 AI 消息的 message_id
    TextChunk {
        message_id: crate::messages::MessageId,
        chunk: String,
        source_agent_id: Option<String>,
    },
    /// 工具调用开始（工具名 + 参数），携带所属 AI 消息的 message_id
    ToolStart {
        /// v1 兼容身份：工具事件沿用 `attempt_id` 派生值。
        message_id: crate::messages::MessageId,
        /// 真实所属 assistant 消息身份（与 `message_id` 的 turn 语义区分）。
        ///
        /// 由 Agent 发射点在知道所属 assistant 消息时填充；旧客户端/旧事件缺失
        /// 该字段时按 `None` 解析，消费方不得回退为 `message_id` 冒充消息归属。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_message_id: Option<crate::messages::MessageId>,
        /// origin 是否可回读（三态语义同 v2 `RenderEvent::ToolStarted`）。
        ///
        /// `Some(true)` 已持久化可回读；`Some(false)` 确认无持久 origin（嵌套
        /// 执行），消费方不得回退；`None` 为旧载荷，语义未知。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_readable: Option<bool>,
        tool_call_id: String,
        name: String,
        input: serde_json::Value,
        source_agent_id: Option<String>,
    },
    /// 工具调用结束（结果或错误），携带所属 AI 消息的 message_id
    ToolEnd {
        message_id: crate::messages::MessageId,
        tool_call_id: String,
        name: String,
        output: String,
        is_error: bool,
        /// 工具结果携带的图片（ACP 标准 content 块来源）；旧事件缺省为空。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<crate::tools::ToolImage>,
        source_agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_failure: Option<crate::error::SafeSubagentFailure>,
    },
    /// 状态快照（含完整的消息历史），用于持久化和断点续跑
    StateSnapshot(Vec<crate::messages::BaseMessage>),
    /// 单次 ReAct 迭代提交信号（v2）
    ///
    /// 由 v2 stages 在每次 Act 阶段结束时通过 `RenderEvent::StepCommitted` 触发，
    /// mapper_v2 将 `finalized_messages` 透传为本变体的 `messages` 字段。
    ///
    /// TUI 据此调用 `MessagePipeline::commit_iteration(messages)` 同步规范状态，
    /// 避免 Render 事件流自洽重建 transcript 时多迭代文本/工具顺序错乱。
    StepCommitted {
        /// 当前 transcript 的可见消息全量快照。
        ///
        /// Arc 共享引用——Clone ExecutorEvent 时为浅拷贝（引用计数 +1），
        /// 避免事件管道多级转发时的全量深拷贝（与 `LlmCallStart.messages`
        /// 同一模式）。serde 序列化结果与 `Vec<BaseMessage>` 完全一致。
        messages: std::sync::Arc<Vec<crate::messages::BaseMessage>>,
        /// 当前 ReAct 步数
        steps: usize,
    },
    /// 轻量级状态快照元数据（v2 路径专用）
    ///
    /// v2 `StateEvent::StateSnapshot` 不携带消息历史（设计上避免 transcript 锁开销），
    /// mapper_v2 将其映射为本变体。TUI 据此区分「元数据快照」与「完整快照」：
    /// 收到 `StateSnapshotMeta` 时**不应**清空 `MessagePipeline::completed`，
    /// 仅用于刷新上下文使用率、步数等元数据。
    StateSnapshotMeta {
        /// 当前可见消息数（transcript.read().len()）
        message_count: usize,
        /// 累计 token 数（来自 token_tracker，v2 暂为 0）
        total_tokens: u64,
        /// 当前 ReAct 步数
        current_step: usize,
        /// 连续工具失败次数
        consecutive_failures: u32,
        /// 上下文窗口使用率（0.0-1.0），None 表示无 context_budget
        budget_pct: Option<f64>,
        /// 上下文窗口总量（ContextBudget.context_window），None 表示无配置
        context_total_tokens: Option<u64>,
    },
    /// 当前 session 的 Goal 详情投影。
    GoalSnapshot {
        objective: Option<String>,
        status: Option<crate::goal::GoalStatus>,
        token_budget: Option<u64>,
        tokens_used: u64,
        time_used_seconds: u64,
        continuation_count: u64,
        blocked_reason: Option<String>,
    },
    /// 增量消息（BaseMessage），持久化和遥测的最小数据单元
    MessageAdded(crate::messages::BaseMessage),
    /// Turn 已挂起等待异步事件（bg agent/cron/workflow）。
    ///
    /// v2 `RenderEvent::AttemptSuspended` 经协议映射（`event_v2::render_event_to_executor`）
    /// 转换为本变体；TUI 收到后归档 current_turn、停止 loading spinner。
    ///
    /// `attempt_id` / `agent_id` 为 v2 事件透传的身份字段（v1 其余变体无身份字段，
    /// 本变体为 TUI 挂起信号的最小身份载体）。
    AttemptSuspended {
        attempt_id: String,
        agent_id: String,
    },
    /// LLM 调用开始（携带完整 input messages 快照 + 工具定义，用于 Langfuse Generation）
    LlmCallStart {
        step: usize,
        /// Arc 共享引用——Clone ExecutorEvent 时为浅拷贝（引用计数 +1），不产生独立副本
        messages: std::sync::Arc<Vec<crate::messages::BaseMessage>>,
        tools: Vec<crate::tools::ToolDefinition>,
    },
    /// LLM Provider 实际请求体（raw body），紧随 [`Self::LlmCallStart`] 之后 emit。
    ///
    /// 用于 Langfuse Generation input：携带 Provider-native 完整请求体（含正确工具
    /// 格式与 system 位置）。tracer 在 `on_llm_start` 建 generation_data 缓存后写入
    /// `raw_body` 字段；`on_llm_end` 时优先用 raw_body，fallback 到 messages+tools
    /// 抽象序列化。`Arc<Value>` 浅拷贝，跨多层转发不重复 clone 大 JSON。
    LlmRequestPayload {
        step: usize,
        body: std::sync::Arc<serde_json::Value>,
    },
    /// LLM 调用结束（携带模型名、输出文本、token 使用量）
    LlmCallEnd {
        step: usize,
        model: String,
        output: String,
        usage: Option<peri_model::TokenUsage>,
        /// LLM 响应停止原因（None 表示 LLM 调用失败/异常）
        stop_reason: Option<peri_model::StopReason>,
        /// Provider 请求 ID（迁移后从 TokenUsage 提升为事件字段，避免随 usage 丢失）
        request_id: Option<String>,
        /// 辅助 agent 身份。主 agent 为 None；子 agent/workflow 在转发边界注入。
        source_agent_id: Option<String>,
    },
    /// 上下文窗口使用警告（阈值触发时发出）
    ContextWarning {
        used_tokens: u64,
        total_tokens: u64,
        percentage: f64,
    },
    /// LLM 调用重试中
    LlmRetrying {
        attempt: usize,
        max_attempts: usize,
        delay_ms: u64,
        error: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diagnostic: Option<crate::error::SafeModelErrorDiagnostic>,
    },
    /// 后台 agent 任务完成（TUI 使用，用于空闲时通知）
    BackgroundTaskCompleted(BackgroundTaskResult),
    /// 子 agent 开始执行
    SubagentStarted {
        agent_name: String,
        /// 唯一实例标识符（用于并发同类型 SubAgent 路由）
        instance_id: String,
        /// 是否为后台模式（run_in_background）
        is_background: bool,
        /// 发起本次子 agent 的父 Agent 工具调用 id（tool_call_id）。
        ///
        /// 由父侧持久化 `InvocationIntent.tool_call_id` 透传（`ObserveEvent::SubagentStart`
        /// 同名字段）；消费方按它把子分组与父 Agent 工具卡片精确配对，不依赖
        /// 事件到达顺序。None = 发起路径没有工具调用上下文（/bg 等）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_call_id: Option<String>,
    },
    /// 子 agent 执行完成
    SubagentStopped {
        agent_name: String,
        result: String,
        is_error: bool,
        /// 唯一实例标识符
        instance_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_failure: Option<crate::error::SafeSubagentFailure>,
    },
    /// 后台异步摘要已调度成功并开始生成（与发布阶段 CompactStarted 区分）
    CompactScheduled {
        /// 所属 Turn ID
        attempt_id: String,
        /// 触发压缩的 Agent ID
        agent_id: String,
        /// 当前 ReAct 步数
        step: usize,
        /// 压缩策略
        strategy: CompactStrategy,
        /// 压缩触发方式
        trigger: CompactTrigger,
    },
    /// 上下文压缩开始（进入提交发布阶段）
    CompactStarted {
        /// 所属 Turn ID
        attempt_id: String,
        /// 触发压缩的 Agent ID
        agent_id: String,
        /// 当前 ReAct 步数
        step: usize,
        /// 压缩策略
        strategy: CompactStrategy,
        /// 压缩触发方式
        trigger: CompactTrigger,
    },
    /// 上下文压缩未提交结束（失败/取消/延后），关闭客户端的压缩中状态
    CompactEnded {
        /// 实际采用的压缩策略
        strategy: CompactStrategy,
        /// 结束语义（Failed / Interrupted / Deferred 等）
        outcome: crate::compact::CompactOutcome,
    },
    /// 上下文压缩完成（状态重建信号 + TUI 展示信息）
    CompactCompleted {
        /// 摘要文本。旧版仅投影事件可能为空。
        summary: String,
        /// 发布后的有效消息列表，供展示端重建视图。
        messages: Vec<crate::messages::BaseMessage>,
        /// 当前执行自动触发，Manual 仅用于历史事件。
        #[serde(default)]
        trigger: CompactTrigger,
        /// 实际采用的压缩策略。
        #[serde(default = "default_compact_strategy")]
        strategy: CompactStrategy,
        /// 被压缩或投影的消息数量。
        #[serde(default)]
        affected_count: usize,
        /// 压缩前估算与刷新后估算之差（不虚报回落时可为 0）。
        #[serde(default)]
        estimated_tokens_saved: u64,
        /// 刷新后的压缩后估算 token 数（用于完成时立即刷新上下文占用展示）。
        #[serde(default)]
        estimated_tokens_after: u64,
        /// 压缩完成时从有效消息中提取的文件信息。
        #[serde(default)]
        files: Vec<CompactFileInfo>,
        /// 压缩完成时从有效消息中提取的 Skill 名称。
        #[serde(default)]
        skills: Vec<String>,
    },
    /// 对话回退完成（rewind 命令，移除目标用户消息及其之后的所有消息）
    RewindCompleted {
        /// 摘要文本（如"已回滚 N 条消息"）
        summary: String,
        /// 回退后的新消息列表（目标消息之前，不含目标本身）
        messages: Vec<crate::messages::BaseMessage>,
    },
    /// Agent 执行失败（LLM API 错误等致命错误，TUI 显示红色 SystemNote）
    AgentExecutionFailed { message: String },
    /// Todo 列表更新
    TodoUpdate(Vec<TodoEntry>),

    /// 后台 agent 工具调用进度通知（轻量级，仅用于 TUI bg_agent_bar 实时计数）
    BgToolStep { child_thread_id: String },
    /// Workflow 进度更新（WorkflowRunner 发出，TUI 消费渲染面板）
    WorkflowProgress(WorkflowProgressPayload),
    // ── langfuse v2：会话/Turn 生命周期 ──
    SessionStarted {
        session_id: String,
        frozen_summary: serde_json::Value,
    },
    AttemptStarted {
        attempt_id: String,
        session_id: String,
    },
    AttemptEnded {
        attempt_id: String,
        session_id: String,
        status: AttemptStatus,
        error_kind: Option<AttemptErrorKind>,
    },
    // ── langfuse v2：中间件链 ──
    MiddlewareStarted {
        attempt_id: String,
        mw_name: String,
        hook: MiddlewareHook,
    },
    MiddlewareEnded {
        attempt_id: String,
        mw_name: String,
        hook: MiddlewareHook,
        status: StageStatus,
        error: Option<String>,
    },
    // ── langfuse v2：Compact ──
    BudgetThresholdHit {
        attempt_id: String,
        threshold: CompactThreshold,
        current_pct: f64,
        tokens_in: u64,
        tokens_out: u64,
    },
    // ── langfuse v2：Act / Workflow ──
    WorkflowStarted {
        attempt_id: String,
        workflow_id: String,
        plan_summary: String,
    },
    WorkflowEnded {
        attempt_id: String,
        workflow_id: String,
        agents_spawned: usize,
        tool_calls: usize,
    },
    /// 后台任务注册表状态事件（事件三层化载体）。
    ///
    /// Agent 层 `BackgroundTaskRegistry` 的状态变化（Started/Completed/Cancelled）
    /// 经本变体进入事件链（发射点统一经 `Controller::publish_event` 补打身份），
    /// ACP 订阅端解包映射回 `bg-task-*` unstable 事件协议化（TUI bg 面板
    /// 协议面不变）；`map_event` 无 SessionUpdate 输出。
    BgRegistryEvent(crate::tasks::BgRegistryEvent),
    /// 命令执行反馈（Phase 1 `CommandFeedback` 载荷，无 v2 等价物，
    /// 功能载体事件，经 peri/agent_event 通道送达 TUI 通知条）。
    CommandFeedback(crate::command::CommandFeedback),
}

/// 协议化前事件载体：canonical envelope（身份，Runtime 补打后）+ v1 payload。
///
/// 事件三层化（3.0 M-event-chain）的出口载体：
/// - 发射点（Agent EventBus 消费侧）构造 [`crate::runtime::UnstampedEvent`]
///   身份与 v1 payload（[`ExecutorEvent`]），经 `Controller::publish_event`
///   统一发射——Controller 经 Runtime 补打 `session_id` / `session_seq` 后
///   广播到订阅者
/// - ACP 协议化消费侧（`Controller::subscribe`）
///   接收本载体，按 `envelope.session_id` 过滤后做 v1 协议化映射
///
/// `event` 为 `Option`：会话销毁路径（`Controller::destroy_session`）drain 出的
/// 事件只有身份无 payload（`None`）；业务发射点事件为 `Some`。
#[derive(Debug, Clone)]
pub struct EventMessage {
    /// 身份（session_id/session_epoch/attempt_id/agent_id/session_seq/delivery_class）。
    pub envelope: crate::identity::EventEnvelope,
    /// v1 事件 payload（销毁 drain 的身份事件为 `None`）。
    pub event: Option<ExecutorEvent>,
}

impl EventMessage {
    /// 构造协议化前事件载体。
    #[must_use]
    pub fn new(envelope: crate::identity::EventEnvelope, event: Option<ExecutorEvent>) -> Self {
        Self { envelope, event }
    }
}

/// 事件回调 trait（应用层实现）
///
/// 在 Agent 执行过程中，关键节点会调用 `on_event`。
/// 实现者通过 `mpsc::Sender` 等机制将事件转发给 UI 层。
pub trait AgentEventHandler: Send + Sync {
    fn on_event(&self, event: ExecutorEvent);
}

/// 函数闭包适配器 —— 方便快速实现 `AgentEventHandler`
///
/// # 示例
/// ```rust,ignore
/// let tx = tx.clone();
/// let handler = FnEventHandler(move |event| {
///     let _ = tx.try_send(event);
/// });
/// executor.with_event_handler(Arc::new(handler))
/// ```
pub struct FnEventHandler<F>(pub F)
where
    F: Fn(ExecutorEvent) + Send + Sync;

impl<F> AgentEventHandler for FnEventHandler<F>
where
    F: Fn(ExecutorEvent) + Send + Sync,
{
    fn on_event(&self, event: ExecutorEvent) {
        (self.0)(event)
    }
}
