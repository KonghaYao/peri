//! Bounded, disposable child display data. Never changes model/tool input or history.

use super::{CurrentTurn, SubAgentAccumulator, ToolCardAccumulator};
use crate::kit::retained_bytes::SeenAllocations;
use crate::kit::subagent_preview::raw_input;
pub(crate) use crate::kit::subagent_preview::{DETAIL_BYTES, FIELD_BYTES, text};

pub(crate) fn tool(
    source: &TuiToolStarted,
    previous_todos: Option<&crate::kit::tool_semantics::TodoSnapshot>,
) -> (ToolCardAccumulator, bool) {
    let (summary, mut omitted) = text(&source.input_summary, FIELD_BYTES);
    let raw_input = raw_input(&source.raw_input, &mut omitted);
    let (name, name_omitted) = text(&source.tool_name, 256);
    omitted |= name_omitted;
    let previous_fits = previous_todos.is_none_or(|todos| {
        std::mem::size_of_val(todos.items())
            + todos
                .items()
                .iter()
                .map(|item| {
                    item.content.capacity() + item.active_form.as_ref().map_or(0, String::capacity)
                })
                .sum::<usize>()
            <= FIELD_BYTES
    });
    omitted |= !previous_fits;
    let mut tool = ToolCardAccumulator::with_input(
        source.tool_id.clone(),
        name.to_owned(),
        summary.to_owned(),
        raw_input,
        previous_todos.filter(|_| previous_fits),
    );
    if omitted {
        tool.presentation = crate::kit::tui_render_unit::TuiToolPresentation::Generic;
    }
    (tool, omitted)
}

impl SubAgentAccumulator {
    pub(crate) fn mark_preview_omitted(&mut self) {
        self.preview_omitted = true;
        // Stopped previews have no raw duplicate. Preserve their sole frozen body.
        let cached = self.cached_view_model.take().map(|mut unit| {
            if let crate::kit::tui_render_unit::TuiRenderUnit::TuiSubAgentGroup(group) = &mut unit {
                group.preview_omitted = true;
                group.recompute_hash();
            }
            unit
        });
        self.cached_view_model.replace(cached);
    }

    pub(crate) fn preview_reserved(&self) -> usize {
        let mut bytes = self
            .child_turn
            .preview_memory_bytes()
            .saturating_add(self.projection.reserved_bytes());
        if let Some(vm) = self.cached_view_model.borrow().as_ref() {
            bytes = bytes.saturating_add(crate::kit::retained_bytes::retained_unit_bytes(
                vm,
                &mut SeenAllocations::default(),
            ));
        }
        bytes
    }

    pub(crate) fn release_preview(&mut self) {
        self.projection = Default::default();
        self.child_turn = CurrentTurn::new();
        self.cached_view_model.replace(None);
        self.preview_omitted = true;
    }

    pub(super) fn admit_preview_text<'a>(&mut self, value: &'a str) -> &'a str {
        let (retained, omitted) = text(value, FIELD_BYTES);
        self.preview_omitted |= omitted;
        if self
            .preview_reserved()
            .saturating_add(retained.len().saturating_mul(4))
            > DETAIL_BYTES
        {
            self.release_preview();
        }
        retained
    }

    pub(super) fn bound_preview(&mut self) {
        if self.preview_reserved() > DETAIL_BYTES {
            self.release_preview();
        }
    }

    pub(crate) fn seal_preview(&mut self) {
        self.bound_preview();
        let frozen = self.view_model();
        // Keep only the immutable bounded view after stopping, not its raw duplicate.
        self.projection = Default::default();
        self.child_turn = CurrentTurn::new();
        self.cached_view_model.replace(Some(frozen));
        self.bound_preview();
    }
}

use crate::kit::stream_data::TuiToolStarted;
