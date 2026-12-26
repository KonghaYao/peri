//! 弹窗组件集合 —— ratatui-kit `#[component]` 版本。
use peri_tui_components::overlay::OverlayFrame;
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

pub mod confirm_popup;
pub mod download_progress;
pub mod hitl_popup;
pub mod model_quick_switch;
pub mod oauth_popup;
pub mod rewind_popup;
pub mod workspace_switch;
