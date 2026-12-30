//! Row viewport adapted from vercel-labs/tui ScrollArea (908ff8e).
//! The host supplies content, focus and clipboard access. Only visible rows are drawn.

use std::ops::Range;

use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Widget;
use ratatui_kit::components::scroll_view::ScrollViewState;

use crate::scrollbar::{SCROLL_LINES, ScrollbarStyles, VerticalBar, VerticalPress, bounded_offset};
use crate::selection::{
    SelectionPoint, highlight_range, highlight_style, line_byte_range, line_plain_text,
};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollAnchor {
    #[default]
    Top,
    /// Preserve the reading position when history is prepended above the view.
    End,
}

#[derive(Debug, Clone, Copy)]
pub struct ScrollOptions {
    pub anchor: ScrollAnchor,
    /// Follow new rows until the user scrolls away from the last page.
    pub stick_to_end: bool,
    pub scrollbar: bool,
    pub wheel_rows: u16,
    /// Allow drag selection in `render_lines`. Custom row painters own their selection.
    pub selectable: bool,
}

impl Default for ScrollOptions {
    fn default() -> Self {
        Self {
            anchor: ScrollAnchor::Top,
            stick_to_end: false,
            scrollbar: true,
            wheel_rows: SCROLL_LINES,
            selectable: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Drag {
    Thumb(u16),
    Text,
}

#[derive(Default, Debug, Clone)]
pub struct ScrollArea {
    pub options: ScrollOptions,
    offset: usize,
    total: usize,
    reveal: Option<usize>,
    area: Rect,
    bar: Option<VerticalBar>,
    drawn_offset: usize,
    drag: Option<Drag>,
    text: bool,
    selection: Option<(SelectionPoint, SelectionPoint)>,
}

/// Smallest movement that exposes a row, including after content shrinks.
fn reveal_offset(offset: usize, row: usize, total: usize, height: usize) -> usize {
    if height == 0 || total == 0 {
        return offset;
    }
    let row = row.min(total - 1);
    offset
        .clamp(row.saturating_sub(height - 1), row)
        .min(total.saturating_sub(height))
}

/// Reveal a logical row in a host-owned ScrollView without changing its horizontal position.
pub fn reveal_row(state: &mut ScrollViewState, row: usize, total: usize, height: usize) {
    let mut offset = state.offset();
    let next = reveal_offset(offset.y.into(), row, total, height);
    offset.y = u16::try_from(next).unwrap_or(u16::MAX);
    state.set_offset(offset);
}

impl ScrollArea {
    #[must_use]
    pub fn offset(&self) -> usize {
        self.offset
    }

    #[must_use]
    pub fn max_offset(&self) -> usize {
        self.total.saturating_sub(usize::from(self.area.height))
    }

    /// Scroll within the last measured content bounds.
    pub fn scroll_to(&mut self, row: usize) -> bool {
        self.reveal = None;
        let before = self.offset;
        self.offset = row.min(self.max_offset());
        self.offset != before
    }

    /// Bring a row into view with the smallest movement, using the next frame's bounds.
    pub fn reveal(&mut self, row: usize) {
        self.reveal = Some(row);
    }

    /// Content only, excluding the scrollbar column.
    #[must_use]
    pub fn viewport(&self) -> Rect {
        Rect {
            width: self
                .area
                .width
                .saturating_sub(u16::from(self.bar.is_some())),
            ..self.area
        }
    }

    /// Index in the most recently painted frame, even after a pending wheel event.
    #[must_use]
    pub fn row_at(&self, x: u16, y: u16) -> Option<usize> {
        if !self.viewport().contains((x, y).into()) {
            return None;
        }
        let row = self
            .drawn_offset
            .saturating_add(usize::from(y - self.area.y));
        (row < self.total).then_some(row)
    }

    fn layout(&mut self, area: Rect, total: usize, text: bool) -> Range<usize> {
        if self.area != area || self.total != total || self.text != text {
            self.cancel_drag();
        }
        if !text || self.total != total {
            self.selection = None;
        }
        self.text = text;
        let follow = self.options.stick_to_end && self.offset == self.max_offset();
        if self.options.anchor == ScrollAnchor::End && self.total != 0 {
            self.offset = total.saturating_sub(self.total.saturating_sub(self.offset));
        }
        self.area = area;
        self.total = total;
        self.offset = if follow {
            self.max_offset()
        } else {
            self.offset.min(self.max_offset())
        };
        let height = usize::from(area.height);
        if !area.is_empty()
            && let Some(index) = self.reveal.take()
        {
            self.offset = reveal_offset(self.offset, index, total, height);
        }
        self.drawn_offset = self.offset;
        self.bar = if self.options.scrollbar && area.width >= 2 {
            VerticalBar::new(area.height, height, total, self.offset)
        } else {
            None
        };
        self.offset..self.offset.saturating_add(height).min(total)
    }

    /// Scroll wrapped text by visual rows. The host reserves a column next to
    /// the paragraph for the scrollbar so its appearance cannot change wrapping.
    pub(crate) fn render_paragraph(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        paragraph: ratatui::widgets::Paragraph<'_>,
        rows: usize,
        styles: ScrollbarStyles,
    ) {
        let mut with_bar = area;
        if area.right() < buf.area.right() {
            with_bar.width += 1;
        }
        let visible = self.layout(with_bar, rows, false);
        let offset = u16::try_from(visible.start).unwrap_or(u16::MAX);
        paragraph.scroll((offset, 0)).render(area, buf);
        if let Some(bar) = self.bar {
            bar.paint(with_bar, buf, styles.thumb, styles.arrow);
        }
    }

    /// Draw an arbitrarily large set without materializing offscreen content.
    pub fn render_rows(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        total: usize,
        theme: &ThemeDefinition,
        mut draw: impl FnMut(usize, Rect, &mut Buffer),
    ) {
        let rows = self.layout(area.intersection(buf.area), total, false);
        self.paint(rows, buf, theme, &mut draw);
    }

    /// Draw one left-aligned line per row. Clear the selection when replacing a document.
    pub fn render_lines(
        &mut self,
        area: Rect,
        buf: &mut Buffer,
        lines: &[Line<'_>],
        theme: &ThemeDefinition,
    ) {
        let rows = self.layout(
            area.intersection(buf.area),
            lines.len(),
            self.options.selectable,
        );
        let style = highlight_style(theme.semantic.surface.selection, true);
        self.paint(rows, buf, theme, &mut |index, rect, buf| {
            let line = &lines[index];
            if let Some(range) = self
                .selection
                .and_then(|points| selected_range(points, index, &line_plain_text(line)))
            {
                highlight_range(line, range, style).render(rect, buf);
            } else {
                line.render(rect, buf);
            }
        });
    }

    fn paint(
        &self,
        rows: Range<usize>,
        buf: &mut Buffer,
        theme: &ThemeDefinition,
        draw: &mut impl FnMut(usize, Rect, &mut Buffer),
    ) {
        let view = self.viewport();
        if view.is_empty() {
            return;
        }
        for (index, rect) in rows.zip(view.rows()) {
            draw(index, rect, buf);
        }
        if let Some(bar) = self.bar {
            let styles = ScrollbarStyles::from_theme(theme);
            bar.paint(self.area, buf, styles.thumb, styles.arrow);
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release || self.area.is_empty() {
            return false;
        }
        let page = i32::from(self.area.height.saturating_sub(1).max(1));
        let delta = match (key.modifiers, key.code) {
            (KeyModifiers::NONE, KeyCode::Up) | (KeyModifiers::CONTROL, KeyCode::Char('p')) => -1,
            (KeyModifiers::NONE, KeyCode::Down) | (KeyModifiers::CONTROL, KeyCode::Char('n')) => 1,
            (KeyModifiers::NONE, KeyCode::PageUp) => -page,
            (KeyModifiers::NONE, KeyCode::PageDown | KeyCode::Char(' ')) => page,
            (KeyModifiers::NONE, KeyCode::Home) => return self.scroll_to(0),
            (KeyModifiers::NONE, KeyCode::End) => return self.scroll_to(self.max_offset()),
            _ => return false,
        };
        self.scroll_to(bounded_offset(self.offset, delta, self.max_offset()))
    }

    pub fn cancel_drag(&mut self) {
        self.drag = None;
    }

    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.selection.is_some_and(|(start, end)| start != end)
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        if matches!(self.drag, Some(Drag::Text)) {
            self.cancel_drag();
        }
    }

    /// Copy from the same display-column range as the highlight. No clipboard side effects.
    #[must_use]
    pub fn selected_text(&self, lines: &[Line<'_>]) -> Option<String> {
        let (a, b) = self.selection?;
        let (start, end) = SelectionPoint::ordered(a, b);
        if start == end || end.row >= lines.len() {
            return None;
        }
        let mut text = String::new();
        for index in start.row..=end.row {
            if index > start.row {
                text.push('\n');
            }
            let plain = line_plain_text(lines.get(index)?);
            if let Some(range) = selected_range((start, end), index, &plain) {
                text.push_str(&plain[range]);
            }
        }
        (!text.is_empty()).then_some(text)
    }

    /// Deliver drag and release events even outside the viewport.
    pub fn mouse(&mut self, event: MouseEvent) -> bool {
        let (x, y) = (event.column, event.row);
        match event.kind {
            MouseEventKind::Up(MouseButton::Left) => return self.drag.take().is_some(),
            MouseEventKind::Drag(MouseButton::Left) => match self.drag {
                Some(Drag::Thumb(grab)) => {
                    if let Some(bar) = self.bar {
                        self.scroll_to(bar.drag_offset(self.area, y, grab));
                    }
                    return true;
                }
                Some(Drag::Text) => {
                    let view = self.viewport();
                    if y < view.y {
                        self.scroll_to(self.offset.saturating_sub(1));
                    } else if y >= view.bottom() {
                        self.scroll_to(self.offset.saturating_add(1));
                    }
                    let row = self.offset.saturating_add(usize::from(
                        y.saturating_sub(view.y).min(view.height.saturating_sub(1)),
                    ));
                    if let Some((_, end)) = &mut self.selection {
                        *end = SelectionPoint::new(
                            row.min(self.total.saturating_sub(1)),
                            x.saturating_sub(view.x).min(view.width),
                        );
                    }
                    return true;
                }
                None => return false,
            },
            MouseEventKind::Down(MouseButton::Left) => self.cancel_drag(),
            _ => {}
        }
        if !self.area.contains((x, y).into()) {
            return false;
        }
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let step = i32::from(self.options.wheel_rows.max(1));
                let delta = if event.kind == MouseEventKind::ScrollUp {
                    -step
                } else {
                    step
                };
                self.scroll_to(bounded_offset(self.offset, delta, self.max_offset()))
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(bar) = self.bar
                    && x == self.area.right() - 1
                {
                    match bar.press(self.area, y) {
                        VerticalPress::Top => self.offset = 0,
                        VerticalPress::Bottom => self.offset = self.max_offset(),
                        VerticalPress::Thumb { grab } => self.drag = Some(Drag::Thumb(grab)),
                        VerticalPress::Track { offset } => self.offset = offset,
                    }
                    return true;
                }
                if self.text
                    && let Some(row) = self.row_at(x, y)
                {
                    let point = SelectionPoint::new(row, x - self.area.x);
                    self.selection = Some((point, point));
                    self.drag = Some(Drag::Text);
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}

fn selected_range(
    (a, b): (SelectionPoint, SelectionPoint),
    index: usize,
    plain: &str,
) -> Option<Range<usize>> {
    let (start, end) = SelectionPoint::ordered(a, b);
    if start == end {
        return None;
    }
    line_byte_range(plain, &[0], index..index + 1, start, end)
}

#[cfg(test)]
#[path = "scroll_area_test.rs"]
mod tests;
