use std::collections::HashSet;
use std::sync::Arc;

use peri_acp_types::store::PersistedPayload;

use crate::agent::react::AgentOutput;
use crate::messages::{BaseMessage, MessageId};
use crate::session::{MessageTranscript, Session, TranscriptEntry};

// ─── 工具函数（自 tool/mod.rs / mod.rs 迁移） ──────────────────────────────

/// 从 session transcript 提取最后一条非空 AI 消息文本（P1-11: 各执行路径共用）。
#[must_use]
pub fn extract_last_ai_text(session: &Arc<Session>) -> String {
    let transcript = session.transcript();
    let tx = transcript.read();
    last_ai_text(tx.visible_messages().into_iter())
}

fn last_ai_text<'a>(messages: impl DoubleEndedIterator<Item = &'a BaseMessage>) -> String {
    messages
        .rev()
        .filter(|message| matches!(message, BaseMessage::Ai { .. }))
        .map(|message| message.content())
        .find(|text| !text.trim().is_empty())
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

fn own_messages(transcript: &MessageTranscript) -> impl DoubleEndedIterator<Item = &BaseMessage> {
    transcript.entries()[transcript.ancestor_len()..]
        .iter()
        .filter_map(TranscriptEntry::as_message)
}

/// Stable IDs distinguish previous executions even when compaction removes or reorders entries.
pub struct ChildRunReplies {
    prior_ai: HashSet<MessageId>,
}

impl ChildRunReplies {
    pub(super) fn capture(transcript: &MessageTranscript) -> Self {
        Self::capture_messages(own_messages(transcript))
    }

    /// 冷恢复的有效快照包含冻结的祖先区和本线程历史。两者的旧 AI 都不能成为本轮结果。
    #[must_use]
    pub fn capture_active(payloads: &[PersistedPayload]) -> Self {
        Self::capture_messages(payloads.iter().filter_map(PersistedPayload::as_message))
    }

    fn capture_messages<'a>(messages: impl Iterator<Item = &'a BaseMessage>) -> Self {
        Self {
            prior_ai: messages
                .filter(|message| matches!(message, BaseMessage::Ai { .. }))
                .map(BaseMessage::id)
                .collect(),
        }
    }

    pub(super) fn latest_text(&self, transcript: &MessageTranscript) -> String {
        self.latest_new_text(
            own_messages(transcript).filter(|message| !transcript.flags(message.id()).excluded),
        )
    }

    /// 仅接受持久化屏障后的有效快照，已排除条目不会出现在其中。
    #[must_use]
    pub fn latest_active_text(&self, payloads: &[PersistedPayload]) -> String {
        self.latest_new_text(payloads.iter().filter_map(PersistedPayload::as_message))
    }

    fn latest_new_text<'a>(
        &self,
        messages: impl DoubleEndedIterator<Item = &'a BaseMessage>,
    ) -> String {
        last_ai_text(messages.filter(|message| !self.prior_ai.contains(&message.id())))
    }
}

/// 从 session transcript 统计 subagent 实际执行的工具调用次数。
///
/// 遍历 `visible_messages()` 中所有 `BaseMessage::Tool` 条目——每条对应一次
/// 工具执行（含成功和失败）。
#[must_use]
pub fn count_tool_calls_from_session(session: &Arc<Session>) -> usize {
    let transcript = session.transcript();
    let tx = transcript.read();
    tx.visible_messages()
        .iter()
        .filter(|m| matches!(m, BaseMessage::Tool { .. }))
        .count()
}

/// Parent-visible notice for a bounded handoff: identity, retained obligations and
/// the explicit resume path. Never claims the pending work completed.
#[must_use]
pub fn format_handoff_notice(
    receipt: &crate::session::subagent::types::ChildHandoffReceipt,
) -> String {
    let tasks = if receipt.tasks.is_empty() {
        "none (retained queue messages are recorded in the handoff reminder)".to_string()
    } else {
        receipt
            .tasks
            .iter()
            .map(|task| task.task_id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "child_thread_id: {child}\nstatus: incomplete\npending_tasks: {tasks}\n\
         resource_owner: {owner}\nretained_messages: {messages}\n\
         unprocessed_tool_calls: {tool_calls}\n\
         The current run has ended and the delegation is incomplete. Shell tasks keep their real \
         state and are not cancelled automatically. Late results stay in the child queue and do not \
         resume the old run. Query or cancel the tasks, or explicitly resume with \
         Agent(resume_thread_id: {child}, prompt: ...).",
        child = receipt.child_thread_id,
        owner = receipt.owner_session_id,
        messages = receipt.message_ids.len(),
        tasks = tasks,
        tool_calls = receipt.unprocessed_tool_calls.join(", "),
    )
}

/// Format sub-agent execution result as a summary string returned to the parent agent.
#[must_use]
pub fn format_subagent_result(output: &AgentOutput) -> String {
    if output.tool_calls.is_empty() {
        return output.text.clone();
    }

    let mut tool_counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (call, _) in &output.tool_calls {
        *tool_counts.entry(call.name.as_str()).or_insert(0) += 1;
    }

    let mut tools: Vec<_> = tool_counts.into_iter().collect();
    tools.sort_by_key(|b| std::cmp::Reverse(b.1));

    let tool_summary = tools
        .into_iter()
        .map(|(name, count)| format!("{} {} times", name, count))
        .collect::<Vec<_>>()
        .join(", ");

    format!(
        "[Sub-agent executed {} tool calls: {}]\n\n{}",
        output.tool_calls.len(),
        tool_summary,
        output.text
    )
}
