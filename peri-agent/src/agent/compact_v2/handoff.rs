//! Whole-prefix handoff compaction: replace the active prefix up to a protocol
//! safe tail boundary with one compact-information summary.
//!
//! The snapshot is frozen before the background summary call and validated
//! against the live transcript before publication. Removed entries are excluded
//! and point at the new summary so rewind/fork keep the original bodies.

use std::collections::HashSet;

use peri_acp_types::projection::CompactRange;
use peri_acp_types::store::{CompactionChange, MessageFlags};
use peri_acp_types::system_reminder::ReminderAudience;
use sha2::{Digest, Sha256};

use super::{generation, CompactConfig, MessageProjectionDirective, PROJECTION_POLICY_VERSION};
use crate::agent::token::estimate_request_tokens;
use crate::error::{AgentError, AgentResult};
use crate::messages::{BaseMessage, ContentBlock, MessageId};
use crate::session::{MessageTranscript, TranscriptEntry};

struct DigestWriter(Sha256);

impl std::io::Write for DigestWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct HandoffSnapshot {
    origin: (u64, u64),
    prefix_ids: Vec<MessageId>,
    version: [u8; 32],
    replaced_ids: Vec<MessageId>,
    source: (MessageId, MessageId),
    tail_budget: u64,
}

pub(crate) struct PreparedHandoff {
    pub(crate) change: CompactionChange,
    pub(crate) affected: usize,
}

/// 压缩后保留尾部的 token 预算。
///
/// 正常窗口（固定前缀低于比例阈值）除配置上限与窗口五分之一外，还要从比例
/// 阈值余量中扣除与摘要生成同源的窗口自适应长度目标，使压缩后的基础估算
/// （固定前缀 + 实际摘要 + 尾部）明显低于阈值。64k 窗口固定前缀约 22k 时目标
/// 约 9.9k、尾部约 9.7k，足以完整保留一批 8–10k 的并行 Read 结果；200k 窗口
/// 的目标仍是 16k、尾部维持 20k 上限。
///
/// 固定前缀本身已越过比例阈值时（32k 小窗口由冻结 system/工具定义主导），
/// 比例阈值已无法达到，尾部改按请求硬顶余量保留：硬顶扣除固定前缀、生效的
/// 窗口自适应摘要目标与一份确定性的工作余量（窗口 1/16），剩余预算留给最近
/// 活跃消息，使压缩后的请求仍有工作余量并能看到刚读到的工具结果。
pub(crate) fn tail_budget_tokens(
    config: &CompactConfig,
    context_window: Option<u32>,
    hard_cap_tokens: Option<u64>,
    fixed_prefix_tokens: u64,
) -> u64 {
    let configured = u64::from(config.compact_user_message_max_tokens);
    let Some(window_u32) = context_window.filter(|window| *window > 0) else {
        return configured;
    };
    let window = u64::from(window_u32);
    let cap = configured.min(window / 5);
    let ratio = config.effective_async_compact_threshold();
    if ratio <= 0.0 {
        return cap;
    }
    let threshold = (window as f64 * ratio).ceil() as u64;
    if fixed_prefix_tokens >= threshold {
        let hard_cap = hard_cap_tokens.unwrap_or_else(|| window.saturating_sub(window / 25));
        let summary_target = generation::SummaryWindow {
            context_window: Some(window_u32),
            hard_cap_tokens: Some(hard_cap),
            fixed_prefix_tokens,
        }
        .summary_target_tokens(config.summary_max_tokens);
        let work_margin = window / 16;
        return cap.min(
            hard_cap
                .saturating_sub(fixed_prefix_tokens)
                .saturating_sub(u64::from(summary_target))
                .saturating_sub(work_margin),
        );
    }
    let summary_target = generation::SummaryWindow {
        context_window: Some(window_u32),
        hard_cap_tokens: hard_cap_tokens.or_else(|| Some(window.saturating_sub(window / 25))),
        fixed_prefix_tokens,
    }
    .summary_target_tokens(config.summary_max_tokens);
    // 极小窗口或低阈值配置下不让摘要预留吃光尾部预算；64k/200k 目标低于此上限。
    let summary_reserve = u64::from(summary_target).min(threshold / 2);
    cap.min(
        threshold
            .saturating_sub(fixed_prefix_tokens)
            .saturating_sub(summary_reserve),
    )
}

fn stale() -> AgentError {
    AgentError::LlmError("Compact history changed. The original history was retained.".into())
}

fn active_own_ids(t: &MessageTranscript) -> Vec<MessageId> {
    t.entries()
        .iter()
        .skip(t.ancestor_len())
        .filter(|entry| !t.is_excluded(entry.id()))
        .map(TranscriptEntry::id)
        .collect()
}

fn fingerprint(t: &MessageTranscript, ids: &[MessageId]) -> AgentResult<[u8; 32]> {
    let mut writer = DigestWriter(Sha256::new());
    writer.0.update((t.ancestor_len() as u64).to_be_bytes());
    for id in ids {
        let row = t.get(*id).ok_or_else(stale)?;
        serde_json::to_writer(
            &mut writer,
            &(*id, row.project_message_ref()?, t.flags(*id)),
        )
        .map_err(anyhow::Error::from)?;
        writer.0.update(b"\n");
    }
    Ok(writer.0.finalize().into())
}

fn model_visible_projected(entry: &TranscriptEntry) -> AgentResult<Option<BaseMessage>> {
    if !entry.visible_to(ReminderAudience::Model) {
        return Ok(None);
    }
    Ok(Some(entry.project_message()?))
}

fn entry_tokens(entry: &TranscriptEntry) -> AgentResult<u64> {
    Ok(model_visible_projected(entry)?
        .map(|message| estimate_request_tokens(std::slice::from_ref(&message), &[]))
        .unwrap_or(0))
}

fn tool_result_ids(message: &BaseMessage) -> Vec<String> {
    let mut ids = Vec::new();
    if let BaseMessage::Tool { tool_call_id, .. } = message {
        ids.push(tool_call_id.clone());
    }
    for block in message.content_blocks() {
        if let ContentBlock::ToolResult { tool_use_id, .. } = block {
            ids.push(tool_use_id);
        }
    }
    ids
}

fn tool_call_ids(message: &BaseMessage) -> Vec<String> {
    let mut ids: Vec<String> = message
        .tool_calls()
        .iter()
        .map(|call| call.id.clone())
        .collect();
    for block in message.content_blocks() {
        if let ContentBlock::ToolUse { id, .. } = block {
            ids.push(id);
        }
    }
    ids
}

fn is_compaction_summary(t: &MessageTranscript, id: MessageId) -> bool {
    t.projection_ref(id)
        .and_then(|directive| directive.compact_range.as_ref())
        .is_some()
}

/// Advance the split past every tool result in the suffix whose call is in
/// the prefix. Keeping the exchange in the prefix honors the tail budget;
/// pulling the split backward would retain an oversized parallel tool batch
/// and shrink the prefix to nothing useful (often only the previous summary).
fn align_tool_pairing(entries: &[&TranscriptEntry], mut boundary: usize) -> usize {
    let mut calls = HashSet::new();
    for entry in &entries[..boundary] {
        if let Some(message) = entry.as_message() {
            calls.extend(tool_call_ids(message));
        }
    }
    let mut cursor = boundary;
    let mut scan = boundary;
    while scan < entries.len() {
        if let Some(message) = entries[scan].as_message() {
            if tool_result_ids(message).iter().any(|id| calls.contains(id)) {
                boundary = scan + 1;
            }
        }
        if boundary > cursor {
            for entry in &entries[cursor..boundary] {
                if let Some(message) = entry.as_message() {
                    calls.extend(tool_call_ids(message));
                }
            }
            cursor = boundary;
        }
        scan += 1;
    }
    boundary
}

impl HandoffSnapshot {
    pub(crate) fn tail_budget(&self) -> u64 {
        self.tail_budget
    }

    /// Capture the active own history and split it into compressed prefix and
    /// retained tail. The returned messages are the frozen summary input.
    pub(crate) fn capture(
        t: &MessageTranscript,
        config: &CompactConfig,
        context_window: Option<u32>,
        hard_cap_tokens: Option<u64>,
        fixed_prefix_tokens: u64,
    ) -> AgentResult<Option<(Self, Vec<BaseMessage>)>> {
        if t.has_staged() {
            return Ok(None);
        }
        let entries: Vec<&TranscriptEntry> = t
            .entries()
            .iter()
            .skip(t.ancestor_len())
            .filter(|entry| !t.is_excluded(entry.id()))
            .collect();
        if entries.is_empty() {
            return Ok(None);
        }

        let tail_budget =
            tail_budget_tokens(config, context_window, hard_cap_tokens, fixed_prefix_tokens);
        let mut boundary = entries.len();
        let mut used = 0u64;
        if tail_budget > 0 {
            for index in (0..entries.len()).rev() {
                let cost = entry_tokens(entries[index])?;
                if used.saturating_add(cost) > tail_budget {
                    break;
                }
                used = used.saturating_add(cost);
                boundary = index;
            }
        }
        if boundary == 0 && !entries.is_empty() {
            // The whole history fits the retention budget; a pending trigger
            // still compacts a prefix so the work makes progress and keeps at
            // least the newest entry as the unchanged tail when possible.
            boundary = if entries.len() > 1 {
                entries.len() - 1
            } else {
                entries.len()
            };
        }
        boundary = align_tool_pairing(&entries, boundary);
        if boundary == 0 {
            // Keeping the whole history as tail cannot compact anything; put
            // the complete paired exchange into the compressed prefix instead.
            boundary = entries.len();
        }

        let collect = |boundary: usize| -> AgentResult<(Vec<BaseMessage>, bool)> {
            let mut messages = Vec::new();
            let mut has_real = false;
            for entry in &entries[..boundary] {
                if let Some(message) = model_visible_projected(entry)? {
                    if !is_compaction_summary(t, entry.id()) {
                        has_real = true;
                    }
                    messages.push(message);
                }
            }
            Ok((messages, has_real))
        };
        let (mut messages, mut has_real) = collect(boundary)?;
        if !has_real && boundary < entries.len() {
            // The selected prefix would only regenerate an existing summary.
            // Take the remaining active history so a pending trigger still
            // makes progress; a lone summary has nothing left to compact.
            boundary = entries.len();
            let (all_messages, all_real) = collect(boundary)?;
            messages = all_messages;
            has_real = all_real;
        }
        if messages.is_empty() || !has_real {
            return Ok(None);
        }

        let prefix = &entries[..boundary];
        let prefix_ids = entries.iter().map(|entry| entry.id()).collect::<Vec<_>>();
        let version = fingerprint(t, &prefix_ids)?;
        let replaced_ids = prefix.iter().map(|entry| entry.id()).collect::<Vec<_>>();
        let source = (
            *replaced_ids.first().expect("non-empty prefix"),
            *replaced_ids.last().expect("non-empty prefix"),
        );
        Ok(Some((
            Self {
                origin: t.compact_prefix(),
                prefix_ids,
                version,
                replaced_ids,
                source,
                tail_budget,
            },
            messages,
        )))
    }

    pub(crate) fn prepare(
        &self,
        t: &MessageTranscript,
        summary: &str,
    ) -> AgentResult<PreparedHandoff> {
        let origin = t.compact_prefix();
        let current_ids = active_own_ids(t);
        if t.has_staged()
            || (origin.0 == self.origin.0 && origin != self.origin)
            || !current_ids.starts_with(&self.prefix_ids)
            || fingerprint(t, &self.prefix_ids)? != self.version
        {
            return Err(stale());
        }

        let summary_id = MessageId::new();
        let summary_message = generation::build_summary_message(summary, summary_id);
        let retained_sources: HashSet<MessageId> = t
            .entries()
            .iter()
            .take(t.ancestor_len())
            .filter(|entry| !t.is_excluded(entry.id()))
            .map(TranscriptEntry::id)
            .chain(
                current_ids
                    .iter()
                    .copied()
                    .filter(|id| !self.replaced_ids.contains(id)),
            )
            .collect();
        let mut prior_receipts = Vec::new();
        let mut push_receipt = |(source, version): &(MessageId, String)| {
            if retained_sources.contains(source)
                && !prior_receipts.iter().any(|(seen, _)| seen == source)
            {
                prior_receipts.push((*source, version.clone()));
            }
        };
        let mut flag_updates = Vec::with_capacity(self.replaced_ids.len() + 1);
        for id in &self.replaced_ids {
            let entry = t.get(*id).ok_or_else(stale)?;
            if let Some(BaseMessage::Ai { used_inputs, .. }) = entry.as_message() {
                for receipt in used_inputs {
                    push_receipt(receipt);
                }
            }
            if let Some(range) = t
                .projection_ref(*id)
                .and_then(|directive| directive.compact_range.as_ref())
            {
                for receipt in &range.prior_receipts {
                    push_receipt(receipt);
                }
            }
            let mut flags = t.flags(*id);
            flags.excluded = true;
            let mut directive =
                flags
                    .projection
                    .clone()
                    .unwrap_or_else(|| MessageProjectionDirective {
                        policy_version: PROJECTION_POLICY_VERSION,
                        ..Default::default()
                    });
            if directive.policy_version == 0 {
                directive.policy_version = PROJECTION_POLICY_VERSION;
            }
            directive.superseded_by = Some(summary_id);
            flags.projection = Some(directive);
            flag_updates.push((*id, flags));
        }
        let summary_directive = MessageProjectionDirective {
            policy_version: PROJECTION_POLICY_VERSION,
            compact_range: Some(Box::new(CompactRange {
                source: Some(self.source),
                after: None,
                prior_receipts,
            })),
            ..Default::default()
        };
        flag_updates.push((
            summary_id,
            MessageFlags {
                projection: Some(summary_directive),
                ..Default::default()
            },
        ));

        Ok(PreparedHandoff {
            change: CompactionChange {
                flag_updates,
                appended_messages: vec![summary_message],
            },
            affected: self.replaced_ids.len(),
        })
    }
}
