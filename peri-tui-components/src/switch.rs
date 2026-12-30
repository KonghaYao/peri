//! Switch adapted from vercel-labs/tui @ 908ff8e (Apache-2.0).
use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::button::{ButtonState, ButtonTone};
use crate::choice::segment;
use crate::text::truncate_to_width;

#[derive(Debug, Clone, Default)]
pub struct Switch {
    pub checked: bool,
    pub disabled: bool,
    field: Rect,
}

impl Switch {
    #[must_use]
    pub fn new(checked: bool) -> Self {
        Self {
            checked,
            ..Self::default()
        }
    }

    /// An inline alternative for rows with localized on/off labels and one hit area.
    #[must_use]
    pub fn segments(&self, on: &str, off: &str, theme: &ThemeDefinition) -> [Span<'static>; 3] {
        let state = if self.disabled {
            ButtonState::Disabled
        } else {
            ButtonState::Normal
        };
        [
            segment(on, self.checked, ButtonTone::Primary, state, theme),
            Span::raw(" "),
            segment(off, !self.checked, ButtonTone::Secondary, state, theme),
        ]
    }

    pub fn toggle(&mut self) -> bool {
        if self.disabled {
            return false;
        }
        self.checked = !self.checked;
        true
    }

    pub fn key(&mut self, key: KeyEvent) -> bool {
        key.kind == KeyEventKind::Press
            && key.modifiers.is_empty()
            && matches!(key.code, KeyCode::Char(' ') | KeyCode::Enter)
            && self.toggle()
    }

    pub fn mouse(&mut self, event: MouseEvent) -> bool {
        event.kind == MouseEventKind::Down(MouseButton::Left)
            && self.field.contains((event.column, event.row).into())
            && self.toggle()
    }

    pub fn render(
        &mut self,
        label: &str,
        area: Rect,
        buf: &mut Buffer,
        theme: &ThemeDefinition,
        focused: bool,
    ) {
        self.field = area
            .intersection(buf.area)
            .rows()
            .next()
            .unwrap_or_default();
        if self.field.is_empty() {
            return;
        }
        let sem = &theme.semantic;
        let color = if self.disabled {
            sem.text.dim
        } else if self.checked {
            sem.accent
        } else {
            sem.text.muted
        };
        let mut style = Style::new().fg(color);
        if focused && !self.disabled {
            style = style.add_modifier(Modifier::BOLD).bg(sem.surface.selection);
        }
        let mark = if self.checked {
            "━━●"
        } else {
            "○──"
        };
        let text = truncate_to_width(&format!("{mark} {label}"), self.field.width.into());
        buf.set_string(self.field.x, self.field.y, text, style);
    }
}
