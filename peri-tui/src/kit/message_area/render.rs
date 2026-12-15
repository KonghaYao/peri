//! vm_to_lines + 各变体渲染函数 + 辅助函数。
//!
//! [Slice 3] 统一水平网格（§3.1）：所有 entry 共享 `outer + accent + gap + content`
//! 前缀结构——块首行 `[outer 空][accent 符号][gap]`，续行 `[outer 空][dim 竖线][gap]`；
//! Narrow 断点 accent 符号退化为 bullet（§11）。正文全部从 content 列起点对齐。

mod error;
mod group;
mod helpers;
mod interaction;
mod reasoning;
mod semantic;
mod system;
mod tool_card;
mod user;

#[cfg(test)]
#[path = "render_test.rs"]
mod tests;

mod renderer;
pub(crate) use renderer::ImageAnchor;
pub(crate) use renderer::ImageLineInfo;
pub(crate) use renderer::InlineImagePlacement;
pub(crate) use renderer::is_step_row;
pub(crate) use renderer::render_entry;
pub(crate) use renderer::running_header_index;
#[cfg(test)]
pub(crate) use renderer::vm_to_lines;
#[cfg(test)]
pub(crate) use renderer::vm_to_lines_cached;
#[cfg(test)]
pub(crate) use renderer::vm_to_lines_with_options;
pub(crate) use renderer::{CopyButtonInfo, EntryArtifacts};

pub(crate) use self::error::{copy_text_at, subagent_error_buttons};
pub(crate) use self::group::{subagent_error_reason, subagent_error_reason_lines};
pub(crate) use self::helpers::status_symbol_and_color;
pub(crate) use self::interaction::InteractionLayout;
pub(crate) use self::reasoning::render_running_reasoning_header;
pub(crate) use self::semantic::{is_genui_line, semantic_line_text};
pub(crate) use self::user::{parse_image_line, render_image_hover_line};

/// Accent-free body color one step closer to normal text than process metadata.
pub(super) fn process_body_color(
    text: &peri_theme::semantic::TextTokens,
) -> ratatui_kit::ratatui::style::Color {
    use ratatui_kit::ratatui::style::Color;
    let luma =
        |r: u8, g: u8, b: u8| (u16::from(r) * 54 + u16::from(g) * 183 + u16::from(b) * 19) / 256;
    if let (Color::Rgb(mr, mg, mb), Color::Rgb(pr, pg, pb)) = (text.muted, text.primary) {
        // Moving toward primary raises contrast on both dark and light backgrounds.
        let gray = ((luma(mr, mg, mb) * 3 + luma(pr, pg, pb) + 2) / 4) as u8;
        Color::Rgb(gray, gray, gray)
    } else {
        text.secondary
    }
}
