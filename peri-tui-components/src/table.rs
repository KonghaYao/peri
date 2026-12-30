//! Single-line data rows with a fixed header. Adapted from vercel-labs/tui
//! (908ff8e), using the same navigation and viewport as Peri's Listbox.
//!
//! Indices address the caller's full row slice. Reset the table when changing
//! the identity or order of rows, e.g. when applying a new filter.

use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

mod grid;
pub use grid::Grid;

use crate::choice::{ChoiceKind, Listbox};
use crate::list::ListRowStyles;
use crate::text::truncate_to_width;

#[derive(Debug, Clone, Copy)]
pub struct TableColumn<'a> {
    pub label: &'a str,
    /// Columns without a fixed width divide the remaining cells.
    pub width: Option<u16>,
    pub align: Alignment,
}

impl<'a> TableColumn<'a> {
    #[must_use]
    pub const fn new(label: &'a str, width: Option<u16>) -> Self {
        Self {
            label,
            width,
            align: Alignment::Left,
        }
    }

    #[must_use]
    pub const fn right(mut self) -> Self {
        self.align = Alignment::Right;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum TableEvent {
    Ignored,
    Handled,
    /// Enter, Space or a click on a row of a single-selection table.
    Activated(usize),
    /// Read the new selection with [`Table::selections`].
    SelectionChanged,
}

#[derive(Debug, Clone, Default)]
pub struct Table {
    cursor: Listbox,
    multiple: bool,
}

impl Table {
    #[must_use]
    pub fn multiple() -> Self {
        Self {
            multiple: true,
            cursor: Listbox::new(ChoiceKind::Multiple, []),
        }
    }

    /// Up and Down wrap at the ends by default.
    #[must_use]
    pub fn with_loop(mut self, enabled: bool) -> Self {
        self.cursor = self.cursor.with_loop(enabled);
        self
    }

    /// Keep the selection but reject both keyboard and pointer input.
    pub fn set_disabled(&mut self, disabled: bool) {
        self.cursor.disabled = disabled;
    }

    /// Move the keyboard cursor without changing the selection.
    pub fn highlight(&mut self, index: usize) {
        self.cursor.highlight(index);
    }

    /// Zero for an empty table. Use `rows.get(index)` for optional content.
    #[must_use]
    pub fn highlighted(&self) -> usize {
        self.cursor.highlighted()
    }

    pub fn selections(&self) -> impl Iterator<Item = usize> + '_ {
        self.cursor.selections()
    }

    fn picked(&self) -> TableEvent {
        if self.multiple {
            TableEvent::SelectionChanged
        } else {
            TableEvent::Activated(self.highlighted())
        }
    }

    /// The first column supplies typeahead labels. Navigation and matching
    /// have the same focus and scrolling behavior as a listbox.
    pub fn key<'a>(&mut self, rows: &[impl AsRef<[Span<'a>]>], event: KeyEvent) -> TableEvent {
        let count = rows.len();
        if self.cursor.disabled || count == 0 {
            return TableEvent::Ignored;
        }
        let extend = self.multiple
            && event.modifiers.contains(KeyModifiers::SHIFT)
            && !matches!(event.code, KeyCode::Char(_));
        let handled = if matches!(event.code, KeyCode::Char(c) if !c.is_whitespace()) {
            let labels: Vec<_> = rows
                .iter()
                .map(|row| {
                    row.as_ref()
                        .first()
                        .map_or("", |cell| cell.content.as_ref())
                })
                .collect();
            self.cursor.key(&labels, event)
        } else {
            self.cursor.navigate(count, event)
        };
        if !handled {
            TableEvent::Ignored
        } else if extend || matches!(event.code, KeyCode::Enter | KeyCode::Char(' ')) {
            self.picked()
        } else {
            TableEvent::Handled
        }
    }

    /// The last rendered body excludes the header, clipped rows and padding.
    pub fn mouse(&mut self, count: usize, event: MouseEvent) -> TableEvent {
        if count == 0 || !self.cursor.pointer(count, event) {
            TableEvent::Ignored
        } else if event.kind == MouseEventKind::Down(MouseButton::Left) {
            self.picked()
        } else {
            TableEvent::Handled
        }
    }

    /// Rows may be arrays or vectors of styled spans, one per cell. A short
    /// row leaves the rest of its columns blank.
    pub fn render<'a>(
        &mut self,
        columns: &[TableColumn<'_>],
        rows: &[impl AsRef<[Span<'a>]>],
        area: Rect,
        buf: &mut Buffer,
        theme: &ThemeDefinition,
        focused: bool,
    ) {
        let area = area.intersection(buf.area);
        let body = Rect::new(
            area.x,
            area.y.saturating_add(1),
            area.width,
            area.height.saturating_sub(1),
        );
        let viewport = self.cursor.viewport(rows.len(), body);
        if area.is_empty() {
            return;
        }
        let layout = column_rects(columns, area);
        let heading = Style::new()
            .fg(theme.semantic.text.muted)
            .add_modifier(Modifier::BOLD);
        for (column, rect) in columns.iter().zip(&layout) {
            draw_cell(*rect, buf, column, column.label, heading);
        }
        let styles = if focused {
            ListRowStyles::filled(theme)
        } else {
            ListRowStyles::panel(theme)
        };
        for ((index, cells), row) in viewport.window(rows).zip(body.rows()) {
            let mut style = if self.cursor.disabled {
                Style::new().fg(theme.semantic.text.dim)
            } else {
                styles.row(self.highlighted() == index).label
            };
            if self.cursor.is_selected(index) {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            buf.set_style(row, style);
            for ((column, rect), cell) in columns.iter().zip(&layout).zip(cells.as_ref()) {
                draw_cell(
                    Rect { y: row.y, ..*rect },
                    buf,
                    column,
                    cell.content.as_ref(),
                    if self.cursor.disabled {
                        style
                    } else {
                        style.patch(cell.style)
                    },
                );
            }
        }
    }
}

fn draw_cell(rect: Rect, buf: &mut Buffer, column: &TableColumn<'_>, text: &str, style: Style) {
    if !rect.is_empty() {
        Line::styled(truncate_to_width(text, rect.width.into()), style)
            .alignment(column.align)
            .render(rect, buf);
    }
}

// Reserve the one-cell gaps and all fixed columns before dividing free space.
// Give the last flexible column the rounding remainder.
fn column_rects(columns: &[TableColumn<'_>], area: Rect) -> Vec<Rect> {
    let fixed = columns
        .iter()
        .filter_map(|column| column.width)
        .fold(0u16, u16::saturating_add);
    let mut flexible = columns
        .iter()
        .filter(|column| column.width.is_none())
        .count();
    let mut left = usize::from(area.width.saturating_sub(fixed))
        .saturating_sub(columns.len().saturating_sub(1));
    let share = left / flexible.max(1);
    let mut x = area.x;
    columns
        .iter()
        .map(|column| {
            let width = column
                .width
                .unwrap_or_else(|| {
                    flexible -= 1;
                    let give = if flexible == 0 { left } else { share };
                    left -= give;
                    give as u16
                })
                .min(area.right().saturating_sub(x));
            let rect = Rect::new(x, area.y, width, 1);
            x = rect.right().saturating_add(1);
            rect
        })
        .collect()
}

#[cfg(test)]
#[path = "table_test.rs"]
mod tests;
