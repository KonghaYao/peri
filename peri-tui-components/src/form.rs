//! Theme-driven form rows. The host keeps focus, translations, secret masking and hit geometry.
mod fields;
pub use fields::{FieldMode, Form, FormEvent, FormField};

use peri_theme::theme::ThemeDefinition;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::button::{ButtonChrome, ButtonState, ButtonTone, button_style};
use crate::list::ListRowStyles;
use crate::text::{prefix_by_width, suffix_by_width};
use crate::textarea::TextAreaStyles;

/// Copy these once per frame so a field never needs to read a theme or hold a guard.
#[derive(Debug, Clone, Copy, Default)]
pub struct FormStyles {
    pub border: Style,
    pub title: Style,
    pub text: Style,
    pub muted: Style,
    pub dim: Style,
    pub accent: Style,
    pub rows: ListRowStyles,
    pub running: Style,
    pub success: Style,
    pub warning: Style,
    pub error: Style,
    cursor: Style,
    primary: Style,
    secondary: Style,
    danger: Style,
    focused: Style,
}

impl FormStyles {
    #[must_use]
    pub fn from_theme(theme: &ThemeDefinition) -> Self {
        let sem = &theme.semantic;
        let panel = &theme.component.panel;
        let rows = ListRowStyles::panel(theme);
        let filled = |tone, state| button_style(ButtonChrome::Filled, tone, state, theme);
        Self {
            border: Style::new().fg(panel.border),
            title: Style::new().fg(panel.title).add_modifier(Modifier::BOLD),
            text: rows.row(false).label,
            muted: rows.row(false).detail,
            dim: Style::new().fg(sem.text.dim),
            accent: Style::new().fg(sem.accent),
            rows,
            running: Style::new().fg(sem.status.running),
            success: Style::new().fg(sem.status.success),
            warning: Style::new().fg(sem.status.warning),
            error: Style::new().fg(sem.status.error),
            cursor: TextAreaStyles::from_theme(theme).cursor,
            primary: filled(ButtonTone::Primary, ButtonState::Normal),
            secondary: filled(ButtonTone::Secondary, ButtonState::Normal),
            danger: filled(ButtonTone::Danger, ButtonState::Normal),
            focused: filled(ButtonTone::Primary, ButtonState::Focused),
        }
    }

    /// Geometry-only rendering uses the same spans without a theme.
    #[must_use]
    pub fn reset() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn marker(&self, focused: bool) -> Span<'static> {
        if focused {
            Span::styled("❯ ", self.rows.row(true).label)
        } else {
            Span::raw("  ")
        }
    }

    /// The host supplies the label with its own alignment and punctuation.
    #[must_use]
    pub fn field_prefix(&self, label: String, focused: bool) -> [Span<'static>; 2] {
        [
            self.marker(focused),
            Span::styled(
                label,
                if focused {
                    self.rows.row(true).label
                } else {
                    self.muted
                },
            ),
        ]
    }

    #[must_use]
    pub fn button(&self, tone: ButtonTone, focused: bool) -> Style {
        if focused {
            return self.focused;
        }
        match tone {
            ButtonTone::Primary => self.primary,
            ButtonTone::Secondary => self.secondary,
            ButtonTone::Danger => self.danger,
        }
    }

    #[must_use]
    pub fn action(&self, label: &str, tone: ButtonTone, focused: bool) -> Line<'static> {
        Line::from(vec![
            self.marker(focused),
            Span::styled(ButtonChrome::Filled.text(label), self.button(tone, focused)),
        ])
    }

    #[must_use]
    pub fn hints(&self, items: impl IntoIterator<Item = (&'static str, String)>) -> Line<'static> {
        let mut spans = Vec::new();
        for (key, description) in items {
            if !spans.is_empty() {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(key, self.accent.add_modifier(Modifier::BOLD)));
            spans.push(Span::styled(format!(" {description}"), self.muted));
        }
        Line::from(spans)
    }

    /// Focused, single-line display. Pass the already masked value for secrets.
    /// Cursor offsets are character indices, while the viewport budget is in terminal cells.
    #[must_use]
    pub fn editable_value(&self, value: &str, cursor: usize, budget: usize) -> Vec<Span<'static>> {
        if budget == 0 {
            return Vec::new();
        }
        let (before, caret, after) = split_at_cursor(value, cursor);
        let caret_width = caret.width();
        if caret_width == 0 || caret_width > budget {
            // A double-width grapheme cannot be displayed in a single remaining cell.
            return vec![Span::styled(" ", self.cursor)];
        }
        let available = budget - caret_width;
        let mut spans = Vec::with_capacity(5);
        let before_width = before.width();
        let after_width = after.width();

        // Keep some right context, then use the remaining cells for the text
        // preceding the caret. Indicators never displace the caret itself.
        let reserve = if before_width + after_width <= available {
            after_width
        } else {
            after_width
                .min(2)
                .min(available.saturating_sub(usize::from(!before.is_empty())))
        };
        let left_budget = available - reserve;
        let clipped_left = before_width > left_budget && left_budget > 0;
        let left = if before_width <= left_budget {
            before.to_owned()
        } else if clipped_left {
            spans.push(Span::styled("‹", self.dim));
            suffix_by_width(before, left_budget - 1)
        } else {
            String::new()
        };
        let right_budget = available.saturating_sub(usize::from(clipped_left) + left.width());
        if !left.is_empty() {
            spans.push(Span::styled(left, self.text));
        }
        spans.push(Span::styled(caret.to_owned(), self.cursor));
        if right_budget > 0 && !after.is_empty() {
            if after_width <= right_budget {
                spans.push(Span::styled(after.to_owned(), self.text));
            } else {
                let right = prefix_by_width(after, right_budget - 1);
                if !right.is_empty() {
                    spans.push(Span::styled(right, self.text));
                }
                spans.push(Span::styled("›", self.dim));
            }
        }
        spans
    }
}

// Treat a caret anywhere inside a combining sequence or ZWJ emoji as being
// on that whole grapheme. Terminal styling must not split the sequence.
fn split_at_cursor(value: &str, mut cursor: usize) -> (&str, &str, &str) {
    for (start, grapheme) in value.grapheme_indices(true) {
        let chars = grapheme.chars().count();
        if cursor < chars {
            return (&value[..start], grapheme, &value[start + grapheme.len()..]);
        }
        cursor -= chars;
    }
    (value, " ", "")
}

#[cfg(test)]
#[path = "form_test.rs"]
mod tests;
