//! Select adapted from vercel-labs/tui @ 908ff8e (Apache-2.0).
use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Clear, Widget};

use super::{ChoiceKind, Listbox};
use crate::list::ListRowStyles;
use crate::text::truncate_to_width;

/// The field and its popup share the selected value. Draw last and route events
/// here first while open, so an outside click closes without clicking through.
#[derive(Debug, Clone, Default)]
pub struct Select {
    list: Listbox,
    field: Rect,
    open: bool,
}

impl Select {
    #[must_use]
    pub fn new(index: Option<usize>) -> Self {
        Self {
            list: Listbox::new(ChoiceKind::Manual, index),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.list.selected()
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn set_disabled(&mut self, disabled: bool) {
        self.list.disabled = disabled;
        if disabled {
            self.close();
        }
    }

    pub fn open(&mut self) {
        if !self.list.disabled {
            self.list.highlight(self.selected().unwrap_or_default());
            self.list.prefix.clear();
            self.open = true;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.list.area = Rect::default();
    }

    /// The first row is the field. The remaining rows bound the raised popup.
    pub fn render(
        &mut self,
        items: &[&str],
        area: Rect,
        buf: &mut Buffer,
        theme: &ThemeDefinition,
        focused: bool,
    ) {
        let area = area.intersection(buf.area);
        self.field = area.rows().next().unwrap_or_default();
        self.list.reconcile(items.len());
        if area.height < 2 || area.width == 0 || items.is_empty() {
            self.close();
        }
        if self.field.is_empty() {
            return;
        }
        let shown = self.selected().map(|i| items[i]).unwrap_or("—");
        let style = if self.list.disabled {
            Style::new().fg(theme.semantic.text.dim)
        } else {
            ListRowStyles::filled(theme).row(focused || self.open).label
        };
        let label = truncate_to_width(shown, usize::from(area.width).saturating_sub(2));
        buf.set_style(self.field, style);
        buf.set_string(area.x, area.y, label, style);
        buf.set_string(
            area.right() - 1,
            area.y,
            if self.open { "▴" } else { "▾" },
            style,
        );
        if self.open {
            let rows = usize::from(area.height - 1).min(items.len()) as u16;
            let popup = Rect::new(area.x, area.y + 1, area.width, rows);
            Clear.render(popup, buf);
            buf.set_style(popup, Style::new().bg(theme.semantic.surface.sunken));
            self.list.render(items, popup, buf, theme, true);
        }
    }

    pub fn key(&mut self, items: &[&str], key: KeyEvent) -> bool {
        if self.list.disabled || key.kind == KeyEventKind::Release {
            return false;
        }
        let confirm = matches!(key.code, KeyCode::Enter | KeyCode::Char(' '));
        if !self.open {
            if !items.is_empty()
                && key.modifiers.is_empty()
                && (confirm || key.code == KeyCode::Down)
            {
                self.open();
                return true;
            }
            return false;
        }
        if key.code == KeyCode::Esc || (self.list.key(items, key) && confirm) {
            self.close();
        }
        true
    }

    pub fn mouse(&mut self, items: &[&str], event: MouseEvent) -> bool {
        let click = event.kind == MouseEventKind::Down(MouseButton::Left);
        if self.open {
            self.list.mouse(items, event);
            if click {
                self.close();
            }
            return true;
        }
        if !self.list.disabled
            && !items.is_empty()
            && click
            && self.field.contains((event.column, event.row).into())
        {
            self.open();
            return true;
        }
        false
    }
}
