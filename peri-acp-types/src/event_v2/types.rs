//! 三层事件载荷与身份提取；枚举本身不持有发送端或执行状态。

use crate::error::SafeSubagentFailure;
use crate::event::ExecutorEvent;
use crate::identity::AgentId;
use crate::identity::AttemptId;
use crate::messages::BaseMessage;
use serde::{Deserialize, Serialize};
use std::fmt;

// ─── AttemptErrorReason ──────────────────────────────────────────────────────────

/// Turn 中止原因
///
/// 用于 `ObserveEvent::AttemptError`，标识 turn 非正常结束的根因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptErrorReason {
    /// 用户主动中断（cancel token 触发）
    Interrupted,
    /// 执行超时
    Timeout,
    /// LLM 调用失败（非重试可恢复）
    LlmFailure,
    /// 工具执行失败
    ToolFailure,
    /// LLM 速率限制（重试耗尽）
    RateLimit,
    /// 达到最大迭代次数
    MaxIterations,
}

impl fmt::Display for AttemptErrorReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted => write!(f, "interrupted"),
            Self::Timeout => write!(f, "timeout"),
            Self::LlmFailure => write!(f, "llm_failure"),
            Self::ToolFailure => write!(f, "tool_failure"),
            Self::RateLimit => write!(f, "rate_limit"),
            Self::MaxIterations => write!(f, "max_iterations"),
        }
    }
}

// ─── RenderEvent（渲染层 — critical 同步） ────────────────────────────────────

/// 渲染层事件 — TUI / 门户消费，驱动实时 UI 更新
///
/// critical 通道有界，满时降级丢弃。所有变体强制携带 `attempt_id` 和 `agent_id`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RenderEvent {
    /// Execution is awaiting asynchronous work; its owner remains alive.
    /// Ordered before subsequent output, which resumes the loading projection.
    AttemptSuspended {
        attempt_id: AttemptId,
        agent_id: AgentId,
    },
    /// 用户输入已进入 canonical transcript，与后续 assistant 输出保持 FIFO。
    UserInputDelivered {
        attempt_id: AttemptId,
        agent_id: AgentId,
        generation: String,
        input_id: String,
        content: crate::messages::MessageContent,
    },
    /// LLM 输出文本块（流式，可能拆分为多次）
    ///
    /// `message_id`：所属 AI 消息的稳定 ID（一次 LLM 调用的 assistant 输出）。
    /// 同一消息的所有 chunk 共享该 ID；变化即新消息——TUI 据此做段边界与
    /// 推理结束推断（ACP 标准 messageId 语义）。
    TextChunk {
        attempt_id: AttemptId,
        agent_id: AgentId,
        message_id: crate::messages::MessageId,
        chunk: String,
    },
    /// LLM 推理/思考过程（thinking/reasoning）
    ///
    /// `message_id` 语义同 `TextChunk`：与同消息的文本块共享同一 ID。
    ThinkingChunk {
        attempt_id: AttemptId,
        agent_id: AgentId,
        message_id: crate::messages::MessageId,
        chunk: String,
    },
    /// 工具调用开始
    ToolStarted {
        attempt_id: AttemptId,
        agent_id: AgentId,
        tool_call_id: String,
        name: String,
        input: serde_json::Value,
        /// 该工具调用所属 assistant 消息的稳定身份。
        ///
        /// 与 `attempt_id` 区分：同一 turn 可包含多次 LLM 调用（多条 assistant
        /// 消息）。纯工具响应轮次没有文本/推理 chunk 提供消息边界，只有发射点
        /// 知道真实所属消息，故必须显式携带。`None` 表示发射点不可知（例如嵌套
        /// 执行入口），消费方不得用 `attempt_id` 冒充。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_message_id: Option<crate::messages::MessageId>,
        /// 发射点对 `origin_message_id` 可回读性的确认（wire 三态）。
        ///
        /// - `Some(true)`：origin 是已持久化、可由历史页回读的消息；
        /// - `Some(false)`：发射点确认没有可回读的持久 origin（如嵌套执行），
        ///   消费方不得回退到当前流式消息或其他身份；
        /// - `None`：旧服务端/旧事件，语义未知，消费方维持原有启发式回退。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_readable: Option<bool>,
    },
    /// 工具调用结束
    ///
    /// `output` 携带工具输出文本（成功）或错误信息（失败）。与 v1
    /// `ExecutorEvent::ToolEnd` 字段对齐，便于 共享协议映射 透传到 TUI。
    ToolEnded {
        attempt_id: AttemptId,
        agent_id: AgentId,
        tool_call_id: String,
        name: String,
        output: String,
        is_error: bool,
        /// 工具结果携带的图片（展示面投影；旧事件缺省为空）。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<crate::tools::ToolImage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_failure: Option<SafeSubagentFailure>,
    },
    /// 上下文窗口预算警告
    BudgetWarning {
        attempt_id: AttemptId,
        agent_id: AgentId,
        used_tokens: u64,
        total_tokens: u64,
        percentage: f64,
    },
    /// HITL 审批等待中（暂停循环等待用户响应）
    HitlPending {
        attempt_id: AttemptId,
        agent_id: AgentId,
        tool_call_id: String,
        tool_name: String,
    },
    /// 单次 ReAct 迭代结束（每次 Act 阶段完成时 emit，包括工具路径与最终回答路径）
    ///
    /// `finalized_messages` 携带当前 transcript 的可见消息快照（Arc 浅克隆），
    /// 让消费方（TUI）能精确同步规范状态——避免依赖 Render 事件流自洽重建
    /// transcript（后者会让多迭代场景下文本被错误地渲染在工具调用之前）。
    ///
    /// **为何在 Render 层？** StepCommitted 必须与同迭代的 TextChunk/ToolStarted/
    /// ToolEnded 保持严格的 FIFO 顺序——否则跨迭代场景下，TUI forwarder 的
    /// biased select! 会优先消费下一迭代的 TextChunk（在 render_rx），把上一
    /// 迭代的 StepCommitted（在 state_rx）拖到后面，导致 partial 混合两轮内容，
    /// 渲染出"新文本在旧工具之前"的顺序错乱。把 StepCommitted 放到 render_tx
    /// 同一通道，FIFO 保证顺序。
    StepCommitted {
        attempt_id: AttemptId,
        agent_id: AgentId,
        steps: usize,
        elapsed_secs: f64,
        finalized_messages: std::sync::Arc<Vec<BaseMessage>>,
    },
}

impl RenderEvent {
    /// 提取 attempt_id
    pub fn attempt_id(&self) -> &AttemptId {
        match self {
            Self::TextChunk { attempt_id, .. }
            | Self::AttemptSuspended { attempt_id, .. }
            | Self::UserInputDelivered { attempt_id, .. }
            | Self::ThinkingChunk { attempt_id, .. }
            | Self::ToolStarted { attempt_id, .. }
            | Self::ToolEnded { attempt_id, .. }
            | Self::BudgetWarning { attempt_id, .. }
            | Self::HitlPending { attempt_id, .. }
            | Self::StepCommitted { attempt_id, .. } => attempt_id,
        }
    }

    /// 提取 agent_id
    pub fn agent_id(&self) -> AgentId {
        match self {
            Self::TextChunk { agent_id, .. }
            | Self::AttemptSuspended { agent_id, .. }
            | Self::UserInputDelivered { agent_id, .. }
            | Self::ThinkingChunk { agent_id, .. }
            | Self::ToolStarted { agent_id, .. }
            | Self::ToolEnded { agent_id, .. }
            | Self::BudgetWarning { agent_id, .. }
            | Self::HitlPending { agent_id, .. }
            | Self::StepCommitted { agent_id, .. } => *agent_id,
        }
    }
}

// ─── StateEvent（状态层 — critical 同步） ──────────────────────────────────────

/// 状态层事件 — 外部状态同步消费
///
/// critical 通道有界，满时降级丢弃。所有变体强制携带 `attempt_id` 和 `agent_id`。
///
/// **注意**：`StepCommitted` 已迁移到 `RenderEvent`（详见 `RenderEvent::StepCommitted`
/// 文档），原因是跨迭代顺序保证需要 FIFO，而 state_tx 与 render_tx 是独立通道，
/// biased select! 无法保证跨通道顺序。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StateEvent {
    /// 已取得执行权，客户端须在 HITL 请求到达前建立本次交互身份。
    UserInputRunStarted {
        attempt_id: AttemptId,
        agent_id: AgentId,
        generation: String,
        request_id: String,
    },
    /// 会话级待发队列投影；正文只允许进入协商过的专用客户端通道。
    UserInputQueueChanged {
        attempt_id: AttemptId,
        agent_id: AgentId,
        snapshot: crate::session::UserInputQueueSnapshot,
    },
    /// Low-frequency protocol display event emitted at the queue→transcript boundary.
    ProtocolEvent {
        attempt_id: AttemptId,
        agent_id: AgentId,
        event: Box<ExecutorEvent>,
    },
    /// 状态快照（轻量级元数据，用于状态同步与 UI 刷新）
    ///
    /// 与 v1 `ExecutorEvent::StateSnapshot(Vec<BaseMessage>)` 不同，v2 快照**不携带**
    /// 完整消息历史——v2 设计上避免在事件中持有 transcript 引用（锁开销 + 拷贝成本）。
    /// 消费方（TUI）如需完整消息，应通过 transcript 通道或 `StateSnapshotMeta` 的
    /// `message_count` 自行决定何时拉取。
    ///
    /// 共享协议映射 将本事件映射为 `ExecutorEvent::StateSnapshotMeta`（而非 v1
    /// `StateSnapshot(Vec<BaseMessage>)`），TUI 据此区分「元数据快照」与「完整快照」，
    /// 避免空消息列表误清空 `MessagePipeline::completed`。
    StateSnapshot {
        attempt_id: AttemptId,
        agent_id: AgentId,
        message_count: usize,
        total_tokens: u64,
        /// 当前 ReAct 步数（ctx.turn.current_step()）
        current_step: usize,
        /// 连续工具失败次数（StageContext.consecutive_failures 快照，不含 compact 失败）
        consecutive_failures: u32,
        /// 上下文窗口使用率（0.0-1.0），None 表示无 context_budget
        budget_pct: Option<f64>,
        /// 上下文窗口总量（ContextBudget.context_window），None 表示无配置
        context_total_tokens: Option<u64>,
    },
    /// 当前 session 的 Goal 详情投影。
    GoalSnapshot {
        attempt_id: AttemptId,
        agent_id: AgentId,
        objective: Option<String>,
        status: Option<crate::goal::GoalStatus>,
        token_budget: Option<u64>,
        tokens_used: u64,
        time_used_seconds: u64,
        continuation_count: u64,
        blocked_reason: Option<String>,
    },
    /// 合成用户消息——由 agent 内部注入的 human message（如 bg agent 完成回调）。
    /// 通过 EventBus → 共享协议映射 → ExecutorEvent::MessageAdded → ACP 映射到
    /// session/update(user_message_chunk) → TUI 用户气泡。
    /// 与 registry event pump 发 unstable-event 方案相比，本路径没有时序竞争窗口：
    /// 消息 emit 与 agent 将 MQ 消息写入 transcript 在同一代码点（End 阶段），
    /// 保证 TUI 气泡位于已于 committed 归档的 turn 之后、当前 turn 之前。
    SyntheticUserMessage {
        attempt_id: AttemptId,
        agent_id: AgentId,
        text: String,
    },
}

impl StateEvent {
    /// 提取 attempt_id
    pub fn attempt_id(&self) -> &AttemptId {
        match self {
            Self::ProtocolEvent { attempt_id, .. }
            | Self::UserInputRunStarted { attempt_id, .. }
            | Self::UserInputQueueChanged { attempt_id, .. }
            | Self::StateSnapshot { attempt_id, .. }
            | Self::GoalSnapshot { attempt_id, .. }
            | Self::SyntheticUserMessage { attempt_id, .. } => attempt_id,
        }
    }

    /// 提取 agent_id
    pub fn agent_id(&self) -> AgentId {
        match self {
            Self::ProtocolEvent { agent_id, .. }
            | Self::UserInputRunStarted { agent_id, .. }
            | Self::UserInputQueueChanged { agent_id, .. }
            | Self::StateSnapshot { agent_id, .. }
            | Self::GoalSnapshot { agent_id, .. }
            | Self::SyntheticUserMessage { agent_id, .. } => *agent_id,
        }
    }
}

// ─── ObserveEvent（观测层 — broadcast） ───────────────────────────────────────

/// 观测层事件 — 遥测 / 持久化消费
///
/// broadcast 通道，允许任意消费者订阅。慢消费者自动跳过。
/// 所有变体强制携带 `attempt_id` 和 `agent_id`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ObserveEvent {
    /// LLM 调用开始
    LlmCallStart {
        attempt_id: AttemptId,
        agent_id: AgentId,
        step: usize,
        /// LLM 输入消息快照（Arc 浅拷贝，与 v1 ExecutorEvent::LlmCallStart.messages 对齐）
        messages: std::sync::Arc<Vec<crate::messages::BaseMessage>>,
        /// 工具定义快照（用于 Langfuse Generation trace input）
        tools: Vec<crate::tools::ToolDefinition>,
    },
    /// LLM 调用结束
    LlmCallEnd {
        attempt_id: AttemptId,
        agent_id: AgentId,
        step: usize,
        model: String,
        /// LLM 输出文本（成功路径：final_answer 或 thought；错误路径：format!("ERROR: {}", e)）
        /// 与 v1 ExecutorEvent::LlmCallEnd.output 对齐，用于 Langfuse Generation 追踪
        output: String,
        /// Provider 本次调用的 token 用量。
        ///
        /// `None` = provider 未返回 usage（不得用 0 占位）；`Some(零值)` =
        /// provider 明确上报零。二者必须保持可区分：把缺失折叠成 0 会让下游
        /// 把「未知」误读成「免费」。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<peri_model::TokenUsage>,
        /// Provider 返回的请求 ID（用于关联日志/遥测；None 表示 Provider 未返回）
        ///
        /// 与 `usage` 独立：provider 可能返回 request_id 但不返回 usage，
        /// 二者不得互相推导或覆盖。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    /// 后台异步摘要任务已调度成功并开始生成。
    ///
    /// 与发布阶段的 [`Self::CompactStarted`] 区分：一次异步压缩先在调度成功时
    /// 发本事件，随后在真正提交发布时发 `CompactStarted`，最终以
    /// `MessagesCompacted` 或 `CompactEnded` 收尾。复用已有在途任务、取消或
    /// 无法选出安全区间时不发本事件。
    CompactScheduled {
        attempt_id: AttemptId,
        agent_id: AgentId,
        step: usize,
        /// 当前策略为 Async，历史事件可携带旧策略。
        strategy: crate::event::CompactStrategy,
    },
    /// Compact 阶段开始（进入提交发布阶段）
    CompactStarted {
        attempt_id: AttemptId,
        agent_id: AgentId,
        step: usize,
        /// 当前策略为 Async，历史事件可携带旧策略。
        strategy: crate::event::CompactStrategy,
    },
    /// Compact 阶段结束（无变更发生的结束路径专用）。
    ///
    /// S1.4：cancel 且未提交变更时不能 emit `MessagesCompacted`（那会误导遥测
    /// 以为压缩发生了），需要独立的结束观测闭合 span。仅"确有压缩变更"的路径
    /// emit `MessagesCompacted`。也可作为后台摘要调度后未提交的终态（失败/取消），
    /// 与 `CompactScheduled` 配对关闭客户端的压缩中状态。
    CompactEnded {
        attempt_id: AttemptId,
        agent_id: AgentId,
        step: usize,
        /// 当前策略为 Async，历史事件可携带旧策略。
        strategy: crate::event::CompactStrategy,
        /// 结束语义（Interrupted = 被取消且未提交变更；Deferred = 收益不足延后）
        outcome: crate::compact::CompactOutcome,
        /// 未提交原因与收益口径；仅 Deferred 携带。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deferral: Option<crate::compact::CompactDeferral>,
    },
    /// 消息被压缩
    MessagesCompacted {
        attempt_id: AttemptId,
        agent_id: AgentId,
        before_count: usize,
        after_count: usize,
        summary: String,
        /// Compact 后的可见消息快照（供 TUI pipeline 重建）
        ///
        /// v2 哲学：transcript 是会话级权威存储，但 TUI 不直接订阅 transcript 变化。
        /// 因此 compact 后必须把 visible_messages 快照随事件传递，让 TUI 通过
        /// `pipeline.clear() + restore_completed(messages)` 完整重建。
        messages: Vec<crate::messages::BaseMessage>,
        /// Re-inject 还原的文件列表（CompactCompleted 事件载荷）
        files: Vec<crate::event::CompactFileInfo>,
        /// Re-inject 还原的 Skill 名称列表
        skills: Vec<String>,
        /// Re-inject 还原的消息（Human/文件/Skills）——已包含在 messages 中，
        /// 此字段仅供调试/遥测，TUI 不直接使用
        re_inject_count: usize,
        /// 当前策略为 Async，历史事件可携带旧策略。
        strategy: crate::event::CompactStrategy,
        /// 受影响的消息数量（v2 compact 操作计数）
        affected_count: usize,
        /// 压缩前估算与刷新后估算之差（estimated_tokens_before.saturating_sub(estimated_tokens_after)）
        estimated_tokens_saved: u64,
        /// 压缩前 tracker 估算 token 数（ContextPressure.estimated_tokens）
        estimated_tokens_before: u64,
        /// 刷新后真实压缩后估算 token 数（含摘要生成期新增内容）
        estimated_tokens_after: u64,
        /// 被修改的消息数量（v2 projection 变更计数）
        changed_messages: usize,
        /// 被修改的字段数量（v2 projection 字段级变更计数）
        changed_fields: usize,
        /// 无操作候选数量（projection 判定无需变更的消息数）
        no_op_candidates: usize,
        /// 历史事件中的升级原因。异步压缩始终为 None。
        full_escalation_reason: Option<crate::compact::FullEscalationReason>,
        /// 压缩前缓存命中率（0.0-1.0）
        cache_hit_rate_before: f64,
        /// Compact 执行的语义结果（MicroApplied / FullApplied / FullFailed / ...）
        outcome: crate::compact::CompactOutcome,
    },
    /// Turn 异常中止
    AttemptError {
        attempt_id: AttemptId,
        agent_id: AgentId,
        reason: AttemptErrorReason,
        message: String,
    },
    /// 子 Agent 开始
    SubagentStart {
        attempt_id: AttemptId,
        agent_id: AgentId,
        child_agent_id: AgentId,
        agent_name: String,
        is_background: bool,
        /// 发起本次子 Agent 的父 Agent 工具调用 id（Agent 工具调用的 tool_call_id）。
        ///
        /// 身份事实源是父侧持久化 `InvocationIntent.tool_call_id`；消费方据此把子 Agent 与
        /// 其父工具卡片精确配对，不再依赖事件到达顺序（并发批次下顺序不可判定）。
        /// None = 发起方未提供（/bg 命令等无工具调用上下文的路径）。
        parent_tool_call_id: Option<String>,
    },
    /// 子 Agent 结束
    SubagentStop {
        attempt_id: AttemptId,
        agent_id: AgentId,
        child_agent_id: AgentId,
        agent_name: String,
        result: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_failure: Option<SafeSubagentFailure>,
    },
    /// LLM Provider 实际请求体（raw body），紧随 [`Self::LlmCallStart`] 之后 emit。
    ///
    /// 用于 Langfuse Generation input：携带 Provider-native 完整请求体（含正确工具
    /// 格式与 system 位置），让 Langfuse UI 上的 input 与 Provider 实际收到的请求体
    /// 完全一致。`Arc<Value>` 浅拷贝，避免跨多订阅者重复 clone 大 JSON。
    ///
    /// tracer 在 `on_llm_start` 建 generation_data 缓存后，本事件写入 `raw_body`
    /// 字段；`on_llm_end` 时优先用 raw_body，fallback 到 messages+tools 抽象序列化。
    LlmRequestPayload {
        attempt_id: AttemptId,
        agent_id: AgentId,
        step: usize,
        body: std::sync::Arc<serde_json::Value>,
    },
    // ── langfuse v2：Reason 推理分片 ──
    /// AI 推理分片（流式 thinking chunk 的遥测投射）
    AiReasoningChunk {
        attempt_id: AttemptId,
        agent_id: AgentId,
        text: String,
        source_agent_id: Option<String>,
    },
    // ── langfuse v2：阶段生命周期 ──
    /// ReAct 阶段开始
    StageStarted {
        attempt_id: AttemptId,
        agent_id: AgentId,
        stage: crate::event::Stage,
    },
    /// ReAct 阶段结束
    StageEnded {
        attempt_id: AttemptId,
        agent_id: AgentId,
        stage: crate::event::Stage,
        status: crate::event::StageStatus,
        duration_ms: u64,
    },
    // ── langfuse v2：Receive 队列排空 ──
    /// MessageQueue 排空统计
    MessageQueueDrained {
        attempt_id: AttemptId,
        agent_id: AgentId,
        prompt: usize,
        defer: usize,
        info: usize,
        /// 本批消费消息中最小的 `enqueued_at`（RFC3339）；无可用值时保持 None。
        ///
        /// 排队等待由消费侧用 Receive 起点减去该时间得到，不在事件里预计算。
        #[serde(default)]
        oldest_enqueued_at: Option<String>,
    },
}

impl ObserveEvent {
    /// 提取 attempt_id
    pub fn attempt_id(&self) -> &AttemptId {
        match self {
            Self::LlmCallStart { attempt_id, .. }
            | Self::LlmCallEnd { attempt_id, .. }
            | Self::CompactScheduled { attempt_id, .. }
            | Self::CompactStarted { attempt_id, .. }
            | Self::CompactEnded { attempt_id, .. }
            | Self::MessagesCompacted { attempt_id, .. }
            | Self::AttemptError { attempt_id, .. }
            | Self::SubagentStart { attempt_id, .. }
            | Self::SubagentStop { attempt_id, .. }
            | Self::LlmRequestPayload { attempt_id, .. }
            | Self::AiReasoningChunk { attempt_id, .. }
            | Self::StageStarted { attempt_id, .. }
            | Self::StageEnded { attempt_id, .. }
            | Self::MessageQueueDrained { attempt_id, .. } => attempt_id,
        }
    }

    /// 提取 agent_id
    pub fn agent_id(&self) -> AgentId {
        match self {
            Self::LlmCallStart { agent_id, .. }
            | Self::LlmCallEnd { agent_id, .. }
            | Self::CompactScheduled { agent_id, .. }
            | Self::CompactStarted { agent_id, .. }
            | Self::CompactEnded { agent_id, .. }
            | Self::MessagesCompacted { agent_id, .. }
            | Self::AttemptError { agent_id, .. }
            | Self::SubagentStart { agent_id, .. }
            | Self::SubagentStop { agent_id, .. }
            | Self::LlmRequestPayload { agent_id, .. }
            | Self::AiReasoningChunk { agent_id, .. }
            | Self::StageStarted { agent_id, .. }
            | Self::StageEnded { agent_id, .. }
            | Self::MessageQueueDrained { agent_id, .. } => *agent_id,
        }
    }
}

// ─── Event（统一包装） ───────────────────────────────────────────────────────

/// 统一事件包装 — 三层事件的公共枚举
///
/// 消费者可根据需要按层订阅，也可统一接收后 match 分发。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    Render(RenderEvent),
    State(StateEvent),
    Observe(ObserveEvent),
}

impl Event {
    /// 提取 attempt_id（从内层事件中取出）
    pub fn attempt_id(&self) -> &AttemptId {
        match self {
            Self::Render(e) => e.attempt_id(),
            Self::State(e) => e.attempt_id(),
            Self::Observe(e) => e.attempt_id(),
        }
    }

    /// 提取 agent_id（从内层事件中取出）
    pub fn agent_id(&self) -> AgentId {
        match self {
            Self::Render(e) => e.agent_id(),
            Self::State(e) => e.agent_id(),
            Self::Observe(e) => e.agent_id(),
        }
    }
}

#[cfg(test)]
#[path = "types_test.rs"]
mod tests;
