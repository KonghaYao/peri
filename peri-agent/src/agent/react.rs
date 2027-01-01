use std::collections::HashMap;
use std::fmt::{self, Debug, Formatter};

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use peri_acp_types::error::SafeSubagentFailure;
use peri_acp_types::identity::AgentId;
use peri_model::{StopReason, TokenUsage};
use tokio_util::sync::CancellationToken;

use crate::agent::events_v2::EventBus;
use crate::messages::BaseMessage;
use crate::messages::MessageContent;
use crate::tools::BaseTool;
use crate::tools::ToolExecutionEvidence;
use crate::tools::ToolExecutionStatus;
use crate::tools::ToolOutput;
use peri_acp_types::identity::AttemptId;

/// Agent 输入
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInput {
    /// 输入内容（支持纯文字或多模态 MessageContent）
    pub content: MessageContent,
    /// 附加参数
    pub params: HashMap<String, serde_json::Value>,
}

impl AgentInput {
    /// 纯文本输入（最常见场景）
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: MessageContent::text(text.into()),
            params: HashMap::new(),
        }
    }

    /// 多模态输入（图片 + 文字等）
    #[must_use]
    pub fn blocks(content: MessageContent) -> Self {
        Self {
            content,
            params: HashMap::new(),
        }
    }

    #[must_use]
    pub fn with_param(
        mut self,
        key: impl Into<String>,
        value: impl Into<serde_json::Value>,
    ) -> Self {
        self.params.insert(key.into(), value.into());
        self
    }
}

/// Agent 输出
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentOutput {
    pub text: String,
    pub steps: usize,
    pub tool_calls: Vec<(ToolCall, ToolResult)>,
    /// 运行结束时的停止原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    /// 内部中间件的提醒去重标记，不能替代队列或绕过 Stop。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_continue: Option<String>,
}

impl AgentOutput {
    #[must_use]
    pub fn new(text: impl Into<String>, steps: usize) -> Self {
        Self {
            text: text.into(),
            steps,
            tool_calls: Vec::new(),
            stop_reason: None,
            block_continue: None,
        }
    }
}

/// 工具调用请求
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: serde_json::Value,
}

impl ToolCall {
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>, input: serde_json::Value) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            input,
        }
    }
}

/// 工具调用结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub tool_name: String,
    pub output: String,
    pub is_error: bool,
    /// Optional typed execution facts. Legacy tools leave this `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<ToolExecutionEvidence>,
    #[serde(skip)]
    pub effective_error_code: Option<crate::tools::EffectiveToolErrorCode>,
    /// typed 拒绝原因（裁决 R9）：只在本次结果是 `AgentError::ToolRejected` 的
    /// 结算结果时存在。与 `effective_error_code` 同为进程内事实（`serde(skip)`，
    /// 不进 wire），供 canonical 协议错误面还原「无人可答 ≠ 用户拒绝」。
    #[serde(skip)]
    pub rejection_cause: Option<peri_acp_types::error::ToolRejectionCause>,
    /// Safe typed facts for a child agent failure.  Raw causes stay inside the
    /// child and are never serialized into the canonical tool result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_failure: Option<SafeSubagentFailure>,
}

impl ToolResult {
    #[must_use]
    pub fn success(
        tool_call_id: impl Into<String>,
        tool_name: impl Into<String>,
        output: impl Into<String>,
    ) -> Self {
        Self {
            tool_call_id: tool_call_id.into(),
            tool_name: tool_name.into(),
            output: output.into(),
            is_error: false,
            execution: None,
            effective_error_code: None,
            rejection_cause: None,
            subagent_failure: None,
        }
    }

    #[must_use]
    pub fn error(
        tool_call_id: impl Into<String>,
        tool_name: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            tool_call_id: tool_call_id.into(),
            tool_name: tool_name.into(),
            output: message.into(),
            is_error: true,
            execution: None,
            effective_error_code: None,
            rejection_cause: None,
            subagent_failure: None,
        }
    }

    #[must_use]
    pub fn from_output(
        tool_call_id: impl Into<String>,
        tool_name: impl Into<String>,
        output: ToolOutput,
    ) -> Self {
        // 真实 isError 优先：工具/远端报告失败时不得因为缺少本进程执行证据而降级为成功。
        let is_error = output.is_error() == Some(true)
            || output.execution.as_ref().is_some_and(|e| {
                matches!(
                    e.status,
                    ToolExecutionStatus::Failed
                        | ToolExecutionStatus::Cancelled
                        | ToolExecutionStatus::TimedOut
                        | ToolExecutionStatus::RunningAfterTimeout
                )
            });
        Self {
            tool_call_id: tool_call_id.into(),
            tool_name: tool_name.into(),
            output: output.text,
            is_error,
            execution: output.execution,
            effective_error_code: None,
            rejection_cause: None,
            subagent_failure: None,
        }
    }
}

/// 可见输出后的中断事实与同源恢复预算；不包含未完成工具或思考块。
#[derive(Debug, Clone)]
pub struct StreamInterruption {
    pub error: peri_model::ModelError,
    pub attempts: u32,
    pub max_attempts: u32,
}

/// LLM 推理结果（ReAct 单步）
#[derive(Debug, Clone)]
pub struct Reasoning {
    pub thought: String,
    pub tool_calls: Vec<ToolCall>,
    pub final_answer: Option<String>,
    /// 原始 LLM 响应消息（含 Reasoning/Text blocks），优先用于存 state
    pub source_message: Option<BaseMessage>,
    /// Token 使用量（来自 LLM 响应，用于 Langfuse Generation 追踪）
    pub usage: Option<TokenUsage>,
    /// API 提供商返回的请求 ID。
    pub request_id: Option<String>,
    /// 生成此推理的模型名称
    pub model: String,
    /// 标记是否已通过事件流式发射过文本（由流式 LLM 适配器设为 true）
    pub streamed: bool,
    /// LLM 响应的停止原因（end_turn / tool_use / max_tokens）
    pub stop_reason: StopReason,
    pub stream_interruption: Option<StreamInterruption>,
}

impl Reasoning {
    #[must_use]
    pub fn with_tools(thought: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            thought: thought.into(),
            tool_calls,
            final_answer: None,
            source_message: None,
            usage: None,
            request_id: None,
            model: String::new(),
            streamed: false,
            stream_interruption: None,
            stop_reason: StopReason::ToolUse,
        }
    }

    #[must_use]
    pub fn with_answer(thought: impl Into<String>, answer: impl Into<String>) -> Self {
        Self {
            thought: thought.into(),
            tool_calls: Vec::new(),
            final_answer: Some(answer.into()),
            source_message: None,
            usage: None,
            request_id: None,
            model: String::new(),
            streamed: false,
            stream_interruption: None,
            stop_reason: StopReason::EndTurn,
        }
    }

    #[must_use]
    pub fn needs_tool_call(&self) -> bool {
        !self.tool_calls.is_empty()
    }

    /// Private reasoning and replay state cannot serve as the user's answer.
    pub(crate) fn has_visible_answer(&self) -> bool {
        use crate::messages::ContentBlock;
        match &self.source_message {
            Some(BaseMessage::Ai {
                content: MessageContent::Blocks(blocks),
                ..
            }) => blocks.iter().any(|block| match block {
                ContentBlock::Text { text } => !text.trim().is_empty(),
                ContentBlock::Image { .. } | ContentBlock::Document { .. } => true,
                _ => false,
            }),
            Some(BaseMessage::Ai {
                content: MessageContent::Text(text),
                ..
            }) => !text.trim().is_empty(),
            _ => self
                .final_answer
                .as_deref()
                .is_some_and(|answer| !answer.trim().is_empty()),
        }
    }

    /// A completed transport can still describe a filtered or incomplete turn.
    /// Such a response cannot authorize tools or acknowledge the input.
    pub(crate) fn completion_error(&self) -> Option<peri_model::ModelError> {
        use peri_model::{ModelError, ProtocolErrorKind, ProtocolErrorKind::ProviderTerminal};
        match &self.stop_reason {
            StopReason::Other { value } => Some(
                ModelError::protocol_with_summary(
                    ProviderTerminal,
                    "Model returned an unsupported stop reason",
                )
                .with_message(value),
            ),
            StopReason::EndTurn
                if self.stream_interruption.is_none()
                    && !self.needs_tool_call()
                    && !self.has_visible_answer() =>
            {
                Some(ModelError::protocol_with_summary(
                    ProtocolErrorKind::Provider,
                    "Model ended the turn without an answer or tool call",
                ))
            }
            StopReason::ToolUse if !self.needs_tool_call() => {
                Some(ModelError::protocol_with_summary(
                    ProviderTerminal,
                    "Model requested tool use without a complete call",
                ))
            }
            _ => None,
        }
    }
}

/// 流式输出上下文，由 Reason 阶段注入到 ReactLLM。
///
/// 承载 v2 事件总线与身份（attempt_id / agent_id）：LLM 适配器在流式解析过程中
/// 直接 emit v2 `RenderEvent`（TextChunk / ThinkingChunk）与 `ObserveEvent`
/// （AiReasoningChunk）。v1 `ExecutorEvent` 流式中间态已退役（v1 兼容映射仅
/// 保留在 ACP 协议序列化面，`peri-acp-types::event_v2::*_event_to_executor`）。
#[derive(Clone)]
pub struct StreamingContext {
    /// v2 事件总线（发射点：流式增量直接 emit RenderEvent/ObserveEvent）
    pub event_bus: Arc<EventBus>,
    /// 当前 turn（v2 事件强制身份字段）
    pub attempt_id: AttemptId,
    /// 当前 agent（v2 事件强制身份字段）
    pub agent_id: AgentId,
    /// 取消令牌：bridge 将其传入底层 Model stream。
    pub cancel: CancellationToken,
    /// Immutable identity of this logical request; transport retries preserve it.
    pub call_context: Option<peri_model::ModelCallContext>,
}

/// ReAct LLM trait
#[async_trait::async_trait]
pub trait ReactLLM: Send + Sync {
    /// Bind one logical call on a newly created, exclusively owned bridge.
    fn set_call_context(
        &mut self,
        _context: peri_model::ModelCallContext,
    ) -> crate::error::AgentResult<()> {
        Err(crate::error::AgentError::LlmError(
            "explicit model call identity is unsupported".into(),
        ))
    }

    fn prepare_reasoning(
        &self,
        _messages: &[BaseMessage],
        _tools: &[&dyn BaseTool],
    ) -> crate::error::AgentResult<peri_model::PreparedModelCall> {
        Err(crate::error::AgentError::LlmError(
            "prepared model call is unsupported".into(),
        ))
    }

    async fn generate_prepared_reasoning(
        &self,
        _prepared: peri_model::PreparedModelCall,
        _streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        Err(crate::error::AgentError::LlmError(
            "prepared model call is unsupported".into(),
        ))
    }
    async fn generate_reasoning(
        &self,
        messages: &[BaseMessage],
        tools: &[&dyn BaseTool],
        streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning>;

    /// 返回当前模型名称（用于 Langfuse Generation 追踪）
    #[must_use]
    fn model_name(&self) -> String {
        "unknown".to_string()
    }

    /// 返回模型的上下文窗口大小（token 数），默认 200K
    #[must_use]
    fn context_window(&self) -> u32 {
        200_000
    }

    /// 纯请求大小估算，用于无 usage 的启动及相邻请求增长；不得调用 provider。
    /// 实现可计入自身持有的静态 system 前缀，但不得重复读取动态贡献。
    #[must_use]
    fn estimate_request_tokens(&self, messages: &[BaseMessage], tools: &[&dyn BaseTool]) -> u64 {
        crate::agent::token::estimate_request_tokens(messages, tools)
    }

    /// Pin the dynamic system prompt once for final admission and this call only.
    fn pin_request_prompt(
        &self,
    ) -> crate::error::AgentResult<Option<Box<dyn ReactLLM + Send + Sync>>> {
        Ok(None)
    }

    /// 返回由安全 `PreparedModelRequest` 投影出的 Provider 请求体，用于受控观测。
    ///
    /// 此方法绝不返回 headers 或认证信息。默认实现返回 None。
    fn observed_provider_request_body(
        &self,
        _messages: &[BaseMessage],
        _tools: &[&dyn BaseTool],
    ) -> Option<serde_json::Value> {
        None
    }

    /// 生成推理，并同时返回该次 LLM 调用实际请求体的受控观测值。
    ///
    /// 默认实现 = `generate_reasoning` + `observed_provider_request_body`（两次独立
    /// 构建 request）。生产实现（`AgentModelBridge`）应覆盖本方法，让观测复用
    /// `generate_reasoning` 内部已构建的同一份 request，消除每轮 LLM 调用的
    /// 双构建。
    async fn generate_reasoning_with_observed_body(
        &self,
        messages: &[BaseMessage],
        tools: &[&dyn BaseTool],
        streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<(Reasoning, Option<serde_json::Value>)> {
        let reasoning = self.generate_reasoning(messages, tools, streaming).await?;
        let body = self.observed_provider_request_body(messages, tools);
        Ok((reasoning, body))
    }

    /// 构造 Provider 实际请求体（raw body）。
    fn build_provider_request_body(
        &self,
        _messages: &[BaseMessage],
        _tools: &[&dyn BaseTool],
    ) -> Option<serde_json::Value> {
        None
    }

    /// 返回 Provider 能力（消息协议类型、签名 reasoning 处理规则）。
    /// 默认返回 Generic 安全保守值。
    #[must_use]
    fn provider_capabilities(&self) -> crate::agent::compact_v2::projection::ProviderCapabilities {
        crate::agent::compact_v2::projection::ProviderCapabilities::default()
    }
}

/// Blanket impl：允许将 Box<dyn ReactLLM + Send + Sync> 直接用于 v2 stages
#[async_trait::async_trait]
impl ReactLLM for Box<dyn ReactLLM + Send + Sync> {
    fn set_call_context(
        &mut self,
        context: peri_model::ModelCallContext,
    ) -> crate::error::AgentResult<()> {
        (**self).set_call_context(context)
    }

    fn prepare_reasoning(
        &self,
        messages: &[BaseMessage],
        tools: &[&dyn BaseTool],
    ) -> crate::error::AgentResult<peri_model::PreparedModelCall> {
        (**self).prepare_reasoning(messages, tools)
    }

    async fn generate_prepared_reasoning(
        &self,
        prepared: peri_model::PreparedModelCall,
        streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        (**self)
            .generate_prepared_reasoning(prepared, streaming)
            .await
    }
    async fn generate_reasoning(
        &self,
        messages: &[BaseMessage],
        tools: &[&dyn BaseTool],
        streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        (**self)
            .generate_reasoning(messages, tools, streaming)
            .await
    }

    fn model_name(&self) -> String {
        (**self).model_name()
    }

    fn context_window(&self) -> u32 {
        (**self).context_window()
    }

    fn estimate_request_tokens(&self, messages: &[BaseMessage], tools: &[&dyn BaseTool]) -> u64 {
        (**self).estimate_request_tokens(messages, tools)
    }

    fn pin_request_prompt(
        &self,
    ) -> crate::error::AgentResult<Option<Box<dyn ReactLLM + Send + Sync>>> {
        (**self).pin_request_prompt()
    }

    fn observed_provider_request_body(
        &self,
        messages: &[BaseMessage],
        tools: &[&dyn BaseTool],
    ) -> Option<serde_json::Value> {
        (**self).observed_provider_request_body(messages, tools)
    }

    async fn generate_reasoning_with_observed_body(
        &self,
        messages: &[BaseMessage],
        tools: &[&dyn BaseTool],
        streaming: Option<StreamingContext>,
    ) -> crate::error::AgentResult<(Reasoning, Option<serde_json::Value>)> {
        (**self)
            .generate_reasoning_with_observed_body(messages, tools, streaming)
            .await
    }

    fn build_provider_request_body(
        &self,
        messages: &[BaseMessage],
        tools: &[&dyn BaseTool],
    ) -> Option<serde_json::Value> {
        (**self).build_provider_request_body(messages, tools)
    }

    fn provider_capabilities(&self) -> crate::agent::compact_v2::projection::ProviderCapabilities {
        (**self).provider_capabilities()
    }
}

impl Debug for StreamingContext {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StreamingContext")
            .field("call_context_present", &self.call_context.is_some())
            .finish_non_exhaustive()
    }
}
