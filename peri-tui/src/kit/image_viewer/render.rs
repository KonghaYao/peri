//! 查看器绘制：OverlayFrame 外壳、工具栏、状态文案与当前图片帧。
//!
//! 只写 buffer，不写 atom、不发请求（TUI-RENDER-001）。图片帧由编码队列提供，
//! 其格矩形与编码目标同源；本模块只负责把它放进画布。

use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::button::{ButtonChrome, ButtonState, ButtonTone, button_style};
use peri_tui_components::overlay::OverlayFrame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use crate::i18n;
use crate::kit::image_safety::sanitize_for_terminal;

use super::layout::{ViewerAction, ViewerChrome, ViewerLayout, action_text};
use super::model::{ViewerCleanup, ViewerStatus};
use super::state::ImageViewer;

/// 绘制一帧查看器；终端过小时不绘制（由调用方展示 [`ViewerStatus::TooSmall`]
/// 对应的文字状态）。
pub(crate) fn draw_viewer(buf: &mut Buffer, viewer: &ImageViewer) {
    let chrome = viewer.chrome();
    let Some(layout) = super::layout::layout(viewer.term_rect(), &chrome) else {
        return;
    };
    draw(buf, &layout, &chrome, viewer);
}

/// 绘制已算好的布局（测试与阶段 3b 的 `post_component_draw` 共用）。
pub(crate) fn draw(
    buf: &mut Buffer,
    layout: &ViewerLayout,
    chrome: &ViewerChrome,
    viewer: &ImageViewer,
) {
    // 非组件主题读取：先在 guard 内复制所需 token，再释放锁绘制。
    let theme = THEME_ATOM.state().read().clone();
    let popup_bg = theme.component.popup.bg;
    let popup_border = theme.component.popup.border;
    let popup_action = theme.component.popup.action_primary;
    let text_primary = theme.semantic.text.primary;
    let text_secondary = theme.semantic.text.secondary;
    let action_style = button_style(
        ButtonChrome::Bracketed { padded: false },
        ButtonTone::Secondary,
        ButtonState::Normal,
        &theme,
    );
    drop(theme);

    OverlayFrame::new(Line::from(chrome.title.clone()))
        .border(Style::default().fg(popup_border))
        .title_style(Style::default().fg(popup_action).bold())
        .render(layout.frame, buf);
    // 先按弹窗背景清空内区：下层聊天文字与内联图片不得从画布/工具栏空白处透出。
    fill_background(buf, inner_of(layout.frame), popup_bg);

    let toolbar = &layout.toolbar;
    for (action, rect) in [
        (ViewerAction::ZoomOut, toolbar.zoom_out),
        (ViewerAction::ZoomIn, toolbar.zoom_in),
        (ViewerAction::Fit, toolbar.fit),
        (ViewerAction::Close, toolbar.close),
    ] {
        let text = action_text(chrome, action);
        write_text(buf, rect, &text, action_style);
    }
    write_text(
        buf,
        toolbar.percent,
        &chrome.percent,
        Style::default().fg(text_primary),
    );

    if let Some((image, rect)) = viewer.current_image() {
        image.render(rect, buf);
        return;
    }
    if let Some(key) = viewer.status().text_key() {
        let y = layout
            .canvas
            .y
            .saturating_add(layout.canvas.height.saturating_div(2));
        write_centered(
            buf,
            layout.canvas,
            y,
            &i18n::tr(key),
            Style::default().fg(text_secondary),
        );
    }
}

/// 退化态（终端放不下外框）：清屏 + 居中状态与关闭提示。
///
/// 保留可见的关闭入口——此时没有工具栏与遮罩命中区，`Esc` 与点击任意位置都应关闭。
pub(crate) fn draw_degenerate(buf: &mut Buffer, term: Rect, status: ViewerStatus) {
    let theme = THEME_ATOM.state().read().clone();
    let bg = theme.component.popup.bg;
    let primary = theme.semantic.text.primary;
    let secondary = theme.semantic.text.secondary;
    drop(theme);
    fill_background(buf, term, bg);
    let row = term.y.saturating_add(term.height / 2);
    if let Some(key) = status.text_key() {
        write_centered(
            buf,
            term,
            row,
            &i18n::tr(key),
            Style::default().fg(secondary),
        );
    }
    let hint = row.saturating_add(1);
    if hint < term.bottom() {
        write_centered(
            buf,
            term,
            hint,
            &i18n::tr("image-viewer-close-hint"),
            Style::default().fg(primary),
        );
    }
}

/// 外框内区（去掉上下边框）。
fn inner_of(frame: Rect) -> Rect {
    Rect::new(
        frame.x,
        frame.y.saturating_add(1),
        frame.width,
        frame.height.saturating_sub(2),
    )
}

/// 用背景色清空矩形：同时写入空格，下层字形不得透出。
fn fill_background(buf: &mut Buffer, rect: Rect, bg: ratatui::style::Color) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    for y in rect.top()..rect.bottom() {
        for x in rect.left()..rect.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(" ");
                cell.set_style(Style::default().bg(bg));
            }
        }
    }
}

/// 在区域内水平居中写一行（截断到区域宽度，先剥离终端控制符）。
fn write_centered(buf: &mut Buffer, area: Rect, y: u16, raw: &str, style: Style) {
    if area.width == 0 || y < area.top() || y >= area.bottom() {
        return;
    }
    let text = sanitize_for_terminal(raw);
    let text = crate::truncate::truncate_to_width(&text, usize::from(area.width));
    let width = u16::try_from(text.width()).unwrap_or(u16::MAX);
    if width == 0 {
        return;
    }
    let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
    write_text(buf, Rect::new(x, y, width, 1), &text, style);
}

/// 图形后端无法安全自动清理时给渲染层展示的文案。
#[must_use]
pub(crate) fn cleanup_text(cleanup: ViewerCleanup) -> Option<String> {
    cleanup.status_key().map(i18n::tr)
}

fn write_text(buf: &mut Buffer, rect: Rect, text: &str, style: Style) {
    if rect.width == 0 || rect.height == 0 || text.is_empty() {
        return;
    }
    buf.set_stringn(rect.x, rect.y, text, usize::from(rect.width), style);
}

#[cfg(test)]
#[path = "render_test.rs"]
mod tests;
