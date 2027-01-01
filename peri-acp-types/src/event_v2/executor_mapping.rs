//! v2 → ExecutorEvent 的协议兼容转换，穷尽声明每个变体的映射或过滤。
//!
//! chunk 透传消息级 message_id；工具事件的 `message_id` 沿用 attempt_id 派生值
//! （v1 兼容），真实所属 assistant 消息经 `origin_message_id` 独立透传。
//! 共享转换不把 agent_id 解释为子 Agent 来源，source_agent_id 保持 None；
//! root 身份由 forwarder 的 envelope 传递，子 Agent 转发器显式注入来源。
//! SubagentStart/Stop 的 child_agent_id 透传为 instance_id。

use super::{ObserveEvent, RenderEvent, StateEvent};
use crate::event::CompactTrigger;
use crate::event::ExecutorEvent;
use crate::messages::MessageId;

/// 将 v2 `RenderEvent` 转换为 0 或 1 个 `ExecutorEvent`（穷尽匹配）。
pub fn render_event_to_executor(event: RenderEvent) -> Option<ExecutorEvent> {
    match event {
        RenderEvent::AttemptSuspended {
            attempt_id,
            agent_id,
        } => Some(ExecutorEvent::AttemptSuspended {
            attempt_id: attempt_id.to_string(),
            agent_id: agent_id.to_string(),
        }),
        RenderEvent::UserInputDelivered {
            generation,
            input_id,
            content,
            ..
        } => Some(ExecutorEvent::UserInputDelivered {
            generation,
            input_id,
            content,
        }),
        RenderEvent::TextChunk {
            message_id, chunk, ..
        } => Some(ExecutorEvent::TextChunk {
            // v2 chunk 事件携带消息级身份（每次 LLM 调用一个稳定 message_id），
            // 不再用 attempt_id 填充——同一 turn 多次迭代的消息各自独立（ACP 标准
            // messageId 语义：变化 = 新消息）。
            message_id,
            chunk,
            source_agent_id: None,
        }),
        RenderEvent::ThinkingChunk {
            message_id, chunk, ..
        } => Some(ExecutorEvent::AiReasoning {
            message_id,
            text: chunk,
            source_agent_id: None,
        }),
        RenderEvent::ToolStarted {
            attempt_id,
            tool_call_id,
            name,
            input,
            origin_message_id,
            origin_readable,
            ..
        } => Some(ExecutorEvent::ToolStart {
            // `message_id` 保持既有 attempt_id 语义（v1 兼容），真实所属 assistant
            // 消息另经 `origin_message_id` 透传；发射点不可知时保持 None。
            message_id: MessageId::from(
                uuid::Uuid::parse_str(attempt_id.as_str()).expect("AttemptId 为 UUID"),
            ),
            origin_message_id,
            // 可回读性原样透传：`Some(false)`（嵌套执行）必须让消费方知道
            // origin 确实不存在，而不是旧载荷的「未知」。
            origin_readable,
            tool_call_id,
            name,
            input,
            source_agent_id: None,
        }),
        RenderEvent::ToolEnded {
            attempt_id,
            tool_call_id,
            name,
            output,
            is_error,
            images,
            subagent_failure,
            ..
        } => Some(ExecutorEvent::ToolEnd {
            message_id: MessageId::from(
                uuid::Uuid::parse_str(attempt_id.as_str()).expect("AttemptId 为 UUID"),
            ),
            tool_call_id,
            name,
            output,
            is_error,
            images,
            source_agent_id: None,
            subagent_failure,
        }),
        RenderEvent::BudgetWarning {
            used_tokens,
            total_tokens,
            percentage,
            ..
        } => Some(ExecutorEvent::ContextWarning {
            used_tokens,
            total_tokens,
            percentage,
        }),
        // HitlPending：v1 中无对应变体，由 HITL 审批独立通道（RequestPermission）
        // 处理，不在事件链映射。
        RenderEvent::HitlPending { .. } => None,
        RenderEvent::StepCommitted {
            finalized_messages,
            steps,
            ..
        } => Some(ExecutorEvent::StepCommitted {
            // Arc 直接透传（浅拷贝），消除每迭代的全量消息深拷贝
            messages: finalized_messages,
            steps,
        }),
    }
}

/// 将 v2 `StateEvent` 转换为 `ExecutorEvent`（穷尽匹配）。
pub fn state_event_to_executor(event: StateEvent) -> Option<ExecutorEvent> {
    match event {
        StateEvent::UserInputRunStarted {
            generation,
            request_id,
            ..
        } => Some(ExecutorEvent::UserInputRunStarted {
            generation,
            request_id,
        }),
        StateEvent::UserInputQueueChanged { snapshot, .. } => {
            Some(ExecutorEvent::UserInputQueueChanged(snapshot))
        }
        StateEvent::ProtocolEvent { event, .. } => Some(*event),
        StateEvent::StateSnapshot {
            message_count,
            total_tokens,
            current_step,
            consecutive_failures,
            budget_pct,
            context_total_tokens,
            ..
        } => Some(ExecutorEvent::StateSnapshotMeta {
            message_count,
            total_tokens,
            current_step,
            consecutive_failures,
            budget_pct,
            context_total_tokens,
        }),
        StateEvent::GoalSnapshot {
            objective,
            status,
            token_budget,
            tokens_used,
            time_used_seconds,
            continuation_count,
            blocked_reason,
            ..
        } => Some(ExecutorEvent::GoalSnapshot {
            objective,
            status,
            token_budget,
            tokens_used,
            time_used_seconds,
            continuation_count,
            blocked_reason,
        }),
        StateEvent::SyntheticUserMessage { text, .. } => Some(ExecutorEvent::MessageAdded(
            crate::messages::BaseMessage::human(crate::messages::MessageContent::text(text)),
        )),
    }
}

/// 将 v2 `ObserveEvent` 转换为 `ExecutorEvent`（穷尽匹配）。
pub fn observe_event_to_executor(event: ObserveEvent) -> Option<ExecutorEvent> {
    match event {
        ObserveEvent::LlmCallStart {
            step,
            messages,
            tools,
            ..
        } => Some(ExecutorEvent::LlmCallStart {
            step,
            messages,
            tools,
        }),
        ObserveEvent::LlmCallEnd {
            step,
            model,
            output,
            usage,
            request_id,
            ..
        } => Some(ExecutorEvent::LlmCallEnd {
            step,
            model,
            output,
            // provider 缺失 usage 时保持 None；v1 类型本就可选，不得在此伪造 0。
            usage,
            stop_reason: None,
            request_id,
            source_agent_id: None,
        }),
        ObserveEvent::CompactScheduled {
            attempt_id,
            agent_id,
            step,
            strategy,
            ..
        } => Some(ExecutorEvent::CompactScheduled {
            attempt_id: attempt_id.to_string(),
            agent_id: agent_id.to_string(),
            step,
            strategy,
            trigger: CompactTrigger::Auto,
        }),
        ObserveEvent::CompactStarted {
            attempt_id,
            agent_id,
            step,
            strategy,
            ..
        } => Some(ExecutorEvent::CompactStarted {
            attempt_id: attempt_id.to_string(),
            agent_id: agent_id.to_string(),
            step,
            strategy,
            trigger: CompactTrigger::Auto,
        }),
        ObserveEvent::CompactEnded {
            strategy, outcome, ..
        } => Some(ExecutorEvent::CompactEnded { strategy, outcome }),
        ObserveEvent::MessagesCompacted {
            summary,
            messages,
            files,
            skills,
            strategy,
            affected_count,
            estimated_tokens_saved,
            estimated_tokens_after,
            ..
        } => Some(ExecutorEvent::CompactCompleted {
            summary,
            messages,
            trigger: CompactTrigger::Auto,
            strategy,
            affected_count,
            estimated_tokens_saved,
            estimated_tokens_after,
            files,
            skills,
        }),
        // AttemptError：TUI 错误展示经 executor_helpers 的 AgentExecutionFailed
        // （LoopResult::Error 分支）；Langfuse 经 bridge 直消费 v2。v1 无对应变体。
        ObserveEvent::AttemptError { .. } => None,
        ObserveEvent::SubagentStart {
            agent_name,
            child_agent_id,
            is_background,
            parent_tool_call_id,
            ..
        } => Some(ExecutorEvent::SubagentStarted {
            agent_name,
            instance_id: child_agent_id.to_string(),
            is_background,
            parent_tool_call_id,
        }),
        ObserveEvent::SubagentStop {
            agent_name,
            child_agent_id,
            result,
            is_error,
            subagent_failure,
            ..
        } => Some(ExecutorEvent::SubagentStopped {
            agent_name,
            result,
            is_error,
            instance_id: child_agent_id.to_string(),
            subagent_failure,
        }),
        ObserveEvent::LlmRequestPayload { step, body, .. } => {
            Some(ExecutorEvent::LlmRequestPayload { step, body })
        }
        // ── tracer-only：Langfuse bridge 直消费 v2，v1 无对应变体 ──
        ObserveEvent::AiReasoningChunk { .. } => None,
        ObserveEvent::StageStarted { .. } => None,
        ObserveEvent::StageEnded { .. } => None,
        ObserveEvent::MessageQueueDrained { .. } => None,
    }
}

#[cfg(test)]
#[path = "executor_mapping_test.rs"]
mod tests;
