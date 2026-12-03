use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use ratatui_kit::prelude::ComponentDrawer;
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::widgets::{Paragraph, Wrap};

use super::plain;
use crate::kit::atoms::{TranscriptPublication, ViewModelsSnapshot};
use crate::kit::entry_render_cache::{EntryRenderContext, EntrySurface, RenderEnv};
use crate::kit::message_area::grid::GridSpec;
use crate::kit::message_area::surface_interaction::SurfaceFrame;
use crate::kit::message_area::{TimelineStore, apply_fold_override};
use crate::kit::tui_render_unit::{
    FoldKey, FoldState, FoldToggle, TuiRenderUnit, TuiSubAgentGroup, fold_state_of, toggle_fold,
};

/// The panel owns its chrome, local folds and source publication. Layout, cache residency,
/// rich artifacts and viewport reflow use the same store and slot representation as chat.
#[derive(Default)]
pub(in super::super) struct DetailRenderCache {
    instance_id: String,
    pub(super) grid: GridSpec,
    pub(super) source: im::Vector<TuiRenderUnit>,
    pub(super) snapshot: ViewModelsSnapshot,
    pub(super) timeline: TimelineStore,
    pub(super) header: Vec<Line<'static>>,
    pub(super) plain: Option<plain::TextLayout>,
    pub(super) folds: HashMap<FoldKey, FoldState>,
    pub(super) focused: Option<usize>,
    dirty_from: Option<usize>,
    source_changed: bool,
    viewport_top: usize,
    viewport_height: usize,
    relocated: Option<usize>,
}

impl DetailRenderCache {
    pub(in super::super) fn set_viewport(&mut self, top: usize, height: usize) {
        self.viewport_top = top;
        self.viewport_height = height;
    }

    pub(in super::super) fn take_relocated_top(&mut self) -> Option<usize> {
        self.relocated.take()
    }

    #[cfg(test)]
    pub(in super::super) fn prepare(
        &mut self,
        group: &TuiSubAgentGroup,
        grid: &GridSpec,
        theme: Arc<peri_theme::theme::ThemeDefinition>,
        language: u64,
        header: Vec<Line<'static>>,
    ) -> bool {
        self.prepare_with_env(group, grid, RenderEnv::capture(theme, language), header)
    }

    pub(in super::super) fn prepare_with_env(
        &mut self,
        group: &TuiSubAgentGroup,
        grid: &GridSpec,
        env: RenderEnv,
        header: Vec<Line<'static>>,
    ) -> bool {
        let old_header = self.header.len();
        let switched = self.instance_id != group.instance_id || self.plain.is_some();
        if switched {
            *self = Self {
                instance_id: group.instance_id.clone(),
                viewport_top: self.viewport_top,
                viewport_height: self.viewport_height,
                ..Self::default()
            };
        }
        let previous_generation = self.snapshot.generation;
        let stable =
            crate::kit::tui_render_unit::common_render_prefix(&self.source, &group.view_models);
        let incoming = stable != self.source.len() || stable != group.view_models.len();
        self.source_changed = incoming && !switched;
        let dirty = self.dirty_from.take();
        let changed_from = dirty.map_or(stable, |slot| slot.min(stable));
        if incoming || dirty.is_some() {
            self.update_snapshot(&group.view_models, stable, changed_from);
        }
        self.grid = *grid;
        self.header = header;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        group.instance_id.hash(&mut hasher);
        let frame = env.frame;
        let context = EntryRenderContext {
            env: env.for_detail(&group.instance_id),
            occurrence: hasher.finish(),
            surface: EntrySurface::Detail,
            image_area_height: u16::try_from(self.viewport_height)
                .unwrap_or(u16::MAX)
                .max(1),
        };
        let publication = TranscriptPublication {
            generation: self.snapshot.generation,
            previous_generation,
            changed_from,
            ..Default::default()
        };
        let old_body_top = self.viewport_top.saturating_sub(old_header);
        let hidden_by_header = self.header.len().saturating_sub(self.viewport_top);
        let body_height = self.viewport_height.saturating_sub(hidden_by_header);
        self.timeline.prepare(
            &self.snapshot,
            &publication,
            *grid,
            grid.line_width(),
            context,
            frame,
            0,
            old_body_top,
            body_height,
            false,
        );
        let body_anchor = self.timeline.layout.take_relocated_row();
        self.relocated = if !switched && self.viewport_top >= old_header {
            body_anchor
                .or_else(|| (old_header != self.header.len()).then_some(old_body_top))
                .map(|body| self.header.len().saturating_add(body))
        } else {
            None
        };
        switched
    }

    fn update_snapshot(
        &mut self,
        items: &im::Vector<TuiRenderUnit>,
        stable: usize,
        changed_from: usize,
    ) {
        if !self.folds.is_empty() && stable < self.source.len() {
            let mut removed: HashSet<_> = (stable..self.source.len())
                .filter_map(|i| FoldKey::of(&self.source[i]))
                .filter(|key| self.folds.contains_key(key))
                .collect();
            for key in (stable..items.len()).filter_map(|i| FoldKey::of(&items[i])) {
                removed.remove(&key);
            }
            for key in removed {
                self.folds.remove(&key);
            }
        }
        if let Some(slot) = self.focused.filter(|slot| *slot >= stable) {
            self.focused = self.source.get(slot).and_then(FoldKey::of).and_then(|key| {
                (stable..items.len()).find(|&i| FoldKey::of(&items[i]).as_ref() == Some(&key))
            });
        }
        self.source = items.clone();
        if self.folds.is_empty() {
            self.snapshot.items = items.clone();
        } else {
            self.snapshot.items.truncate(changed_from);
            self.snapshot.items.append(items.skip(changed_from));
            for index in changed_from..items.len() {
                if let Some(fold) = FoldKey::of(&items[index]).and_then(|key| self.folds.get(&key))
                {
                    apply_fold_override(&mut self.snapshot.items[index], *fold);
                }
            }
        }
        self.snapshot.generation = self.snapshot.generation.wrapping_add(1);
    }

    pub(in super::super) fn clear(&mut self, header: Vec<Line<'static>>) {
        *self = Self {
            header,
            ..Self::default()
        };
    }

    pub(in super::super) fn prepare_text(
        &mut self,
        header: Vec<Line<'static>>,
        text: Arc<str>,
        width: usize,
    ) {
        if self
            .plain
            .as_ref()
            .is_some_and(|layout| layout.matches(&text, width))
        {
            self.header = header;
            return;
        }
        *self = Self {
            header,
            plain: Some(plain::TextLayout::new(text, width)),
            ..Self::default()
        };
    }

    pub(in super::super) fn height(&self) -> usize {
        self.header
            .len()
            .saturating_add(self.plain.as_ref().map_or_else(
                || self.timeline.layout.index().total_visual(),
                plain::TextLayout::height,
            ))
    }

    pub(in super::super) fn focused(&self) -> Option<usize> {
        self.focused
    }

    pub(in super::super) fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub(in super::super) fn source_changed(&self) -> bool {
        self.source_changed
    }

    pub(in super::super) fn focused_subagent(&self) -> Option<&TuiSubAgentGroup> {
        match self.source.get(self.focused?)? {
            TuiRenderUnit::TuiSubAgentGroup(group) => Some(group),
            _ => None,
        }
    }

    pub(in super::super) fn subagent_at(&self, row: usize) -> Option<&TuiSubAgentGroup> {
        match self.source.get(self.header_hit(row)?)? {
            TuiRenderUnit::TuiSubAgentGroup(group) => Some(group),
            _ => None,
        }
    }

    pub(in super::super) fn focus_next(&mut self, backwards: bool) -> Option<usize> {
        let len = self.source.len();
        if len == 0 {
            return None;
        }
        let start = self.focused.unwrap_or(if backwards { 0 } else { len - 1 });
        for step in 1..=len {
            let index = if backwards {
                (start + len - step % len) % len
            } else {
                (start + step) % len
            };
            if FoldKey::of(&self.source[index]).is_some() {
                self.focused = Some(index);
                return Some(self.header.len().saturating_add(self.header_offset(index)));
            }
        }
        None
    }

    pub(in super::super) fn toggle_focused(&mut self, preview: bool) -> bool {
        let Some(index) = self.focused else {
            return false;
        };
        let vm = &self.source[index];
        let Some(key) = FoldKey::of(vm) else {
            return false;
        };
        // Nested groups have their own navigation target, activated by the host.
        if matches!(key, FoldKey::SubAgent(_)) {
            return false;
        }
        let Some(current) = self.folds.get(&key).copied().or_else(|| fold_state_of(vm)) else {
            return false;
        };
        let toggle = if preview {
            FoldToggle::Preview
        } else {
            FoldToggle::Expand
        };
        self.folds.insert(key, toggle_fold(current, toggle));
        self.dirty_from = Some(self.dirty_from.map_or(index, |old| old.min(index)));
        true
    }

    fn header_hit(&self, row: usize) -> Option<usize> {
        let row = row.checked_sub(self.header.len())?;
        let index = self.timeline.layout.index();
        let slot = index.visual_lookup(row)?;
        (slot.local_logical == index.header_local(slot.slot_index)).then_some(slot.slot_index)
    }

    pub(in super::super) fn click_fold_header(&mut self, row: usize) -> bool {
        let Some(slot) = self.header_hit(row) else {
            return false;
        };
        let Some(key) = FoldKey::of(&self.source[slot]) else {
            return false;
        };
        if matches!(key, FoldKey::SubAgent(_)) {
            return false;
        }
        self.focused = Some(slot);
        self.toggle_focused(false)
    }

    pub(super) fn slot_start(&self, slot: usize) -> usize {
        self.timeline
            .layout
            .index()
            .slot_visual_start(slot)
            .unwrap_or_else(|| self.timeline.layout.index().total_visual())
    }

    pub(super) fn header_offset(&self, slot: usize) -> usize {
        self.timeline
            .layout
            .index()
            .header_visual(slot)
            .unwrap_or_else(|| self.slot_start(slot))
    }

    #[cfg(test)]
    pub(super) fn slots_for(&self, rows: Range<usize>) -> Range<usize> {
        self.timeline
            .layout
            .index()
            .visible_slots(rows.start, rows.len())
    }

    fn warm_visible(&mut self, rows: Range<usize>) -> Range<usize> {
        let index = self
            .timeline
            .warm_visible(&self.snapshot, rows.start, rows.len());
        self.timeline
            .layout
            .trace_work("subagent", self.snapshot.generation);
        index.visible_slots(rows.start, rows.len())
    }

    /// Geometry of the rich timeline excludes the identity/header and uses body-local rows.
    pub(in super::super) fn body_frame(&self, area: Rect, top: usize) -> Option<SurfaceFrame<'_>> {
        if self.plain.is_some() || self.timeline.is_empty() {
            return None;
        }
        let header_visible = self
            .header
            .len()
            .saturating_sub(top)
            .min(usize::from(area.height)) as u16;
        let body = Rect {
            width: area.width.min(self.grid.line_width()),
            y: area.y.saturating_add(header_visible),
            height: area.height - header_visible,
            ..area
        };
        (!body.is_empty()).then_some(SurfaceFrame {
            slots: &self.timeline,
            index: self.timeline.layout.index(),
            snapshot: &self.snapshot,
            grid: self.grid,
            area: body,
            top: top.saturating_sub(self.header.len()),
        })
    }

    pub(in super::super) fn draw(
        &mut self,
        drawer: &mut ComponentDrawer,
        area: Rect,
        top: usize,
        selection: &crate::kit::text_selection::TextSelection,
    ) {
        let bottom = top.saturating_add(area.height as usize).min(self.height());
        {
            let iteration_items = top..bottom.min(self.header.len());
            for index in iteration_items {
                drawer.render_widget(
                    Paragraph::new(self.header[index].clone()),
                    Rect {
                        y: area.y.saturating_add((index - top) as u16),
                        height: 1,
                        ..area
                    },
                );
            }
        }
        let header_height = self.header.len();
        let content_rows = top.saturating_sub(header_height)..bottom.saturating_sub(header_height);
        if let Some(plain) = &self.plain {
            {
                let iteration_items = plain.lines(content_rows.clone()).into_iter().enumerate();
                for (index, line) in iteration_items {
                    drawer.render_widget(
                        Paragraph::new(line),
                        Rect {
                            y: area.y.saturating_add(
                                (header_height + content_rows.start + index - top) as u16,
                            ),
                            height: 1,
                            ..area
                        },
                    );
                }
            }
            return;
        }
        if self.timeline.is_empty() {
            return;
        }
        self.warm_visible(content_rows);
        let Some(frame) = self.body_frame(area, top) else {
            return;
        };
        let Some((first, last, leading)) = frame
            .index
            .viewport_logical_range(frame.top, usize::from(frame.area.height))
        else {
            return;
        };
        let env = self
            .timeline
            .layout
            .environment()
            .expect("a prepared body has a render environment");
        let paint = crate::kit::message_area::selection::SelectionPaint::new(
            frame.index,
            selection,
            frame.area.width,
            env.caps.color,
            env.theme.semantic.surface.selection,
        );
        let mut lines = Vec::with_capacity(last - first + 1);
        frame.index.visit_lines(first..=last, |row, line| {
            let mut line = paint.line(&row, line);
            if self.focused == Some(row.slot_index) {
                crate::kit::message_area::selection::mark_entry_focus(
                    &mut line,
                    env.caps.color,
                    env.theme.semantic.surface.selection,
                );
            }
            lines.push(line);
        });
        drawer.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((u16::try_from(leading).unwrap_or(u16::MAX), 0)),
            frame.area,
        );
    }

    #[cfg(test)]
    pub(super) fn visible_lines(&mut self, rows: Range<usize>) -> Vec<Line<'static>> {
        if self.timeline.is_empty() {
            return Vec::new();
        }
        self.warm_visible(rows.clone());
        let index = self.timeline.layout.index();
        let mut lines = Vec::new();
        if let Some((first, last, _)) = index.viewport_logical_range(rows.start, rows.len()) {
            index.visit_lines(first..=last, |_, line| lines.push(line.clone()));
        }
        lines
    }
}
