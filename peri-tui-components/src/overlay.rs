//! 弹窗外框——确认与下载弹窗共用的上下边框、标题与内区。
//!
//! [Why] 两个弹窗此前各自写 `Block::borders(TOP | BOTTOM)`、居中标題和点击范围；
//! 外壳与命中几何重复，容易在一边改了边框或内边距后另一边仍按旧尺寸命中。
//! 这里只画边框和标题，**不清屏**：宿主在既有位置（`Positioned(clear)`）只清
//! 一次，确认动作、下载状态和弹窗外点击仍由宿主决定。

use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget, Wrap};
use ratatui_kit::crossterm::event::MouseEvent;

use crate::button::{ButtonChrome, ButtonSpec, ButtonState, ButtonTone, button_visual};
use crate::scroll_area::ScrollArea;
use crate::scrollbar::ScrollbarStyles;

/// Shared emphasis for modal and inline titles, independent of alignment.
#[must_use]
pub(crate) fn title_style(theme: &ThemeDefinition) -> Style {
    Style::new()
        .fg(theme.component.popup.action_primary)
        .add_modifier(Modifier::BOLD)
}

/// 上下边框占用的行数。
pub const BORDER_ROWS: u16 = 2;

/// 外框边界命中结果。只有上下边框，左右列不构成边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayHit {
    /// 上边框或下边框行。
    Border,
    /// 上下边框之间的内区。
    Inside,
    /// 外框之外（含零尺寸的首帧）。
    Outside,
}

/// 弹窗外壳：居中的标题行与上下边框。尺寸与位置由宿主决定。
#[derive(Clone)]
pub struct OverlayFrame<'a> {
    title: Line<'a>,
    border: Style,
    title_style: Style,
    surface: Style,
}

impl<'a> OverlayFrame<'a> {
    #[must_use]
    pub fn new(title: impl Into<Line<'a>>) -> Self {
        Self {
            title: title.into(),
            border: Style::default(),
            title_style: Style::default(),
            surface: Style::default(),
        }
    }

    /// Standard popup surface. Warning dialogs can override the title while
    /// keeping the same background, borders, and hit geometry.
    #[must_use]
    pub fn themed(title: impl Into<Line<'a>>, theme: &ThemeDefinition) -> Self {
        let popup = &theme.component.popup;
        Self {
            title: title.into(),
            border: Style::new().fg(popup.border),
            title_style: title_style(theme),
            surface: Style::new().fg(theme.semantic.text.primary).bg(popup.bg),
        }
    }

    /// Draw attention to a consequential action without changing the layout.
    #[must_use]
    pub fn warning(title: impl Into<Line<'a>>, theme: &ThemeDefinition) -> Self {
        Self::themed(title, theme).title_style(title_style(theme).fg(theme.semantic.status.warning))
    }

    #[must_use]
    pub fn border(mut self, style: Style) -> Self {
        self.border = style;
        self
    }

    #[must_use]
    pub fn title_style(mut self, style: Style) -> Self {
        self.title_style = style;
        self
    }

    /// 去掉上下边框后的内容区（宽高饱和，边框放不下时高度为 0）。
    #[must_use]
    pub fn inner(&self, area: Rect) -> Rect {
        Rect::new(
            area.x,
            area.y.saturating_add(1),
            area.width,
            area.height.saturating_sub(BORDER_ROWS),
        )
    }

    /// 上下边框 + 居中标题。宿主可直接作为 `Paragraph` 的 block 复用。
    #[must_use]
    pub fn widget(&self) -> Block<'a> {
        Block::default()
            .style(self.surface)
            .borders(Borders::TOP | Borders::BOTTOM)
            .border_style(self.border)
            .title_top(self.title.clone().patch_style(self.title_style).centered())
    }

    /// 只画外壳；内区留给宿主按 `inner()` 绘制。
    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        self.widget().render(area, buf);
    }
}

/// 外框边界命中。鼠标事件类型不参与判定——滚轮同样按弹窗内外分流。
#[must_use]
pub fn hit(mouse: &MouseEvent, area: Rect) -> OverlayHit {
    if area.width == 0
        || area.height == 0
        || mouse.column < area.x
        || mouse.column >= area.right()
        || mouse.row < area.y
        || mouse.row >= area.bottom()
    {
        return OverlayHit::Outside;
    }
    if mouse.row == area.y || mouse.row == area.bottom().saturating_sub(1) {
        OverlayHit::Border
    } else {
        OverlayHit::Inside
    }
}

/// 弹窗底部动作按钮。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayAction {
    Confirm,
    Back,
}

/// 动作行：确认（主按钮）与返回（次按钮），统一使用通用 Button 的 Filled 样式。
#[derive(Debug, Clone)]
pub struct OverlayActions {
    pub line: Line<'static>,
    /// 按钮在行内的半开列区间 `[start, end)`，相对行首（含两个空格缩进）。
    pub confirm: (u16, u16),
    pub back: (u16, u16),
}

impl OverlayActions {
    /// 行内列命中；列坐标相对行首。
    #[must_use]
    pub fn action_at(&self, column: u16) -> Option<OverlayAction> {
        if (self.confirm.0..self.confirm.1).contains(&column) {
            Some(OverlayAction::Confirm)
        } else if (self.back.0..self.back.1).contains(&column) {
            Some(OverlayAction::Back)
        } else {
            None
        }
    }
}

/// 确认和审批共用的底栏。使用绝对坐标，让绘制、点击和缩放后的命中保持一致。
#[derive(Debug, Default, Clone, Copy)]
pub struct ActionLayout {
    pub confirm: Rect,
    pub back: Rect,
}

impl ActionLayout {
    #[must_use]
    pub fn action_at(self, column: u16, row: u16) -> Option<OverlayAction> {
        let point = (column, row).into();
        if self.confirm.contains(point) {
            Some(OverlayAction::Confirm)
        } else if self.back.contains(point) {
            Some(OverlayAction::Back)
        } else {
            None
        }
    }
}

impl OverlayActions {
    /// 先为按钮留出空间。窄屏容不下整行就上下排，不能显示完整标签时不创建热区。
    #[must_use]
    pub fn layout(&self, area: Rect) -> ActionLayout {
        let primary = self.confirm.1 - self.confirm.0;
        let secondary = self.back.1 - self.back.0;
        let stacked = area.width < self.back.1;
        if area.height < BORDER_ROWS + 1 + u16::from(stacked) || area.width < primary.max(secondary)
        {
            return ActionLayout::default();
        }
        let bottom_pad = u16::from(area.height >= 7);
        let y = area.bottom() - 2 - bottom_pad;
        let x = area.x + self.confirm.0.min(area.width - primary.max(secondary));
        ActionLayout {
            confirm: Rect::new(x, y - u16::from(stacked), primary, 1),
            back: Rect::new(
                if stacked { x } else { area.x + self.back.0 },
                y,
                secondary,
                1,
            ),
        }
    }
}

/// 正文单独换行，长内容不能把操作挤出弹窗。宿主负责背景、焦点与业务动作。
#[derive(Clone)]
pub struct ActionPopup {
    pub frame: OverlayFrame<'static>,
    pub body: Vec<Line<'static>>,
    pub buttons: Option<OverlayActions>,
    pub hint: Option<Line<'static>>,
    pub scrollbar: ScrollbarStyles,
}

impl ratatui::widgets::StatefulWidget for ActionPopup {
    type State = ScrollArea;

    fn render(self, area: Rect, buf: &mut Buffer, scroll: &mut Self::State) {
        ratatui::widgets::StatefulWidget::render(&self, area, buf, scroll);
    }
}

impl ratatui::widgets::StatefulWidget for &ActionPopup {
    type State = ScrollArea;

    fn render(self, area: Rect, buf: &mut Buffer, scroll: &mut Self::State) {
        self.frame.render(area, buf);
        let inner = self.frame.inner(area);
        if inner.is_empty() {
            return;
        }
        let mut end = inner.bottom();
        if let Some(buttons) = &self.buttons {
            let layout = buttons.layout(area);
            if !layout.confirm.is_empty() {
                end = layout.confirm.y;
                if layout.confirm.y == layout.back.y {
                    (&buttons.line).render(Rect::new(area.x, end, area.width, 1), buf);
                    let x = layout.back.right().saturating_add(3);
                    let width = area.right().saturating_sub(x).saturating_sub(2);
                    if let Some(hint) = &self.hint
                        && hint.width() <= usize::from(width)
                    {
                        hint.render(Rect::new(x, end, width, 1), buf);
                    }
                } else if let [_, primary, _, secondary] = buttons.line.spans.as_slice() {
                    primary.render(layout.confirm, buf);
                    secondary.render(layout.back, buf);
                }
            }
        }
        let inset = 2.min(inner.width.saturating_sub(1) / 2);
        let width = inner.width - inset * 2;
        let height = end.saturating_sub(inner.y);
        let mut body = self.body.clone();
        if height <= 5 {
            body.retain(|line| line.width() != 0);
        }
        let text = Paragraph::new(body).wrap(Wrap { trim: false });
        let rows = text.line_count(width);
        let slack = height.saturating_sub(u16::try_from(rows).unwrap_or(u16::MAX));
        let top = u16::from(slack >= 2);
        let gap = u16::from(slack >= 1);
        let viewport = Rect::new(inner.x + inset, inner.y + top, width, height - top - gap);
        scroll.render_paragraph(viewport, buf, text, rows, self.scrollbar);
    }
}

/// 生成确认/返回动作行。两个按钮共用通用 Button 的 Filled 外壳，靠 tone 区分主次。
#[must_use]
pub fn actions(confirm: &str, back: &str, theme: &ThemeDefinition) -> OverlayActions {
    const INDENT: u16 = 2;
    const GAP: u16 = 2;
    let confirm = button_visual(
        ButtonSpec {
            label: confirm,
            chrome: ButtonChrome::Filled,
            tone: ButtonTone::Primary,
            state: ButtonState::Normal,
        },
        theme,
    );
    let back = button_visual(
        ButtonSpec {
            label: back,
            chrome: ButtonChrome::Filled,
            tone: ButtonTone::Secondary,
            state: ButtonState::Normal,
        },
        theme,
    );
    let confirm_end = INDENT + confirm.width;
    let back_start = confirm_end + GAP;
    let back_end = back_start + back.width;
    OverlayActions {
        line: Line::from(vec![
            Span::raw("  "),
            Span::styled(confirm.text, confirm.style),
            Span::raw("  "),
            Span::styled(back.text, back.style),
        ]),
        confirm: (INDENT, confirm_end),
        back: (back_start, back_end),
    }
}

#[cfg(test)]
#[path = "overlay_test.rs"]
mod tests;
