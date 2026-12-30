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

impl RequestReceipt {
    pub(crate) fn bind(self, message: &mut BaseMessage) {
        if let BaseMessage::Ai { used_inputs, .. } = message {
            *used_inputs = self.0;
        }
    }
}

impl MessageTranscript {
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
                if sources.get(id).is_some_and(|source| {
                    source
                        .project_message_ref()
                        .and_then(|m| version(&m))
                        .is_ok_and(|actual| actual == *recorded)
                }) {
                    sources.remove(id);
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
                let actual = version(message)?;
                if version(entry.project_message_ref()?.as_ref())? == actual {
                    included.push((id, actual));
                }
            }
        }
        Ok(RequestReceipt(included))
    }
}
