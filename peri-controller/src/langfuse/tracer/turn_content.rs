//! 轮次正文只取主事件桥按 FIFO 交付的用户消息和已提交的可见答复。

use std::collections::HashSet;

use peri_acp_types::event_v2::RenderEvent;
use peri_acp_types::messages::{BaseMessage, ContentBlock, MessageContent, MessageId};

// 去重键独立限额防止大量无文本输入占满正文预算。
const DELIVERY_KEYS_MAX_BYTES: usize = 256 * 1024;

#[derive(Default)]
pub(crate) struct TurnContent {
    limit: Option<usize>,
    input: Option<String>,
    answer: Option<String>,
    delivered: HashSet<(String, String)>,
    key_bytes_left: usize,
    keys_exhausted: bool,
    last_input_id: Option<MessageId>,
    stream_id: Option<MessageId>,
    last_step: Option<usize>,
    last_tail: Option<MessageId>,
    tool_step: bool,
}

impl TurnContent {
    pub(super) fn start(&mut self, fallback: &str, limit: usize) {
        let input = if fallback.len() > limit {
            warn_omitted("fallback", limit);
            None
        } else {
            Some(fallback.to_owned())
        };
        *self = Self {
            limit: Some(limit),
            input,
            key_bytes_left: limit.min(DELIVERY_KEYS_MAX_BYTES),
            ..Default::default()
        };
    }

    pub(super) fn has_input(&self) -> bool {
        self.input.as_ref().is_some_and(|s| !s.is_empty())
    }

    pub(super) fn finish(&mut self) -> (Option<String>, Option<String>) {
        let content = std::mem::take(self);
        (content.input.filter(|s| !s.is_empty()), content.answer)
    }

    pub(crate) fn observe(&mut self, event: &RenderEvent) {
        // 未采样的轮次不会 start；后台任务在 finish 后仍可能持有桥。
        let Some(limit) = self.limit else {
            return;
        };
        match event {
            RenderEvent::UserInputDelivered {
                generation,
                input_id,
                content,
                ..
            } => {
                self.deliver(generation, input_id, content, limit);
            }
            RenderEvent::TextChunk { message_id, .. }
            | RenderEvent::ThinkingChunk { message_id, .. } => {
                // 片段只证明本轮生成的消息身份，不缓存推理或未提交的部分正文。
                self.stream_id = Some(*message_id);
                self.answer = None;
            }
            RenderEvent::ToolStarted { .. }
            | RenderEvent::ToolEnded { .. }
            | RenderEvent::HitlPending { .. } => {
                self.stream_id = None;
                self.answer = None;
                self.tool_step = true;
            }
            RenderEvent::AttemptSuspended { .. } => {
                self.stream_id = None;
                self.answer = None;
            }
            RenderEvent::StepCommitted {
                steps,
                finalized_messages,
                ..
            } => {
                if self.last_step.is_some_and(|step| *steps <= step) {
                    return;
                }
                self.last_step = Some(*steps);
                let stream_id = self.stream_id.take();
                let tail = finalized_messages.last().map(BaseMessage::id);
                self.answer = if self.tool_step || self.last_tail == tail {
                    None
                } else {
                    self.committed_answer(finalized_messages, stream_id, limit)
                };
                self.last_tail = tail;
                self.tool_step = false;
            }
            RenderEvent::BudgetWarning { .. } => {}
        }
    }

    fn deliver(&mut self, generation: &str, id: &str, content: &MessageContent, limit: usize) {
        // 即使正文为空，去重集合也不能无限增长。先检查键长度，再复制。
        let cost = generation
            .len()
            .saturating_add(id.len())
            .saturating_add(std::mem::size_of::<(String, String)>());
        let key = (!self.keys_exhausted && cost <= limit.min(DELIVERY_KEYS_MAX_BYTES))
            .then(|| (generation.to_owned(), id.to_owned()));
        if key.as_ref().is_some_and(|k| self.delivered.contains(k)) {
            return;
        }
        self.answer = None;
        self.stream_id = None;
        self.last_input_id = uuid::Uuid::parse_str(id).ok().map(MessageId::from);
        let Some(key) = key.filter(|_| cost <= self.key_bytes_left) else {
            if !self.keys_exhausted {
                warn_omitted("delivery_keys", self.key_bytes_left);
            }
            self.keys_exhausted = true;
            self.input = None;
            return;
        };
        self.key_bytes_left -= cost;
        if self.delivered.is_empty() {
            // 首次真实交付取代启动参数，包括无文本的多模态输入。
            self.input = Some(String::new());
        }
        self.delivered.insert(key);
        let Some(input) = &mut self.input else {
            return;
        };
        let separator = if input.is_empty() { "" } else { "\n" };
        let remaining = limit.saturating_sub(input.len() + separator.len());
        match visible_text(content, remaining) {
            Ok(text) if !text.is_empty() => {
                input.push_str(separator);
                input.push_str(&text);
            }
            Ok(_) => {}
            Err(()) => {
                // 输出半截问题会误导排查；已超限后也不再拼接后续问题。
                warn_omitted("input", limit);
                self.input = None;
            }
        }
    }

    fn committed_answer(
        &self,
        messages: &[BaseMessage],
        stream_id: Option<MessageId>,
        limit: usize,
    ) -> Option<String> {
        // 快照包含全部历史。不得向前找旧答复，也不把工具调用的说明当作本轮最终回答。
        let (
            BaseMessage::Ai {
                id,
                content,
                tool_calls,
                ..
            },
            preceding,
        ) = messages.split_last()?
        else {
            return None;
        };
        if !tool_calls.is_empty() || contains_tool(content) {
            return None;
        }
        if let Some(current) = stream_id {
            if *id != current {
                return None;
            }
        } else {
            // 流式片段允许丢弃；无片段时须证明答复位于本轮交付的 Human 消息之后。
            let delivered = self.last_input_id?;
            let latest_human = preceding.iter().rev().find_map(|message| match message {
                BaseMessage::Human { id, .. } => Some(*id),
                _ => None,
            });
            if latest_human != Some(delivered) {
                return None;
            }
        }
        match visible_text(content, limit) {
            Ok(text) => (!text.trim().is_empty()).then_some(text),
            Err(()) => {
                warn_omitted("answer", limit);
                None
            }
        }
    }
}

fn contains_tool(content: &MessageContent) -> bool {
    match content {
        MessageContent::Text(_) => false,
        MessageContent::Blocks(blocks) => blocks.iter().any(|b| {
            matches!(
                b,
                ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. }
            )
        }),
        MessageContent::Raw(values) => values.iter().any(|v| {
            matches!(
                v["type"].as_str(),
                Some(
                    "tool_use"
                        | "tool_result"
                        | "tool_call"
                        | "function_call"
                        | "function_call_output"
                )
            )
        }),
    }
}

// 与 MessageContent::text_content 保持同一可见性规则，逐块检查预算，避免先克隆全部内容。
fn visible_text(content: &MessageContent, limit: usize) -> Result<String, ()> {
    let mut result = String::new();
    let mut push = |text: &str| {
        if text.len() > limit - result.len() {
            return Err(());
        }
        result.push_str(text);
        Ok(())
    };
    match content {
        MessageContent::Text(text) => push(text)?,
        MessageContent::Blocks(blocks) => {
            for text in blocks.iter().filter_map(ContentBlock::as_text) {
                push(text)?;
            }
        }
        MessageContent::Raw(values) => {
            for value in values {
                if value["type"] == "text" {
                    if let Some(text) = value["text"].as_str() {
                        push(text)?;
                    }
                }
            }
        }
    }
    Ok(result)
}

fn warn_omitted(field: &str, limit_bytes: usize) {
    tracing::warn!(target: "langfuse::turn", field, limit_bytes, "turn content omitted: byte budget exceeded");
}

#[cfg(test)]
#[path = "turn_content_test.rs"]
mod tests;
