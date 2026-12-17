//! The same frame defines both text and pointer hit regions. The horizontal
//! offset comes from the centered band at draw time, including the resize frame.
#![allow(clippy::needless_update)]

use super::{
    BOARD, data,
    render::{self, Targets},
};
use crate::kit::{atoms, mouse_router};
use peri_theme::atoms::THEME_ATOM;
use ratatui_kit::crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::{
    layout::{Constraint, Direction, Rect},
    widgets::Paragraph,
};
use std::{cell::Cell, rc::Rc};

#[derive(Default)]
struct LiveArea(Rc<Cell<Option<Rect>>>);

impl Hook for LiveArea {
    fn pre_component_draw(&mut self, drawer: &mut ComponentDrawer) {
        self.0.set(Some(drawer.area));
    }
}

#[derive(Default, Props)]
pub struct BoardPanelProps {
    pub rows: u16,
    pub columns: u16,
}

#[component]
pub fn BoardPanel(props: &BoardPanelProps, mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let board = hooks.use_atom(&BOARD);
    let theme = hooks.use_atom(&THEME_ATOM);
    let _lang = hooks.use_atom(&atoms::LANG_VERSION);
    let area = hooks.use_hook(LiveArea::default).0.clone();
    let targets = hooks.use_state(Targets::default);
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        let Some(area) = area.get() else {
            return EventResult::Ignored;
        };
        if area.height == 0 || !atoms::COORDINATOR_ACTIVE.get() || mouse_router::is_occluded() {
            return EventResult::Ignored;
        }
        let current = targets.read();
        if current.generation != BOARD.state().read().generation {
            return EventResult::Ignored;
        }
        match event {
            Event::Mouse(mouse) => {
                let Some((x, y)) = relative(area, mouse.column, mouse.row) else {
                    return EventResult::Ignored;
                };
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some(action) = current.click(x, y) {
                            data::dispatch(action);
                        }
                    }
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let down = mouse.kind == MouseEventKind::ScrollDown;
                        current.scroll(&mut BOARD.state().write(), y, down);
                    }
                    _ => return EventResult::Ignored,
                }
                EventResult::Consumed
            }
            // A board reply has its own draft. It cannot enter the composer
            // history or trigger a slash command, even while the agent runs.
            Event::Key(key) if current.editor && BOARD.state().read().editing => {
                if key.kind != KeyEventKind::Release {
                    match key.code {
                        KeyCode::Char(c)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            BOARD.state().write().edit(Some(&c.to_string()));
                        }
                        KeyCode::Backspace => BOARD.state().write().edit(None),
                        _ => {}
                    }
                }
                EventResult::Consumed
            }
            Event::Paste(text) if current.editor && BOARD.state().read().editing => {
                BOARD.state().write().edit(Some(&text));
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    });
    let frame = render::frame(
        &board.read(),
        usize::from(props.columns),
        usize::from(props.rows),
        theme.read().semantic,
    );
    *targets.write_no_update() = frame.targets;
    // The budget is an upper bound. Unused rows return to the transcript.
    let used = frame.lines.len() as u16;
    element! {
        View(
            flex_direction:Direction::Vertical,
            width:Constraint::Fill(1),
            height:Constraint::Length(used),
        ){
            Text(text:Paragraph::new(frame.lines))
        }
    }
}

pub(super) fn relative(area: Rect, x: u16, y: u16) -> Option<(usize, usize)> {
    if x < area.x || y < area.y || x >= area.right() || y >= area.bottom() {
        return None;
    }
    Some((usize::from(x - area.x), usize::from(y - area.y)))
}
