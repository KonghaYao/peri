//! 查看器浮层布局与稳定命中身份。
//!
//! 外壳沿用 `peri_tui_components::overlay::OverlayFrame`（上下边框 + 居中标题），
//! 内部自上而下是：居中画布、1 行间隔、工具栏。窄窗口使用近全屏画布——框架
//! 只留 2 列 / 1 行边距，画布再留 1 列内边距，避免取整后的图片压到边框。
//!
//! 命中结果用 [`ViewerHit`] 的语义变体表达稳定身份，阶段 3b 把它映射到鼠标
//! 命令；本模块不注册全局路由，也不消费事件。

use peri_tui_components::button::ButtonChrome;
use ratatui::layout::Rect;
use ratatui::text::Span;

/// 外框左右边距（近全屏）。
pub(crate) const MARGIN_X: u16 = 2;
/// 外框上下边距。
pub(crate) const MARGIN_Y: u16 = 1;
/// 终端过小：连外框 + 画布 + 工具栏都放不下。
pub(crate) const MIN_TERM_W: u16 = 40;
pub(crate) const MIN_TERM_H: u16 = 12;

const TOOLBAR_GAP: u16 = 2;

/// 当前帧外观文案；由 [`super::state::ImageViewer::chrome`] 经 i18n 构造。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ViewerChrome {
    pub title: String,
    pub zoom_out: String,
    pub percent: String,
    pub zoom_in: String,
    pub fit: String,
    pub close: String,
}

/// 工具栏各命中区（绝对终端坐标，行高 1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewerToolbar {
    pub row: u16,
    pub zoom_out: Rect,
    /// 缩放比例是状态标签，不产生动作。
    pub percent: Rect,
    pub zoom_in: Rect,
    pub fit: Rect,
    pub close: Rect,
}

/// 一帧查看器布局：遮罩（全终端）、外框、画布与工具栏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewerLayout {
    /// 覆盖整个终端；外框之外的点击命中 [`ViewerHit::Mask`]（关闭）。
    pub mask: Rect,
    pub frame: Rect,
    pub canvas: Rect,
    pub toolbar: ViewerToolbar,
}

/// 可点击动作的稳定身份（不依赖坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ViewerAction {
    ZoomOut,
    ZoomIn,
    Fit,
    Close,
}

/// 命中语义。阶段 3b 只按此变体分派，不按“第几个按钮”或坐标猜测。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewerHit {
    Action(ViewerAction),
    /// 缩放比例标签：消费事件但不产生动作。
    Percent,
    /// 画布内（阶段 3b 用它做指针锚点/拖拽）。
    Canvas,
    /// 外框边框/标题/工具栏空白：消费事件，不关闭。
    Chrome,
    /// 外框之外的遮罩：关闭。
    Mask,
    /// 不在本查看器遮罩内（理论上查看器全屏，保留给零尺寸/异常帧）。
    None,
}

/// 外框与画布几何；终端过小时 `None`（渲染层显示文字降级）。
#[must_use]
pub(crate) fn frame_and_canvas(term: Rect) -> Option<(Rect, Rect)> {
    if term.width < MIN_TERM_W || term.height < MIN_TERM_H {
        return None;
    }
    let frame = Rect::new(
        term.x.saturating_add(MARGIN_X),
        term.y.saturating_add(MARGIN_Y),
        term.width.saturating_sub(MARGIN_X * 2),
        term.height.saturating_sub(MARGIN_Y * 2),
    );
    // OverlayFrame 只有上下边框，内区高度 -2。
    let inner = Rect::new(
        frame.x,
        frame.y.saturating_add(1),
        frame.width,
        frame.height.saturating_sub(2),
    );
    if inner.width < 4 || inner.height < 3 {
        return None;
    }
    // 画布：左右各留 1 列，底部留 1 行间隔给工具栏。
    let canvas = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(2),
    );
    if canvas.width == 0 || canvas.height == 0 {
        return None;
    }
    Some((frame, canvas))
}

/// 计算整帧布局；终端过小返回 `None`。
#[must_use]
pub(crate) fn layout(term: Rect, chrome: &ViewerChrome) -> Option<ViewerLayout> {
    let (frame, canvas) = frame_and_canvas(term)?;
    let inner = Rect::new(
        frame.x,
        frame.y.saturating_add(1),
        frame.width,
        frame.height.saturating_sub(2),
    );
    let row = inner.y.saturating_add(inner.height.saturating_sub(1));

    let zoom_out_text = action_text(chrome, ViewerAction::ZoomOut);
    let zoom_in_text = action_text(chrome, ViewerAction::ZoomIn);
    let fit_text = action_text(chrome, ViewerAction::Fit);
    let close_text = action_text(chrome, ViewerAction::Close);
    let widths = [
        text_width(&zoom_out_text),
        text_width(&chrome.percent),
        text_width(&zoom_in_text),
        text_width(&fit_text),
        text_width(&close_text),
    ];
    let total = widths
        .iter()
        .copied()
        .fold(0u16, u16::saturating_add)
        .saturating_add(TOOLBAR_GAP.saturating_mul(4));
    let mut cursor = inner
        .x
        .saturating_add(inner.width.saturating_sub(total) / 2);

    let zoom_out = segment(&mut cursor, inner, row, widths[0]);
    let percent = segment(&mut cursor, inner, row, widths[1]);
    let zoom_in = segment(&mut cursor, inner, row, widths[2]);
    let fit = segment(&mut cursor, inner, row, widths[3]);
    let close = segment(&mut cursor, inner, row, widths[4]);

    Some(ViewerLayout {
        mask: term,
        frame,
        canvas,
        toolbar: ViewerToolbar {
            row,
            zoom_out,
            percent,
            zoom_in,
            fit,
            close,
        },
    })
}

/// 动作按钮的显示文本（与渲染共用同一来源，避免命中宽度漂移）。
#[must_use]
pub(crate) fn action_text(chrome: &ViewerChrome, action: ViewerAction) -> String {
    let label = match action {
        ViewerAction::ZoomOut => &chrome.zoom_out,
        ViewerAction::ZoomIn => &chrome.zoom_in,
        ViewerAction::Fit => &chrome.fit,
        ViewerAction::Close => &chrome.close,
    };
    ButtonChrome::Bracketed { padded: false }.text(label)
}

/// 命中测试：动作 > 比例标签 > 画布 > 外框 > 遮罩。
#[must_use]
pub(crate) fn hit(layout: &ViewerLayout, column: u16, row: u16) -> ViewerHit {
    if !contains(layout.mask, column, row) {
        return ViewerHit::None;
    }
    let toolbar = &layout.toolbar;
    for (action, rect) in [
        (ViewerAction::ZoomOut, toolbar.zoom_out),
        (ViewerAction::ZoomIn, toolbar.zoom_in),
        (ViewerAction::Fit, toolbar.fit),
        (ViewerAction::Close, toolbar.close),
    ] {
        if contains(rect, column, row) {
            return ViewerHit::Action(action);
        }
    }
    if contains(toolbar.percent, column, row) {
        return ViewerHit::Percent;
    }
    if contains(layout.canvas, column, row) {
        return ViewerHit::Canvas;
    }
    if contains(layout.frame, column, row) {
        return ViewerHit::Chrome;
    }
    ViewerHit::Mask
}

fn segment(cursor: &mut u16, inner: Rect, row: u16, width: u16) -> Rect {
    let start = *cursor;
    *cursor = cursor.saturating_add(width).saturating_add(TOOLBAR_GAP);
    let end = start.saturating_add(width);
    if width == 0 || start < inner.x || end > inner.right() {
        return Rect::new(inner.x, row, 0, 1);
    }
    Rect::new(start, row, width, 1)
}

fn text_width(text: &str) -> u16 {
    u16::try_from(Span::raw(text).width()).unwrap_or(u16::MAX)
}

fn contains(rect: Rect, column: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && column >= rect.x
        && column < rect.right()
        && row >= rect.y
        && row < rect.bottom()
}

#[cfg(test)]
#[path = "layout_test.rs"]
mod tests;
