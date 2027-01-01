use super::{CurrentTurn, TurnSegment};
use crate::kit::display_retention::DisplayBudget;
use crate::kit::tui_render_unit::TuiSystemNote;

impl CurrentTurn {
    /// Remove system notes identified by a stable content marker hash.
    ///
    /// Used for transient status rows (e.g. compacting indicator) that are
    /// replaced or cleared once an authoritative terminal event arrives.
    pub(crate) fn remove_system_note_by_hash(&mut self, content_hash: u64) -> bool {
        let pending_before = self.pending_notes.len();
        self.pending_notes
            .retain(|note| note.content_hash != content_hash);
        let mut removed = self.pending_notes.len() != pending_before;
        let segments_before = self.segments.len();
        self.segments.retain(|segment| {
            !matches!(
                segment,
                TurnSegment::SystemNote {
                    content_hash: hash,
                    ..
                } if *hash == content_hash
            )
        });
        if self.segments.len() != segments_before {
            removed = true;
            // Segment indices shift; rebuild the projection cache from scratch.
            self.cached_view_models = im::Vector::new();
        }
        if removed {
            self.invalidate_cache();
        }
        removed
    }

    /// Whether a system note with `content_hash` is present in this turn.
    pub(crate) fn has_system_note_by_hash(&self, content_hash: u64) -> bool {
        self.pending_notes
            .iter()
            .any(|note| note.content_hash == content_hash)
            || self.segments.iter().any(|segment| {
                matches!(
                    segment,
                    TurnSegment::SystemNote { content_hash: hash, .. } if *hash == content_hash
                )
            })
    }

    /// Whether the turn is empty apart from a single system note with `content_hash`.
    pub(crate) fn is_empty_or_only_system_note(&self, content_hash: u64) -> bool {
        if !self.text.is_empty()
            || !self.reasoning.is_empty()
            || !self.tool_cards.is_empty()
            || !self.subagents.is_empty()
            || !self.pending_subagent_groups.is_empty()
        {
            return false;
        }
        let note_count = self.pending_notes.len() + self.segments.len();
        note_count == 1
            && self
                .pending_notes
                .iter()
                .all(|note| note.content_hash == content_hash)
            && self.segments.iter().all(|segment| {
                matches!(
                    segment,
                    TurnSegment::SystemNote {
                        content_hash: hash,
                        ..
                    } if *hash == content_hash
                )
            })
    }

    pub(crate) fn bound_system_notes(&mut self, budget: &mut DisplayBudget) -> bool {
        let mut pending_remove = Vec::new();
        {
            let iteration_items = self.pending_notes.iter().enumerate().rev();
            for (index, note) in iteration_items {
                if !budget.retain(std::mem::size_of::<TuiSystemNote>() + note.text.capacity()) {
                    pending_remove.push(index);
                }
            }
        }
        for &index in &pending_remove {
            self.pending_notes.remove(index);
        }
        let mut segment_remove = Vec::new();
        {
            let iteration_items = self.segments.iter().enumerate().rev();
            for (index, segment) in iteration_items {
                if let TurnSegment::SystemNote { text, .. } = segment
                    && !budget.retain(std::mem::size_of::<TuiSystemNote>() + text.capacity())
                {
                    segment_remove.push(index);
                }
            }
        }
        for &index in &segment_remove {
            self.segments.remove(index);
        }
        let changed = !pending_remove.is_empty() || !segment_remove.is_empty();
        if changed {
            // Segment indices changed; discard the projection as well as source bodies.
            self.cached_view_models = im::Vector::new();
            self.pending_notes.shrink_to_fit();
            self.segments.shrink_to_fit();
            self.invalidate_cache();
        }
        changed
    }
}
