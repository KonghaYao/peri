//! 弹窗组件集合 —— ratatui-kit `#[component]` 版本。
use peri_tui_components::overlay::{ActionPopup, OverlayFrame};
use peri_tui_components::scroll_area::ScrollArea;
use ratatui_kit::crossterm::event::Event;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::{
    layout::{Constraint, Direction},
    text::Line,
    widgets::Paragraph,
};

/// Only the host owns the positioned, clearing view and focus routing.
fn popup_text_shell(
    frame: OverlayFrame<'static>,
    lines: Vec<Line<'static>>,
) -> impl Into<AnyElement<'static>> {
    let text_render = Paragraph::new(lines).block(frame.widget());
    element!(
        View(
            flex_direction: Direction::Vertical,
            width: Constraint::Fill(1),
            height: Constraint::Fill(1),
        ) {
            Text(text: text_render)
        }
    )
}

/// Never carry the previous request's scroll position into a new decision.
fn use_popup_scroll<T: Eq + Unpin + Send + Sync + 'static>(
    hooks: &mut Hooks,
    owner: T,
) -> State<ScrollArea> {
    let previous = hooks.use_state(|| None);
    let scroll = hooks.use_state(ScrollArea::default);
    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::High,
        EventOptions { hit_test: true },
        move |event| {
            let mut next = scroll.read().clone();
            let handled = match event {
                Event::Mouse(mouse) => next.mouse(mouse),
                Event::Key(key) => next.key(key),
                _ => false,
            };
            if handled {
                *scroll.write() = next;
                EventResult::Consumed
            } else {
                EventResult::Ignored
            }
        },
    );
    if previous.read().as_ref() != Some(&owner) {
        *previous.write_no_update() = Some(owner);
        *scroll.write_no_update() = ScrollArea::default();
    }
    scroll
}

fn action_popup(popup: ActionPopup, scroll: State<ScrollArea>) -> impl Into<AnyElement<'static>> {
    element!(View(width: Constraint::Fill(1), height: Constraint::Fill(1)) {
        stateful(popup, scroll)
    })
}

pub mod confirm_popup;
pub mod download_progress;
pub mod hitl_popup;
pub mod model_quick_switch;
pub mod oauth_popup;
pub mod rewind_popup;
