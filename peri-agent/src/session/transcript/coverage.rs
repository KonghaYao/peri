//! First-use coverage is a relation between committed history entries. A request
//! alone never changes it. Dropping or replacing that request needs no cleanup.

use std::collections::{HashMap, HashSet};

use super::{MessageTranscript, TranscriptEntry};
use crate::messages::{BaseMessage, MessageId};
use peri_acp_types::system_reminder::{ReminderAudience, ReminderCategory};
use sha2::{Digest, Sha256};

/// Only references travel with the response. The source body lives in history.
#[derive(Debug, Default, Clone)]
pub struct RequestReceipt(Vec<(MessageId, String)>);

#[cfg(test)]
thread_local! {
    static VERSION_HASHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Stream multimodal JSON into the digest. Encoding a second 15 MiB
// tool payload solely to compare its version would defeat bounded retention.
struct VersionWriter(Sha256);
impl std::io::Write for VersionWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn version(message: &BaseMessage) -> anyhow::Result<String> {
    #[cfg(test)]
    VERSION_HASHES.with(|count| count.set(count.get() + 1));
    // Use the actual model projection, including multimodal blocks, not its text preview.
    // The source ID is compared separately and may be remapped on fork.
    let mut writer = VersionWriter(Sha256::new());
    match message {
        BaseMessage::Human { content, .. } => {
            serde_json::to_writer(&mut writer, &("user", content))?
        }
        BaseMessage::Tool {
            tool_call_id,
            content,
            is_error,
            execution,
            subagent_failure,
            ..
        } => serde_json::to_writer(
            &mut writer,
            &(
                "tool",
                tool_call_id,
                content,
                is_error,
                execution,
                subagent_failure,
            ),
        )?,
        _ => serde_json::to_writer(&mut writer, message)?,
    };
    let digest = writer.0.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// 请求视图与已提交条目的同一投影比较：正常路径直接比较字段，避免每轮对
/// 受保护消息重算 SHA-256，同时拒绝同 ID 的局部/预览投影冒充原文。
fn same_projection(left: &BaseMessage, right: &BaseMessage) -> bool {
    match (left, right) {
        (BaseMessage::Human { content: left, .. }, BaseMessage::Human { content: right, .. }) => {
            left == right
        }
        (
            BaseMessage::Tool {
                tool_call_id: left_call,
                content: left_content,
                is_error: left_error,
                execution: left_execution,
                subagent_failure: left_failure,
                ..
            },
            BaseMessage::Tool {
                tool_call_id: right_call,
                content: right_content,
                is_error: right_error,
                execution: right_execution,
                subagent_failure: right_failure,
                ..
            },
        ) => {
            left_call == right_call
                && left_content == right_content
                && left_error == right_error
                && left_execution == right_execution
                && left_failure == right_failure
        }
        _ => version(left)
            .ok()
            .is_some_and(|left| version(right).ok().is_some_and(|right| left == right)),
    }
}

impl RequestReceipt {
    pub(crate) fn bind(self, message: &mut BaseMessage) {
        if let BaseMessage::Ai { used_inputs, .. } = message {
            *used_inputs = self.0;
        }
    }
}

impl MessageTranscript {
    /// 测试观察点：累计内容版本哈希次数。
    #[cfg(test)]
    pub(crate) fn version_hash_count() -> usize {
        VERSION_HASHES.with(std::cell::Cell::get)
    }

    /// 已提交条目的内容版本；正文不可变，按条目缓存避免每轮重复哈希。
    fn cached_entry_version(&self, entry: &TranscriptEntry) -> anyhow::Result<String> {
        let id = entry.id();
        let mut cache = self.version_cache.lock();
        if let Some(cached) = cache.get(&id) {
            return Ok(cached.clone());
        }
        let projected = entry.project_message_ref()?;
        let actual = version(projected.as_ref())?;
        cache.insert(id, actual.clone());
        Ok(actual)
    }

    /// Replay the same evidence after reload, rewind and fork. Old entries
    /// without evidence stay protected and never create activation rights.
    pub fn compact_protected_ids(&self) -> HashSet<MessageId> {
        let mut sources = HashMap::new();
        for entry in self.entries() {
            match entry {
                TranscriptEntry::Message(BaseMessage::Human { content, .. })
                    if !content.is_empty() =>
                {
                    sources.insert(entry.id(), entry);
                }
                TranscriptEntry::Message(BaseMessage::Tool { .. }) => {
                    sources.insert(entry.id(), entry);
                }
                TranscriptEntry::Reminder { reminder, .. }
                    // Required describes egress visibility. Informational MCP
                    // events can be visible without requiring a new answer.
                    if (reminder.as_reminder().category == ReminderCategory::Task
                        || reminder.as_reminder().kind == "alert_matched")
                        && entry.visible_to(ReminderAudience::Model) =>
                {
                    sources.insert(entry.id(), entry);
                }
                _ => {}
            }
            let used = match entry {
                TranscriptEntry::Message(BaseMessage::Ai { used_inputs, .. }) => {
                    used_inputs.as_slice()
                }
                _ => &[],
            };
            // A summary can replace an answer whose inputs lie before
            // the selected interval. Replay the original receipt, never
            // credit the summary itself with processing those inputs.
            let prior = self
                .projection_ref(entry.id())
                .and_then(|d| d.compact_range.as_ref())
                .map(|r| r.prior_receipts.as_slice())
                .unwrap_or_default();
            for (id, recorded) in used.iter().chain(prior) {
                if let Some(source) = sources.get(id) {
                    if self
                        .cached_entry_version(source)
                        .is_ok_and(|actual| actual == *recorded)
                    {
                        sources.remove(id);
                    }
                }
            }
        }
        sources.into_keys().collect()
    }

    /// Called while holding the read guard used to freeze the final request.
    pub(crate) fn request_receipt(
        &self,
        messages: &[BaseMessage],
    ) -> anyhow::Result<RequestReceipt> {
        let mut protected = self.compact_protected_ids();
        let mut included = Vec::new();
        for message in messages {
            let id = message.id();
            if !protected.remove(&id) {
                continue;
            }
            if let Some(entry) = self.get(id) {
                let projected = entry.project_message_ref()?;
                if same_projection(message, projected.as_ref()) {
                    included.push((id, self.cached_entry_version(entry)?));
                }
            }
        }
        Ok(RequestReceipt(included))
    }
}
