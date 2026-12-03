use std::sync::Arc;

use super::{
    grid::GridSpec, selection::SlotIndex, transcript::TimelineLayout, vm_cache_slot::VmCacheSlot,
};
use crate::kit::atoms::{TranscriptPublication, ViewModelsSnapshot};
use crate::kit::entry_render_cache::EntryRenderContext;

/// Per-viewport owner of the measured index, resident slots, cache budget and visibility.
#[derive(Default)]
pub(crate) struct TimelineStore {
    pub(crate) layout: TimelineLayout,
    slots: Vec<VmCacheSlot>,
}

// Event handlers can inspect the frame's slots but cannot mutate them independently from
// the layout, invalidation and residency accounting.
impl std::ops::Deref for TimelineStore {
    type Target = [VmCacheSlot];

    fn deref(&self) -> &Self::Target {
        &self.slots
    }
}

impl TimelineStore {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare(
        &mut self,
        snapshot: &ViewModelsSnapshot,
        publication: &TranscriptPublication,
        grid: GridSpec,
        width: u16,
        context: EntryRenderContext,
        frame: u64,
        reset: u64,
        scroll_y: usize,
        height: usize,
        follow_bottom: bool,
    ) -> Arc<SlotIndex> {
        let index = self.layout.prepare(
            snapshot,
            publication,
            &mut self.slots,
            grid,
            width,
            context,
            frame,
            reset,
            scroll_y,
            height,
            follow_bottom,
        );
        if self.slots.capacity() > self.slots.len().saturating_mul(2) {
            self.slots.shrink_to_fit();
            self.layout.release_excess_metadata();
        }
        index
    }

    pub(crate) fn warm_visible(
        &mut self,
        snapshot: &ViewModelsSnapshot,
        top: usize,
        height: usize,
    ) -> Arc<SlotIndex> {
        self.layout
            .warm_visible(snapshot, &mut self.slots, top, height)
    }

    #[cfg(test)]
    pub(crate) fn render_cache_budgets() -> (usize, usize) {
        TimelineLayout::render_cache_budgets()
    }

    #[cfg(test)]
    pub(super) fn from_fixture_slots(slots: Vec<VmCacheSlot>) -> Self {
        Self {
            slots,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn evict_for_test(&mut self, slot: usize) {
        self.layout.forget_fixture_slot(slot);
        self.slots[slot].evict();
    }
}
