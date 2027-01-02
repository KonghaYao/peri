//! Legacy segment-selection helpers retained only for historical projection
//! tests. Production Async Compact uses `super::handoff` pure-prefix replacement.
//!

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use peri_acp_types::projection::CompactRange;
use peri_acp_types::store::{CompactionChange, MessageFlags};
use peri_acp_types::tools::{ContextRetention, ToolExecutionStatus};
use sha2::{Digest, Sha256};

use super::{generation, CompactConfig, MessageProjectionDirective, PROJECTION_POLICY_VERSION};
use crate::agent::token::estimate_request_tokens;
use crate::error::{AgentError, AgentResult};
use crate::messages::{BaseMessage, ContentBlock, MessageContent, MessageId};
use crate::session::MessageTranscript;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Segment {
    /// The full active prefix must still exist on reload. On the same instance a
    /// destructive mutation also invalidates an otherwise identical prefix.
    origin: (u64, u64),
    prefix_ids: Vec<MessageId>,
    range: Range<usize>,
    version: ([u8; 32], [u8; 32]),
    before: u64,
}

pub(crate) type Retention = HashMap<String, ContextRetention>;

fn eligible_message(
    t: &MessageTranscript,
    m: &BaseMessage,
    protected: &HashSet<MessageId>,
) -> bool {
    if protected.contains(&m.id())
        || t.is_truncated(m.id())
        || t.projection_ref(m.id()).is_some()
        || m.message_content().has_provider_state()
    {
        return false;
    }
    // Unsupported inline results or opaque replay blocks can have dependencies
    // outside this message. Only canonical Ai + Tool exchanges enter a segment.
    match m.message_content() {
        MessageContent::Raw(_) => false,
        MessageContent::Text(_) => true,
        MessageContent::Blocks(blocks) => {
            let mut canonical = m.tool_calls().iter();
            let mut embedded = false;
            for block in blocks {
                match block {
                    // Reasoning stays inside its own assistant message, so it
                    // travels with the exchange instead of blocking selection.
                    ContentBlock::Text { .. } | ContentBlock::Reasoning { .. } => {}
                    ContentBlock::ToolUse { id, name, input } => {
                        embedded = true;
                        if !canonical.next().is_some_and(|call| {
                            &call.id == id && &call.name == name && &call.arguments == input
                        }) {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
            !embedded || canonical.next().is_none()
        }
    }
}

fn units(
    t: &MessageTranscript,
    ids: &[MessageId],
    config: &CompactConfig,
    tools: &Retention,
) -> Vec<Range<usize>> {
    let mut protected = t.compact_protected_ids();
    // A retained predecessor is the stable ordering anchor for every summary.
    for id in ids {
        if let Some(after) = t
            .projection_ref(*id)
            .and_then(|p| p.compact_range.as_ref())
            .and_then(|r| r.after)
        {
            protected.insert(after);
        }
    }
    let message = |index: usize| t.get(*ids.get(index)?)?.as_message();
    let mut calls = HashSet::new();
    let mut results = HashSet::new();
    let mut ambiguous = HashSet::new();
    for entry in t.entries().iter().filter(|e| !t.is_excluded(e.id())) {
        let Some(m) = entry.as_message() else {
            continue;
        };
        for call in m.tool_calls() {
            if !calls.insert(&call.id) {
                ambiguous.insert(call.id.as_str());
            }
        }
        if let MessageContent::Blocks(blocks) = m.message_content() {
            for block in blocks {
                if let ContentBlock::ToolResult { tool_use_id, .. } = block {
                    // Inline exchanges may mix user text and results. Never
                    // remove a canonical call also referenced by one of them.
                    ambiguous.insert(tool_use_id.as_str());
                }
            }
        }
        if let BaseMessage::Tool { tool_call_id, .. } = m {
            if !results.insert(tool_call_id) {
                ambiguous.insert(tool_call_id.as_str());
            }
        }
    }
    let mut ranges = Vec::new();
    for i in 0..ids.len() {
        let Some(ai @ BaseMessage::Ai { tool_calls, .. }) = message(i) else {
            continue;
        };
        if !eligible_message(t, ai, &protected) {
            continue;
        }
        let mut remaining = HashSet::new();
        let mut policies = HashMap::new();
        if !tool_calls.iter().all(|call| {
            let name = call.name.to_lowercase();
            let Some(policy) = selectable_retention(&name, config, tools) else {
                return false;
            };
            !call.id.is_empty()
                && !ambiguous.contains(call.id.as_str())
                && remaining.insert(call.id.as_str())
                && {
                    policies.insert(call.id.as_str(), policy);
                    true
                }
        }) {
            continue;
        }
        let end = i + 1 + tool_calls.len();
        if (i + 1..end).all(|j| {
            let Some(
                m @ BaseMessage::Tool {
                    tool_call_id,
                    is_error: false,
                    execution,
                    subagent_failure: None,
                    ..
                },
            ) = message(j)
            else {
                return false;
            };
            let Some(policy) = policies.get(tool_call_id.as_str()) else {
                return false;
            };
            // A successful tool response can still acknowledge a running or
            // failed task; receipts also need a typed terminal state.
            let finished = match policy {
                ContextRetention::Recomputable => execution
                    .as_ref()
                    .is_none_or(|e| e.status == ToolExecutionStatus::Completed),
                ContextRetention::SideEffectReceipt => terminal_evidence(execution.as_ref()),
                _ => false,
            };
            finished
                && remaining.remove(tool_call_id.as_str())
                && eligible_message(t, m, &protected)
        }) && remaining.is_empty()
        {
            ranges.push(i..end);
        }
    }
    ranges
}

/// A configured retention may only add protection. The catalog remains
/// authoritative for which body may leave the active view.
fn selectable_retention(
    name: &str,
    config: &CompactConfig,
    tools: &Retention,
) -> Option<ContextRetention> {
    if config
        .excluded_tools
        .iter()
        .any(|excluded| excluded.eq_ignore_ascii_case(name))
    {
        return None;
    }
    let retention = *tools.get(name)?;
    // Restating the catalog value is allowed; any other configured policy
    // blocks selection instead of relaxing the catalog's protection.
    if config
        .tool_retention_map
        .get(name)
        .is_some_and(|configured| *configured != retention)
    {
        return None;
    }
    matches!(
        retention,
        ContextRetention::Recomputable | ContextRetention::SideEffectReceipt
    )
    .then_some(retention)
}

/// Side-effect receipts need typed terminal evidence; text and unknown
/// states never prove that the invocation cannot still mutate state.
fn terminal_evidence(execution: Option<&peri_acp_types::tools::ToolExecutionEvidence>) -> bool {
    execution.is_some_and(|evidence| {
        matches!(
            evidence.status,
            ToolExecutionStatus::Completed
                | ToolExecutionStatus::Failed
                | ToolExecutionStatus::Cancelled
                | ToolExecutionStatus::TimedOut
        )
    })
}

fn active_ids(t: &MessageTranscript) -> Vec<MessageId> {
    t.entries()
        .iter()
        .skip(t.ancestor_len())
        .filter(|entry| !t.is_excluded(entry.id()))
        .map(|entry| entry.id())
        .collect()
}

/// Hash serialized rows incrementally. A neighbouring protected media
/// message can be much larger than the selected segment itself.
struct VersionWriter(Sha256);

impl std::io::Write for VersionWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn fingerprint(
    t: &MessageTranscript,
    ids: &[MessageId],
    range: &Range<usize>,
) -> AgentResult<([u8; 32], [u8; 32])> {
    let mut source = VersionWriter(Sha256::new());
    let mut boundaries = VersionWriter(Sha256::new());
    for (index, id) in ids
        .iter()
        .enumerate()
        .take(range.end.saturating_add(1))
        .skip(range.start.saturating_sub(1))
    {
        let hash = if range.contains(&index) {
            &mut source
        } else {
            &mut boundaries
        };
        let row = t.get(*id).ok_or_else(stale)?;
        serde_json::to_writer(hash, &(*id, row.project_message_ref()?, t.flags(*id)))
            .map_err(anyhow::Error::from)?;
    }
    Ok((source.0.finalize().into(), boundaries.0.finalize().into()))
}

fn stale() -> AgentError {
    AgentError::LlmError("Compact history changed. The original messages were retained.".into())
}

/// A failed range must not crowd out independent work, or contribute to
/// projected savings. Keep only its identity and version, never its bodies.
#[derive(Clone, Default)]
pub(crate) struct RejectedRanges(HashMap<MessageId, (usize, [u8; 32])>);

impl RejectedRanges {
    pub(crate) fn insert(&mut self, segment: &Segment) {
        self.0.insert(
            segment.prefix_ids[segment.range.start],
            (segment.range.len(), segment.version.0),
        );
    }
}

impl Segment {
    #[cfg(test)]
    pub(crate) fn capture(
        t: &MessageTranscript,
        config: &CompactConfig,
        tools: &Retention,
        summary_limit: u64,
        required_saving: u64,
        min_window_gain: u64,
    ) -> AgentResult<Option<(Self, Vec<BaseMessage>)>> {
        Self::capture_excluding(
            t,
            config,
            tools,
            summary_limit,
            required_saving,
            &RejectedRanges::default(),
            min_window_gain,
        )
    }

    /// Compare fitting prefixes of independent runs of complete units.
    /// A barrier ends a candidate. Never concatenate around protected entries.
    pub(crate) fn capture_excluding(
        t: &MessageTranscript,
        config: &CompactConfig,
        tools: &Retention,
        summary_limit: u64,
        required_saving: u64,
        rejected: &RejectedRanges,
        min_window_gain: u64,
    ) -> AgentResult<Option<(Self, Vec<BaseMessage>)>> {
        if t.has_staged() {
            return Ok(None);
        }
        let ids = active_ids(t);
        let floor = estimate_request_tokens(
            &[generation::build_summary_message("x", MessageId::new())],
            &[],
        );
        let mut best = (floor, 0..0);
        let mut window = std::collections::VecDeque::<(Range<usize>, u64)>::new();
        let mut cost = 0u64;
        let mut reclaimable = 0u64;
        let mut deferred_start = None;
        let mut skip_until = 0;
        for unit in units(t, &ids, config, tools) {
            if unit.start < skip_until {
                continue;
            }
            if let Some(&(len, version)) = rejected.0.get(&ids[unit.start]) {
                let range = unit.start..unit.start + len;
                // Neighbouring messages may have changed since the failure.
                if range.end <= ids.len()
                    && fingerprint(t, &ids[range.clone()], &(0..len))?.0 == version
                {
                    skip_until = range.end;
                    continue;
                }
            }
            if window
                .back()
                .is_some_and(|(prior, _)| prior.end != unit.start)
            {
                window.clear();
                cost = 0;
            }
            let tokens = ids[unit.clone()]
                .iter()
                .map(|id| {
                    estimate_request_tokens(
                        std::slice::from_ref(t.get(*id).unwrap().message()),
                        &[],
                    )
                })
                .sum::<u64>();
            if tokens > summary_limit {
                continue;
            }
            reclaimable = reclaimable.saturating_add(tokens);
            // A summary permanently pins its predecessor. Sliding past a
            // useful prefix can strand that exchange when both must shrink.
            if deferred_start == Some(unit.start)
                || (cost > floor && cost.saturating_add(tokens) > summary_limit)
            {
                deferred_start = Some(unit.end);
                continue;
            }
            cost = cost.saturating_add(tokens);
            window.push_back((unit.clone(), tokens));
            while cost > summary_limit {
                let Some((_, size)) = window.pop_front() else {
                    break;
                };
                cost = cost.saturating_sub(size);
            }
            let range = window.front().unwrap().0.start..unit.end;
            // On equal gain the later window keeps a longer unchanged prefix,
            // so the provider can reuse more of its cached prompt.
            if cost > best.0 || (cost == best.0 && !best.1.is_empty() && range.start > best.1.start)
            {
                best = (cost, range);
            }
        }
        let (_, range) = best;
        // Even removing *all* eligible bodies cannot rescue a request whose
        // protected inputs alone exceed the budget. Leave its history intact.
        if range.is_empty()
            || reclaimable.saturating_sub(floor) < required_saving
            || best.0.saturating_sub(floor) < min_window_gain
        {
            return Ok(None);
        }
        let messages: Vec<_> = ids[range.clone()]
            .iter()
            .map(|id| t.get(*id).unwrap().message().clone())
            .collect();
        let before = estimate_request_tokens(&messages, &[]);
        let version = fingerprint(t, &ids, &range)?;
        Ok(Some((
            Self {
                origin: t.compact_prefix(),
                prefix_ids: ids,
                range,
                version,
                before,
            },
            messages,
        )))
    }

    pub(crate) fn prepare(
        &self,
        t: &MessageTranscript,
        config: &CompactConfig,
        tools: &Retention,
        summary: &str,
    ) -> AgentResult<(CompactionChange, u64)> {
        let origin = t.compact_prefix();
        let ids = active_ids(t);
        if t.has_staged()
            || (origin.0 == self.origin.0 && origin != self.origin)
            || !ids.starts_with(&self.prefix_ids)
            || fingerprint(t, &self.prefix_ids, &self.range)? != self.version
        {
            return Err(stale());
        }
        let mut next = self.range.start;
        for unit in units(t, &ids, config, tools) {
            if unit.start == next && unit.end <= self.range.end {
                next = unit.end;
            }
        }
        if next != self.range.end {
            return Err(stale());
        }
        let selected = &ids[self.range.clone()];
        let summary_id = MessageId::new();
        let message = generation::build_summary_message(summary, summary_id);
        let after = estimate_request_tokens(std::slice::from_ref(&message), &[]);
        if summary.trim().is_empty() || after >= self.before {
            return Err(AgentError::LlmError(
                "The summary would not reduce the context. Original history was retained.".into(),
            ));
        }
        let mut flag_updates = Vec::with_capacity(selected.len() + 1);
        let mut prior_receipts = Vec::new();
        let retained: HashSet<_> = t
            .entries()
            .iter()
            .take(t.ancestor_len())
            .filter(|entry| !t.is_excluded(entry.id()))
            .map(|entry| entry.id())
            .chain(ids[..self.range.start].iter().copied())
            .collect();
        for id in selected {
            if let Some(BaseMessage::Ai { used_inputs, .. }) =
                t.get(*id).and_then(|e| e.as_message())
            {
                prior_receipts.extend(
                    used_inputs
                        .iter()
                        .filter(|(source, _)| retained.contains(source))
                        .cloned(),
                );
            }
            flag_updates.push((
                *id,
                MessageFlags {
                    excluded: true,
                    projection: Some(MessageProjectionDirective {
                        policy_version: PROJECTION_POLICY_VERSION,
                        superseded_by: Some(summary_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ));
        }
        let range = CompactRange {
            source: Some((selected[0], selected[selected.len() - 1])),
            after: self.range.start.checked_sub(1).map(|i| ids[i]),
            prior_receipts,
        };
        flag_updates.push((
            summary_id,
            MessageFlags {
                projection: Some(MessageProjectionDirective {
                    policy_version: PROJECTION_POLICY_VERSION,
                    compact_range: Some(Box::new(range)),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ));
        Ok((
            CompactionChange {
                flag_updates,
                appended_messages: vec![message],
            },
            self.before - after,
        ))
    }
}
