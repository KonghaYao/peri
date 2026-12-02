//! Locate the actual text at the top of a resized viewport. Markdown reflows before ratatui
//! wraps its logical lines, so preserving the logical row number alone drifts at breakpoints.
use super::selection::SlotIndex;
use super::vm_cache_slot::VmCacheSlot;
use crate::kit::tui_render_unit::TuiRenderUnit;
use peri_tui_components::selection::{line_plain_text, wrap_row_byte_starts};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TextAnchor {
    excerpt: String,
    occurrence: usize,
    blank_rows: usize,
}

impl TextAnchor {
    pub(super) fn capture(
        index: &SlotIndex,
        slot: usize,
        cache: &VmCacheSlot,
        top: usize,
    ) -> Option<Self> {
        let layout = TextRows::read(index, slot, cache)?;
        let start = *layout.starts.get(top)?;
        let excerpt: String = layout.text.get(start..)?.chars().take(32).collect();
        if excerpt.is_empty() {
            return None;
        }
        let occurrence = layout.occurrences(&excerpt).position(|at| at == start)?;
        let row = layout.row_for(start);
        Some(Self {
            excerpt,
            occurrence,
            blank_rows: row.saturating_sub(top),
        })
    }

    pub(super) fn resolve(
        &self,
        index: &SlotIndex,
        slot: usize,
        cache: &VmCacheSlot,
    ) -> Option<usize> {
        let layout = TextRows::read(index, slot, cache)?;
        let start = layout.occurrences(&self.excerpt).nth(self.occurrence)?;
        let row = layout.row_for(start);
        let first = layout.starts.partition_point(|pos| *pos < start);
        Some(row - self.blank_rows.min(row.saturating_sub(first)))
    }
}

struct TextRows {
    text: String,
    // Byte starts in the same whitespace-independent text stream for each physical row.
    starts: Vec<usize>,
}

impl TextRows {
    fn occurrences<'a>(&'a self, excerpt: &'a str) -> impl Iterator<Item = usize> + 'a {
        // Overlaps are meaningful for a physical row beginning inside repeated text.
        self.text
            .char_indices()
            .filter_map(move |(at, _)| self.text[at..].starts_with(excerpt).then_some(at))
    }

    fn row_for(&self, byte: usize) -> usize {
        self.starts
            .partition_point(|start| *start <= byte)
            .saturating_sub(1)
    }

    fn read(index: &SlotIndex, slot: usize, cache: &VmCacheSlot) -> Option<Self> {
        let vm = index.canonical_items()?.get(slot)?;
        if !matches!(
            vm,
            TuiRenderUnit::TuiAssistantBubble(_) | TuiRenderUnit::TuiUserBubble(_)
        ) {
            return None;
        }
        let (grid, env) = index.render_inputs()?;
        let lines = cache.lines.as_ref()?;
        let mut rows = Self {
            text: String::new(),
            starts: Vec::with_capacity(cache.visual_rows),
        };
        for mapped in cache.wrap_map.iter() {
            let line = lines.line(mapped.logical_idx)?;
            let local = mapped.logical_idx.saturating_sub(index.header_local(slot));
            let semantic = super::render::semantic_line_text(env, vm, local, line, &grid)?;
            if mapped.visual_end == mapped.visual_start + 1 {
                rows.push(&semantic);
                continue;
            }
            let plain = line_plain_text(line);
            let prefix = plain.find(&semantic)?;
            let end = prefix + semantic.len();
            for pair in wrap_row_byte_starts(line, &plain, cache.wrap_width).windows(2) {
                let first = pair[0].clamp(prefix, end);
                let last = pair[1].clamp(prefix, end);
                rows.push(&plain[first..last]);
            }
        }
        (rows.starts.len() == cache.visual_rows).then_some(rows)
    }

    fn push(&mut self, text: &str) {
        self.starts.push(self.text.len());
        self.text
            .extend(text.chars().filter(|c| !c.is_whitespace()));
    }
}
