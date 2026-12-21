//! The same frame defines both text and pointer hit regions. The horizontal
//! offset comes from the centered band at draw time, including the resize frame.
#![allow(clippy::needless_update)]

use super::{
    BOARD, data,
    render::{self, Targets},
};
use crate::kit::{atoms, mouse_router};
use peri_theme::atoms::THEME_ATOM;
use ratatui_kit::crossterm::event::{Event, MouseButton, MouseEventKind};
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
        mouse_router::register_board(&self.0);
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
    let handler_area = area.clone();
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        let current = targets.read();
        handle_event(handler_area.get(), &current, event)
    });
    let frame = render::frame(
        &board.read(),
        usize::from(props.columns),
        usize::from(props.rows),
        theme.read().semantic,
    );
    *targets.write_no_update() = frame.targets;
    #[cfg(test)]
    visit_mounted_board(MountedBoard {
        area: area.clone(),
        targets,
    });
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

pub(super) fn handle_event(area: Option<Rect>, targets: &Targets, event: Event) -> EventResult {
    let Some(area) = area else {
        return EventResult::Ignored;
    };
    if area.height == 0 || !atoms::COORDINATOR_ACTIVE.get() || mouse_router::is_occluded() {
        return EventResult::Ignored;
    }
    if targets.generation != BOARD.state().read().generation {
        return EventResult::Ignored;
    }
    match event {
        Event::Mouse(mouse) => {
            let Some((x, y)) = relative(area, mouse.column, mouse.row) else {
                return EventResult::Ignored;
            };
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(action) = targets.click(x, y) {
                        data::dispatch(action);
                    }
                }
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                    let down = mouse.kind == MouseEventKind::ScrollDown;
                    targets.scroll(&mut BOARD.state().write(), y, down);
                }
                _ => return EventResult::Ignored,
            }
            EventResult::Consumed
        }
        _ => EventResult::Ignored,
    }
}

#[cfg(test)]
pub(super) struct MountedBoard {
    pub(super) area: Rc<Cell<Option<Rect>>>,
    pub(super) targets: State<Targets>,
}

#[cfg(test)]
type ProbeVisitor = Box<dyn FnMut(MountedBoard)>;

#[cfg(test)]
thread_local! {
    static PROBE: std::cell::RefCell<Option<ProbeVisitor>> = const { std::cell::RefCell::new(None) };
}

/// 安装挂载期访问者（测试用；每次渲染帧回调一次）。
#[cfg(test)]
pub(super) fn install_probe(visitor: ProbeVisitor) {
    PROBE.with(|slot| *slot.borrow_mut() = Some(visitor));
}

/// 卸载访问者：断言 panic 也不把句柄泄漏给同线程的后续用例。
#[cfg(test)]
pub(super) fn clear_probe() {
    PROBE.with(|slot| *slot.borrow_mut() = None);
}

/// 每帧把实时区域与命中表交给测试访问者（不消费）。
#[cfg(test)]
fn visit_mounted_board(board: MountedBoard) {
    PROBE.with(|slot| {
        if let Some(visitor) = slot.borrow_mut().as_mut() {
            visitor(board);
        }
    });
}

pub(super) fn relative(area: Rect, x: u16, y: u16) -> Option<(usize, usize)> {
    if x < area.x || y < area.y || x >= area.right() || y >= area.bottom() {
        return None;
    }
    Some((usize::from(x - area.x), usize::from(y - area.y)))
}
