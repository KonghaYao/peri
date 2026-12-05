//! Rich transcript input uses the slots and row index of the surface that was drawn.
//! A panel can dispatch an action without borrowing or moving the main timeline focus.
use std::sync::Arc;

use peri_theme::theme::ThemeDefinition;
use peri_tui_components::genui::GenUiButtonInfo;
use ratatui_kit::crossterm::event::{
    Event, KeyCode, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::{buffer::Buffer, layout::Rect};

use super::EntryClickHit;
use super::genui_action::{self, GenUiButtonHit, PressedGenuiKey};
use super::grid::GridSpec;
use super::handlers::{copy_text_for_hit, mermaid_hit_current};
use super::hits::{self, CopyButtonHit, MermaidActionHit, MermaidHScrollHit};
use super::inline_image_draw::{self, InlineImageHit};
use super::inline_image_hit::{self, InlinePress, ReleaseContext};
use super::mermaid_scroll::{self, MermaidBarDrag};
use super::scroll::{self, GesturePending};
use super::selection::{self, SlotIndex};
use super::transcript_action::{self, MessageNavPlan, TranscriptAction};
use super::vm_cache_slot::VmCacheSlot;
use crate::kit::atoms::{BRIDGE_RESET_COUNTER, ViewModelsSnapshot};
use crate::kit::image_viewer::ViewerSourceId;
use crate::kit::text_selection::TextSelection;
use crate::kit::tui_render_unit::FoldKey;

#[derive(Clone, Copy)]
pub(crate) struct SurfaceFrame<'a> {
    pub(crate) slots: &'a [VmCacheSlot],
    pub(crate) index: &'a SlotIndex,
    pub(crate) snapshot: &'a ViewModelsSnapshot,
    pub(crate) grid: GridSpec,
    pub(crate) area: Rect,
    pub(crate) top: usize,
}

impl SurfaceFrame<'_> {
    fn fold_owner(&self, hit: Option<&EntryClickHit>) -> Option<FoldKey> {
        let slot = match hit? {
            EntryClickHit::Header { slot } | EntryClickHit::GroupMember { slot, .. } => *slot,
        };
        FoldKey::of(self.snapshot.items.get(slot)?)
    }
}

#[derive(Default)]
pub(super) struct RichHits {
    pub(super) genui: Vec<GenUiButtonHit>,
    pressed_theme: Option<Arc<ThemeDefinition>>,
    mermaid: Vec<MermaidActionHit>,
    copy: Vec<CopyButtonHit>,
    pub(super) horizontal: Vec<MermaidHScrollHit>,
}

impl RichHits {
    pub(super) fn collect(frame: SurfaceFrame<'_>) -> Self {
        let SurfaceFrame {
            slots,
            index,
            snapshot,
            grid,
            area,
            top,
        } = frame;
        let genui =
            genui_action::content_button_hits(slots, snapshot, area, area.height, top, index);
        let pressed_theme = if genui.is_empty() {
            None
        } else {
            index.render_inputs().map(|(_, env)| Arc::clone(&env.theme))
        };
        Self {
            genui,
            pressed_theme,
            mermaid: hits::build_mermaid_action_hits(
                slots,
                snapshot,
                index,
                Some(area),
                area.height,
                top,
                grid,
            ),
            copy: hits::build_copy_button_hits(
                slots,
                snapshot,
                index,
                Some(area),
                area.height,
                top,
                grid,
            ),
            horizontal: hits::build_mermaid_hscroll_hits(
                slots,
                index,
                Some(area),
                area.height,
                top,
            ),
        }
    }

    pub(super) fn draw_pressed(&self, buffer: &mut Buffer, key: &PressedGenuiKey) {
        if let Some(theme) = &self.pressed_theme {
            genui_action::draw_pressed(buffer, &self.genui, key, theme);
        }
    }

    pub(super) fn press(
        &self,
        x: u16,
        y: u16,
        snapshot: &ViewModelsSnapshot,
        slots: &[VmCacheSlot],
        set_pressed: impl FnOnce(Option<PressedGenuiKey>),
    ) -> Option<InputOutcome> {
        let stale = || InputOutcome::Event(DetailEvent::Consumed);
        if let Some(hit) = self
            .copy
            .iter()
            .find(|h| h.row == y && (h.x_start..h.x_end).contains(&x))
        {
            return Some(copy_text_for_hit(snapshot, hit).map_or_else(stale, InputOutcome::Copy));
        }
        if let Some(hit) = self
            .mermaid
            .iter()
            .find(|h| h.row == y && (h.x_start..h.x_end).contains(&x))
        {
            return Some(if mermaid_hit_current(hit, snapshot, slots) {
                InputOutcome::Mermaid(hit.clone())
            } else {
                stale()
            });
        }
        let Some(hit) = self.genui.iter().find(|hit| hit.at(x, y)) else {
            set_pressed(None);
            return None;
        };
        let target = hit.target(slots, snapshot);
        let (pressed, action) = match target {
            Some((key, button)) => (Some(key), InputOutcome::GenUi(button)),
            None => (None, stale()),
        };
        set_pressed(pressed);
        Some(action)
    }
}

pub(super) enum ButtonInput {
    Ignore,
    Cancel,
    Press(u16, u16),
}

pub(super) fn button_input(event: &Event, occluded: bool) -> ButtonInput {
    if occluded || genui_action::press_cancelled(event) {
        return ButtonInput::Cancel;
    }
    match event {
        Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
            ButtonInput::Press(mouse.column, mouse.row)
        }
        _ => ButtonInput::Ignore,
    }
}

/// MessageArea scopes background input, keeps its focus, and opens diagrams
/// with a message slot. The same hit resolution is used by the detail panel.
pub(super) fn register_main_click(
    hooks: &mut Hooks,
    hits: State<RichHits>,
    snapshot: AtomState<ViewModelsSnapshot>,
    slots: State<super::TimelineStore>,
    pressed: State<Option<PressedGenuiKey>>,
    actions: State<Option<(usize, super::transcript_action::TranscriptAction)>>,
) {
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        let (x, y) = match button_input(&event, crate::kit::mouse_router::is_occluded()) {
            ButtonInput::Press(x, y) => (x, y),
            ButtonInput::Cancel => {
                if pressed.read().is_some() {
                    *pressed.write() = None;
                }
                return EventResult::Ignored;
            }
            ButtonInput::Ignore => return EventResult::Ignored,
        };
        let outcome = hits
            .read()
            .press(x, y, &snapshot.read(), &slots.read(), |key| {
                if key.is_some() || pressed.read().is_some() {
                    *pressed.write() = key;
                }
            });
        match outcome {
            Some(InputOutcome::Mermaid(hit)) => {
                *actions.write() = None;
                crate::kit::mermaid::select_action(None);
                super::inline_image_draw::select_action(None);
                crate::kit::mermaid::open_detail(
                    hit.key,
                    &hit.fence,
                    hit.width,
                    Some(hit.slot_index),
                    Some(hit.vm_hash),
                );
                EventResult::Consumed
            }
            Some(outcome) => {
                outcome.dispatch();
                EventResult::Consumed
            }
            None => EventResult::Ignored,
        }
    });
}

#[derive(Default)]
pub(crate) struct DetailInteractions {
    hits: RichHits,
    images: Vec<InlineImageHit>,
    image_press: Option<InlinePress>,
    bar_drag: Option<MermaidBarDrag>,
    pressed: Option<PressedGenuiKey>,
    selected_action: Option<(usize, TranscriptAction)>,
    pending: Option<(GesturePending, Option<FoldKey>)>,
    selection: TextSelection,
    geometry: Option<(Rect, usize)>,
}

impl std::fmt::Debug for DetailInteractions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DetailInteractions")
            .field("viewport", &self.geometry)
            .finish_non_exhaustive()
    }
}

pub(crate) enum DetailEvent {
    Ignored,
    Consumed,
    Click(usize),
}

pub(crate) enum InputOutcome {
    Event(DetailEvent),
    Redraw,
    Copy(String),
    GenUi(GenUiButtonInfo),
    Mermaid(MermaidActionHit),
    Image(ViewerSourceId),
}

impl InputOutcome {
    pub(crate) fn dispatch(self) -> DetailEvent {
        match self {
            Self::Event(event) => return event,
            Self::Redraw => return DetailEvent::Ignored,
            Self::Copy(text) => selection::copy_to_clipboard(text),
            Self::GenUi(button) => genui_action::dispatch_action(&button),
            Self::Mermaid(hit) => {
                crate::kit::mermaid::open_detail(hit.key, &hit.fence, hit.width, None, None)
            }
            Self::Image(source) => crate::kit::image_viewer_host::request_detail_open(source),
        }
        DetailEvent::Consumed
    }
}

impl Drop for DetailInteractions {
    fn drop(&mut self) {
        if matches!(
            self.selected_action,
            Some((_, TranscriptAction::Mermaid(_)))
        ) {
            crate::kit::mermaid::select_detail_action(None);
        }
    }
}

impl DetailInteractions {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn scrolls_horizontally_at(&self, col: u16, row: u16) -> bool {
        self.hits
            .horizontal
            .iter()
            .any(|hit| hit.contains(col, row))
    }

    pub(crate) fn draw_frame(&mut self, frame: SurfaceFrame<'_>, buffer: &mut Buffer) {
        let SurfaceFrame {
            slots,
            index,
            area,
            top,
            ..
        } = frame;
        self.geometry = Some((area, top));
        self.hits = RichHits::collect(frame);
        let selected_image = self
            .selected_action
            .and_then(|(_, action)| action.image_key());
        self.images = inline_image_draw::draw_placements_selected(
            buffer,
            area,
            top,
            &inline_image_draw::collect(slots, index, top, area.height),
            selected_image,
        );
        if let Some(key) = &self.pressed {
            self.hits.draw_pressed(buffer, key);
        }
    }

    pub(crate) fn selection(&self) -> &TextSelection {
        &self.selection
    }

    pub(crate) fn input(
        &mut self,
        event: &Event,
        frame: SurfaceFrame<'_>,
        panel_origin: (Rect, usize),
    ) -> InputOutcome {
        let ignored = || InputOutcome::Event(DetailEvent::Ignored);
        if matches!(event, Event::Resize(..) | Event::FocusLost) {
            self.reset();
            return ignored();
        }
        if self.geometry != Some((frame.area, frame.top)) {
            self.image_press = None;
            self.pending = None;
            self.bar_drag = None;
            return ignored();
        }
        match event {
            Event::Mouse(mouse) => self.mouse(mouse, frame, panel_origin),
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if matches!(key.code, KeyCode::Up | KeyCode::Down)
                    && key
                        .modifiers
                        .contains(ratatui_kit::crossterm::event::KeyModifiers::ALT)
                {
                    self.select(None, frame.slots);
                    return ignored();
                }
                self.key(key.code, frame)
            }
            _ => ignored(),
        }
    }

    fn select(&mut self, action: Option<(usize, TranscriptAction)>, slots: &[VmCacheSlot]) {
        self.selected_action = action;
        crate::kit::mermaid::select_detail_action(
            transcript_action::fence_for(slots, action).map(|span| span.key.clone()),
        );
    }

    fn key(&mut self, code: KeyCode, frame: SurfaceFrame<'_>) -> InputOutcome {
        let ignored = || InputOutcome::Event(DetailEvent::Ignored);
        let consumed = || InputOutcome::Event(DetailEvent::Consumed);
        if matches!(code, KeyCode::Tab | KeyCode::BackTab) {
            let mut visible = Vec::new();
            for slot in frame
                .index
                .visible_slots(frame.top, usize::from(frame.area.height))
            {
                for action in transcript_action::action_sequence(slot, &frame.slots[slot]) {
                    let drawn = match action {
                        TranscriptAction::Mermaid(_) => {
                            transcript_action::fence_for(frame.slots, Some((slot, action)))
                                .is_some_and(|span| {
                                    self.hits.mermaid.iter().any(|hit| hit.key == span.key)
                                })
                        }
                        TranscriptAction::Image(key) => self.images.iter().any(|hit| {
                            hit.slot_index == slot
                                && hit.vm_hash == key.vm_hash
                                && hit.image_ordinal == key.ordinal
                        }),
                    };
                    if drawn {
                        visible.push((slot, action));
                    }
                }
            }
            if code == KeyCode::BackTab {
                visible.reverse();
            }
            // After the last body action, yield Tab to the panel's entry navigation.
            let next = if self.selected_action.is_some()
                && self.selected_action.as_ref() == visible.last()
            {
                None
            } else {
                transcript_action::cycle_action(&visible, self.selected_action)
            };
            self.select(next, frame.slots);
            return if next.is_some() {
                consumed()
            } else {
                ignored()
            };
        }
        if transcript_action::pan_selected(code, frame.slots, self.selected_action) {
            return consumed();
        }
        let selected = self.selected_action;
        match transcript_action::plan_message_nav(
            code,
            selected.map(|(slot, _)| slot),
            selected,
            &[],
        ) {
            MessageNavPlan::OpenMermaid { .. } => {
                let target = transcript_action::fence_for(frame.slots, selected)
                    .filter(|span| crate::kit::mermaid::action_selected(&span.key))
                    .and_then(|span| {
                        self.hits.mermaid.iter().find(|hit| {
                            hit.key == span.key
                                && mermaid_hit_current(hit, frame.snapshot, frame.slots)
                        })
                    })
                    .cloned();
                self.select(None, frame.slots);
                target.map_or_else(consumed, InputOutcome::Mermaid)
            }
            MessageNavPlan::OpenImage { slot, action } => {
                self.select(None, frame.slots);
                transcript_action::image_source(slot, action, frame.slots)
                    .map_or_else(consumed, InputOutcome::Image)
            }
            _ => ignored(),
        }
    }

    fn mouse(
        &mut self,
        mouse: &MouseEvent,
        frame: SurfaceFrame<'_>,
        (panel, panel_top): (Rect, usize),
    ) -> InputOutcome {
        let consumed = || InputOutcome::Event(DetailEvent::Consumed);
        let (x, y) = (mouse.column, mouse.row);
        let captures = self.pending.is_some()
            || self.selection.dragging
            || self.bar_drag.is_some()
            || self.image_press.is_some();
        let button = button_input(&Event::Mouse(*mouse), false);
        let released = matches!(button, ButtonInput::Cancel) && self.pressed.take().is_some();
        let ignored = || {
            if released {
                InputOutcome::Redraw
            } else {
                InputOutcome::Event(DetailEvent::Ignored)
            }
        };
        if !frame.area.contains((x, y).into()) && !captures {
            return ignored();
        }
        if let ButtonInput::Press(x, y) = button
            && let Some(outcome) = self
                .hits
                .press(x, y, frame.snapshot, frame.slots, |key| self.pressed = key)
        {
            self.pending = None;
            self.selection.clear();
            self.image_press = None;
            return outcome;
        }
        if mermaid_scroll::handle_mouse(mouse, &self.hits.horizontal, &mut self.bar_drag).is_some()
        {
            self.image_press = None;
            return consumed();
        }
        let image = inline_image_hit::image_gesture(
            mouse,
            &mut self.image_press,
            &self.images,
            ReleaseContext {
                session: BRIDGE_RESET_COUNTER.get(),
                area: frame.area,
                scroll_y: frame.top,
                occluded: false,
            },
        );
        if let Some(target) = image {
            self.pending = None;
            return if frame
                .slots
                .get(target.slot_index)
                .is_some_and(|slot| slot.content_hash == target.vm_hash)
            {
                InputOutcome::Image(target.source)
            } else {
                consumed()
            };
        }
        let visual = scroll::selection_position(frame.area, (x, y), frame.top);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.selection.clear();
                self.pending = None;
                if !frame.area.contains((x, y).into()) {
                    return ignored();
                }
                let pending = scroll::freeze_down_index((x, y), visual, frame.index, true);
                let owner = frame.fold_owner(pending.entry_hit.as_ref());
                self.pending = Some((pending, owner));
                consumed()
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.image_press = None;
                if !captures {
                    return ignored();
                }
                if let scroll::DragAction::Upgrade(pending) =
                    scroll::drag_step(self.pending.as_ref().map(|(p, _)| p.clone()), (x, y), false)
                {
                    self.pending = None;
                    self.selection.start_drag_anchored(
                        pending.visual.0,
                        pending.visual.1,
                        selection::capture_selection_anchor(frame.index, pending.visual),
                    );
                }
                if matches!(
                    selection::relocate_selection_start(frame.index, &mut self.selection),
                    selection::AnchorResolution::Lost
                ) {
                    self.selection.clear();
                } else {
                    self.selection.update_drag(visual.0, visual.1);
                }
                consumed()
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if !captures {
                    return ignored();
                }
                let pending = self.pending.take();
                if let Some((pending, owner)) = pending {
                    if !scroll::release_upgrades(&pending, (x, y)) {
                        if pending.screen == (x, y)
                            || matches!(
                                scroll::drag_step(Some(pending.clone()), (x, y), false),
                                scroll::DragAction::KeepPending
                            )
                        {
                            // A stream update can replace a group or move another member
                            // under the pointer between press and release.
                            if owner.is_none() || !frame.area.contains(pending.screen.into()) {
                                return consumed();
                            }
                            let row =
                                scroll::selection_position(frame.area, pending.screen, frame.top).0;
                            let hit = scroll::entry_click_target_index(frame.index, row);
                            if hit != pending.entry_hit || frame.fold_owner(hit.as_ref()) != owner {
                                return consumed();
                            }
                            return InputOutcome::Event(DetailEvent::Click(
                                panel_top.saturating_add(usize::from(
                                    pending.screen.1.saturating_sub(panel.y),
                                )),
                            ));
                        }
                        return consumed();
                    }
                    self.selection.start_drag_anchored(
                        pending.visual.0,
                        pending.visual.1,
                        selection::capture_selection_anchor(frame.index, pending.visual),
                    );
                }
                let text = selection::finish_drag(
                    frame.index,
                    &mut self.selection,
                    visual,
                    frame.area.width,
                    Some(&frame.snapshot.items),
                    Some(frame.grid),
                );
                text.map_or_else(consumed, InputOutcome::Copy)
            }
            _ => {
                self.image_press = None;
                ignored()
            }
        }
    }
}
