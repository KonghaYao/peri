//! Event mapping from ExecutorEvent to ACP SessionUpdate.
//!
//! Produces [`MappedEvent`] structs:
//! - **Category ①** (标准 ACP): TextChunk, AiReasoning, ToolStart, ToolEnd, TodoUpdate,
//!   LlmCallEnd(usage), MessageAdded → `updates` with SessionUpdate
//! - **Other variants**: no SessionUpdate output

use agent_client_protocol::schema::v1::{
    ContentBlock, ContentChunk, MessageId, Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus,
    SessionUpdate, TextContent, UsageUpdate,
};
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::PeriCaps;

use super::tool_projection;
// 保留既有 public 路径，投影规则由共享 module 持有。
pub use super::tool_projection::tool_result_content;

/// Result of mapping a single [`ExecutorEvent`].
///
/// Each ExecutorEvent produces zero or more `MappedEvent`s carrying:
/// - `updates`: standard ACP [`SessionUpdate`] list (for IDE/stdio clients)
/// - `source_agent_id`: SubAgent routing hint
#[derive(Debug)]
pub struct MappedEvent {
    pub updates: Vec<SessionUpdate>,
    pub source_agent_id: Option<String>,
}

impl MappedEvent {
    /// Category ①: full SessionUpdate.
    #[must_use]
    pub fn standard(updates: Vec<SessionUpdate>) -> Self {
        Self {
            updates,
            source_agent_id: None,
        }
    }

    /// Category ① with source_agent_id extracted from the event.
    #[must_use]
    pub fn standard_with_src(updates: Vec<SessionUpdate>, source_agent_id: Option<String>) -> Self {
        Self {
            updates,
            source_agent_id,
        }
    }
}

/// 将 ExecutorEvent 映射为 [`MappedEvent`] 列表。
///
/// `context_window` 是当前模型的上下文窗口大小（tokens），用于填充 UsageUpdate.size。
///
/// - ① 标准 ACP（IDE）：SessionUpdate 序列化（7 个 SessionUpdate 变体）
/// - 其余所有变体：无 SessionUpdate 输出
pub fn map_event(event: &ExecutorEvent, context_window: u32, caps: &PeriCaps) -> Vec<MappedEvent> {
    match event {
        ExecutorEvent::Originated(scoped) => map_event(&scoped.event, context_window, caps),
        // ── Category ①: Full SessionUpdate ─────────────────────────────────────────
        ExecutorEvent::TextChunk {
            chunk,
            message_id,
            source_agent_id,
            ..
        } => {
            vec![MappedEvent::standard_with_src(
                vec![SessionUpdate::AgentMessageChunk(
                    ContentChunk::new(ContentBlock::Text(TextContent::new(chunk.clone())))
                        // ACP 标准 messageId 语义：同一消息的 chunk 共享 ID，
                        // 变化即新消息（客户端据此做段边界与推理结束推断）。
                        // v1 wire 上的 messageId 是字符串（规范消息 ID 的 UUID 串）。
                        .message_id(MessageId::from(message_id.as_uuid().to_string())),
                )],
                source_agent_id.clone(),
            )]
        }

        ExecutorEvent::AiReasoning {
            text,
            message_id,
            source_agent_id,
            ..
        } => {
            vec![MappedEvent::standard_with_src(
                vec![SessionUpdate::AgentThoughtChunk(
                    ContentChunk::new(ContentBlock::Text(TextContent::new(text.clone())))
                        .message_id(MessageId::from(message_id.as_uuid().to_string())),
                )],
                source_agent_id.clone(),
            )]
        }

        ExecutorEvent::ToolStart {
            tool_call_id,
            name,
            input,
            source_agent_id,
            origin_message_id,
            origin_readable,
            ..
        } => {
            let mut tool_call = tool_projection::project_tool_start(tool_call_id, name, input);
            // 真实所属 assistant 消息经 ACP `_meta` 扩展透传；标准 `ToolCall`
            // 没有消息归属字段，且 `message_id` 仍是 turn 派生的 v1 兼容值。
            // `originReadable` 区分「已持久化可回读」与「确认没有可回读 origin」
            // （嵌套执行）；旧服务端/旧事件缺该字段时不写，客户端自行回退。
            let mut peri_meta = serde_json::Map::new();
            if *origin_readable != Some(false) {
                if let Some(message_id) = origin_message_id {
                    peri_meta.insert(
                        "originMessageId".to_string(),
                        serde_json::Value::String(message_id.as_uuid().to_string()),
                    );
                }
            }
            if let Some(readable) = origin_readable {
                peri_meta.insert(
                    "originReadable".to_string(),
                    serde_json::Value::Bool(*readable),
                );
            }
            if !peri_meta.is_empty() {
                tool_call = tool_call.meta(serde_json::Map::from_iter([(
                    "peri".to_string(),
                    serde_json::Value::Object(peri_meta),
                )]));
            }
            vec![MappedEvent::standard_with_src(
                vec![SessionUpdate::ToolCall(tool_call)],
                source_agent_id.clone(),
            )]
        }

        ExecutorEvent::ToolEnd {
            tool_call_id,
            name,
            output,
            is_error,
            images,
            source_agent_id,
            subagent_failure,
            ..
        } => {
            let raw_output = match serde_json::from_str::<serde_json::Value>(output) {
                Ok(v) => Some(v),
                Err(_) => Some(serde_json::Value::String(output.clone())),
            };
            let mut update = tool_projection::project_tool_completion(
                tool_call_id,
                output,
                *is_error,
                subagent_failure.as_ref(),
                images,
            );
            update.fields.title = Some(name.clone());
            update.fields.raw_output = raw_output;
            vec![MappedEvent::standard_with_src(
                vec![SessionUpdate::ToolCallUpdate(update)],
                source_agent_id.clone(),
            )]
        }

        ExecutorEvent::TodoUpdate(entries) => {
            let plan_entries: Vec<PlanEntry> = entries
                .iter()
                .map(|e| {
                    let entry = PlanEntry::new(
                        e.content.clone(),
                        PlanEntryPriority::Medium,
                        match e.status {
                            peri_acp_types::event::TodoStatus::Pending => PlanEntryStatus::Pending,
                            peri_acp_types::event::TodoStatus::InProgress => {
                                PlanEntryStatus::InProgress
                            }
                            peri_acp_types::event::TodoStatus::Completed => {
                                PlanEntryStatus::Completed
                            }
                        },
                    );
                    if caps.plan_entry_active_form {
                        if let Some(active_form) = e
                            .active_form
                            .as_deref()
                            .filter(|value| !value.trim().is_empty())
                        {
                            let mut meta = serde_json::Map::new();
                            meta.insert(
                                "activeForm".into(),
                                serde_json::Value::String(active_form.chars().take(256).collect()),
                            );
                            return entry.meta(meta);
                        }
                    }
                    entry
                })
                .collect();
            vec![MappedEvent::standard(vec![SessionUpdate::Plan(Plan::new(
                plan_entries,
            ))])]
        }

        ExecutorEvent::LlmCallEnd {
            usage: Some(u),
            model,
            stop_reason,
            request_id,
            source_agent_id,
            ..
        } => {
            // UsageUpdate.used 与 size 配对表示当前上下文占用。input_tokens 是本次
            // 请求时 provider 看到的完整 prompt；output 会在下一次请求中进入 input，
            // 此处立即相加会双计。Anthropic input_tokens 已包含 cache breakdown。
            let update = UsageUpdate::new(u64::from(u.input_tokens), u64::from(context_window));
            // 只有当 tokenStats cap 为 true 时才附加 _meta
            let update = if caps.token_stats {
                let mut meta = serde_json::Map::new();
                meta.insert("inputTokens".into(), serde_json::json!(u.input_tokens));
                meta.insert("outputTokens".into(), serde_json::json!(u.output_tokens));
                if let Some(v) = u.cache_creation_input_tokens {
                    meta.insert("cacheCreationTokens".into(), serde_json::json!(v));
                }
                if let Some(v) = u.cache_read_input_tokens {
                    meta.insert("cacheReadTokens".into(), serde_json::json!(v));
                }
                if let Some(ref rid) = request_id {
                    meta.insert("requestId".into(), serde_json::json!(rid));
                }
                meta.insert("model".into(), serde_json::json!(model));
                if let Some(ref sr) = stop_reason {
                    meta.insert("stopReason".into(), serde_json::json!(stop_reason_wire(sr)));
                }
                // 有真实数值时显式标注「provider 上报了 token」，让消费端能用同一个
                // 布尔同时识别数值样本与调用收据。
                if caps.usage_coverage {
                    meta.insert("tokensReported".into(), serde_json::json!(true));
                }
                update.meta(meta)
            } else {
                update
            };

            vec![MappedEvent::standard_with_src(
                vec![SessionUpdate::UsageUpdate(update)],
                source_agent_id.clone(),
            )]
        }

        // ── Synthetic user message (Category ①) ─────────────────────────────────
        ExecutorEvent::MessageAdded(msg) => {
            let text = msg.content();
            vec![MappedEvent {
                updates: vec![SessionUpdate::UserMessageChunk(ContentChunk::new(
                    ContentBlock::Text(TextContent::new(text.to_string())),
                ))],
                source_agent_id: None,
            }]
        }

        // LlmCallEnd usage=None：provider 本次未返回 token 统计。协商了
        // `peri.usageCoverage`（且 `peri.tokenStats`）的消费者会收到一条「调用
        // 收据」：证明调用发生过，但同时声明没有数值。`used=0`/`size` 是 ACP
        // 必填占位，消费者必须在 `tokensReported=false` 时忽略，不得当成 0 用量；
        // 不写 `inputTokens`/`outputTokens`/`cache*`。
        ExecutorEvent::LlmCallEnd {
            usage: None,
            model,
            request_id,
            source_agent_id,
            ..
        } if caps.token_stats && caps.usage_coverage => {
            let mut meta = serde_json::Map::new();
            meta.insert("tokensReported".into(), serde_json::json!(false));
            meta.insert("model".into(), serde_json::json!(model));
            if let Some(ref rid) = request_id {
                meta.insert("requestId".into(), serde_json::json!(rid));
            }
            let update = UsageUpdate::new(0, u64::from(context_window)).meta(meta);
            vec![MappedEvent::standard_with_src(
                vec![SessionUpdate::UsageUpdate(update)],
                source_agent_id.clone(),
            )]
        }

        // 未协商本 cap（旧客户端/SDK/cli_print）：该调用不产生任何 UsageUpdate。
        // 这是相对基线（`reason.rs` 曾把缺失 usage 折叠成 `Some(0,0)`，因此总会发
        // 一条 `used=0` 数值帧）的有意 wire 变化：缺失不再被伪装成 0。有 usage 的
        // 数值帧形状不变。
        ExecutorEvent::LlmCallEnd { usage: None, .. } => vec![MappedEvent::standard(vec![])],

        // ── All other variants: no SessionUpdate output ──────────────────────────
        // 显式穷尽（`2026-07-25-event-identity-diverges-across-dual-delivery-paths.md`）：
        // 每个 ExecutorEvent 变体必须显式列出，新增变体无法静默落入 wildcard 丢弃分支。
        // 这些变体或经 peri/agent_event DTO 通道送达 TUI（SubagentStarted/Stopped、
        // CompactCompleted、AgentExecutionFailed、RewindCompleted、TurnSuspended 等，
        // 见 event_sink.rs），或为 Langfuse/tracer-only（Stage*、
        // TurnStarted/Ended、LlmCallStart/RequestPayload、BudgetThresholdHit 等）。
        ExecutorEvent::StateSnapshot(_)
        | ExecutorEvent::UserInputQueueChanged(_)
        | ExecutorEvent::UserInputRunStarted { .. }
        | ExecutorEvent::UserInputDelivered { .. }
        | ExecutorEvent::TurnCommitted { .. }
        | ExecutorEvent::StateSnapshotMeta { .. }
        | ExecutorEvent::GoalSnapshot { .. }
        | ExecutorEvent::CoordinatorMode { .. }
        | ExecutorEvent::TurnSuspended { .. }
        | ExecutorEvent::LlmCallStart { .. }
        | ExecutorEvent::LlmRequestPayload { .. }
        | ExecutorEvent::ContextWarning { .. }
        | ExecutorEvent::LlmRetrying { .. }
        | ExecutorEvent::BackgroundTaskCompleted(_)
        | ExecutorEvent::SubagentStarted { .. }
        | ExecutorEvent::SubagentStopped { .. }
        | ExecutorEvent::CompactStarted { .. }
        | ExecutorEvent::SystemReminder { .. }
        | ExecutorEvent::CompactCompleted { .. }
        | ExecutorEvent::RewindCompleted { .. }
        | ExecutorEvent::AgentExecutionFailed { .. }
        | ExecutorEvent::BgToolStep { .. }
        | ExecutorEvent::WorkflowProgress(_)
        | ExecutorEvent::SessionStarted { .. }
        | ExecutorEvent::TurnStarted { .. }
        | ExecutorEvent::TurnEnded { .. }
        | ExecutorEvent::MiddlewareStarted { .. }
        | ExecutorEvent::MiddlewareEnded { .. }
        | ExecutorEvent::BudgetThresholdHit { .. }
        | ExecutorEvent::WorkflowStarted { .. }
        | ExecutorEvent::WorkflowEnded { .. }
        | ExecutorEvent::SystemNotification { .. }
        | ExecutorEvent::OauthNeeded { .. }
        | ExecutorEvent::OauthCompleted { .. }
        | ExecutorEvent::OauthFailed { .. }
        | ExecutorEvent::BgRegistryEvent(_)
        // 无标准 SessionUpdate，经 peri/agent_event 通道送达 TUI 通知条
        | ExecutorEvent::CommandFeedback(_) => {
            vec![MappedEvent::standard(vec![])]
        }
    }
}

/// `stop_reason` 的 legacy wire format 字符串（与历史 StopReason Display 及
/// JSON 字段值一致，如 "end_turn"）。`peri_model::StopReason` 无 `Display`，
/// 此处显式映射；不能退化为 `{:?}` 的变体名，否则 ACP `_meta.stopReason`
/// 会输出 "EndTurn"。
fn stop_reason_wire(reason: &peri_model::StopReason) -> String {
    match reason {
        peri_model::StopReason::EndTurn => "end_turn".into(),
        peri_model::StopReason::ToolUse => "tool_use".into(),
        peri_model::StopReason::MaxTokens => "max_tokens".into(),
        peri_model::StopReason::Continue => "continue".into(),
        peri_model::StopReason::Other { value } => value.clone(),
    }
}

#[cfg(test)]
#[path = "mapper_test.rs"]
mod tests;

#[cfg(test)]
#[path = "failure_wire_test.rs"]
mod failure_wire_tests;
