//! Shared single-line input state and caret-to-cell mapping.
//!
//! Editing (motion, selection, undo/redo, yank) is delegated to
//! [`TextAreaState`]; this type only drops multiline behaviour and adds the
//! masking / horizontal-window mapping a single-line field needs. Callers keep
//! owning geometry, hit testing and focus.
//!
//! Masking is applied at render time: the value itself stays in clear text.
//! `Debug` prints the length only, because a field may hold an API key.

use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::textarea::{TextAreaState, TextAreaStyles};

/// Mask character used for secret fields.
pub const MASK: char = '•';

/// One rendered window of a field plus the caret column inside it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FieldDisplay {
    /// Visible text (already masked when requested), clipped to the field width.
    pub text: String,
    /// Caret column relative to the first visible cell.
    pub caret_col: u16,
    /// Selected cell range `[start, end)` relative to the first visible cell.
    pub selection: Option<(u16, u16)>,
}

/// Editable single-line field.
///
/// The caret is stored as a character index internally; [`Self::caret`] still
/// returns a byte offset for existing callers.
#[derive(Clone, Default)]
pub struct TextField {
    state: TextAreaState,
}

impl std::fmt::Debug for TextField {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TextField")
            .field("len", &self.state.len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for TextField {
    fn eq(&self, other: &Self) -> bool {
        self.state.text == other.state.text && self.state.cursor == other.state.cursor
    }
}

impl Eq for TextField {}

impl TextField {
    /// A field with `value` and the caret at the end.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        let mut field = Self::default();
        field.set_value(value);
        field
    }

    /// Restore a character caret without copying a host's undo history or selection.
    #[must_use]
    pub fn at_char(value: impl Into<String>, caret: usize) -> Self {
        let mut field = Self::new(value);
        field.state.cursor = caret.min(field.state.len());
        field
    }

    /// Current value. Secret callers must not display the result.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.state.text
    }

    /// Whether the trimmed value is empty.
    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.state.text.trim().is_empty()
    }

    /// Caret byte offset.
    #[must_use]
    pub fn caret(&self) -> usize {
        self.state.cursor_byte()
    }

    /// Replace the value and place the caret at the end.
    pub fn set_value(&mut self, value: impl Into<String>) {
        self.state.replace_all_no_undo(value.into());
        self.state.clear_undo_history();
    }

    /// Remove every character.
    pub fn clear(&mut self) {
        self.set_value("");
    }

    /// Characters that can be entered in a single-line field.
    #[must_use]
    pub fn accepts(ch: char) -> bool {
        !ch.is_control() && !matches!(ch, '\u{2028}' | '\u{2029}')
    }

    /// Insert text, dropping control characters and Unicode line separators.
    pub fn insert_str(&mut self, text: &str) {
        let clean: String = text.chars().filter(|&ch| Self::accepts(ch)).collect();
        if clean.is_empty() {
            return;
        }
        self.state.insert_str(&clean);
    }

    /// Insert one character at the caret.
    pub fn insert_char(&mut self, character: char) {
        if Self::accepts(character) {
            self.state.insert_char(character);
        }
    }

    /// Delete the word or selection before the caret.
    ///
    /// The shared [`TextAreaState::delete_word_backward`] is tuned for the
    /// multiline editor and can step over two whitespace-separated words; a
    /// single-line field wants the conventional "delete the previous word"
    /// behaviour, so the boundary is computed here and removed as a selection.
    pub fn delete_word_left(&mut self) {
        if self.state.has_selection() {
            self.state.delete_selection();
            return;
        }
        let chars: Vec<char> = self.state.text.chars().collect();
        let end = self.caret_char();
        let mut start = end;
        while start > 0 && chars[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !chars[start - 1].is_whitespace() {
            start -= 1;
        }
        if start < end {
            self.state.selection_start = Some(start);
            self.state.delete_selection();
        }
    }

    /// Delete the word or selection after the caret.
    pub fn delete_word_right(&mut self) {
        if self.state.has_selection() {
            self.state.delete_selection();
            return;
        }
        let chars: Vec<char> = self.state.text.chars().collect();
        let start = self.caret_char();
        let mut end = start;
        while end < chars.len() && chars[end].is_whitespace() {
            end += 1;
        }
        while end < chars.len() && !chars[end].is_whitespace() {
            end += 1;
        }
        while end < chars.len() && chars[end].is_whitespace() {
            end += 1;
        }
        if end > start {
            self.state.selection_start = Some(start);
            self.state.cursor = end;
            self.state.delete_selection();
        }
    }

    /// Delete the character or selection before the caret.
    pub fn backspace(&mut self) {
        self.state.backspace();
    }

    /// Delete the character or selection under the caret.
    pub fn delete_forward(&mut self) {
        self.state.delete_forward();
    }

    /// Move one character left.
    pub fn move_left(&mut self) {
        self.state.cursor_left();
    }

    /// Move one character right.
    pub fn move_right(&mut self) {
        self.state.cursor_right();
    }

    /// Move to the start.
    pub fn move_home(&mut self) {
        self.state.cursor_home();
    }

    /// Move to the end.
    pub fn move_end(&mut self) {
        self.state.cursor_end();
    }

    /// Move one word left.
    pub fn move_word_left(&mut self) {
        self.state.cursor_word_left();
    }

    /// Move one word right.
    pub fn move_word_right(&mut self) {
        self.state.cursor_word_right();
    }

    /// Extend the selection one character left.
    pub fn extend_left(&mut self) {
        self.state.cursor_left_extend();
    }

    /// Extend the selection one character right.
    pub fn extend_right(&mut self) {
        self.state.cursor_right_extend();
    }

    /// Extend the selection one word left.
    pub fn extend_word_left(&mut self) {
        self.state.cursor_word_left_extend();
    }

    /// Extend the selection one word right.
    pub fn extend_word_right(&mut self) {
        self.state.cursor_word_right_extend();
    }

    /// Extend the selection to the start.
    pub fn extend_home(&mut self) {
        self.state.cursor_home_extend();
    }

    /// Extend the selection to the end.
    pub fn extend_end(&mut self) {
        self.state.cursor_end_extend();
    }

    /// Select the whole value.
    pub fn select_all(&mut self) {
        self.state.select_all();
    }

    /// Undo the last edit. Returns whether anything was undone.
    pub fn undo(&mut self) -> bool {
        self.state.undo()
    }

    /// Redo the last undone edit. Returns whether anything was redone.
    pub fn redo(&mut self) -> bool {
        self.state.redo()
    }

    /// Whether a non-empty selection is active.
    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.state.has_selection()
    }

    /// Normalized character range `[start, end)`.
    #[must_use]
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        self.state.selection_range()
    }

    /// Delete the selection, returning the removed text.
    pub fn delete_selection(&mut self) -> Option<String> {
        self.state.delete_selection()
    }

    /// Edit on press or repeat. Let the owner handle submission and focus changes.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release
            || matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Enter)
            || matches!(key.code, KeyCode::Char(c) if !Self::accepts(c))
        {
            return false;
        }
        match (key.modifiers, key.code) {
            (KeyModifiers::CONTROL, KeyCode::Backspace | KeyCode::Char('w')) => {
                self.delete_word_left()
            }
            (KeyModifiers::CONTROL, KeyCode::Delete) => self.delete_word_right(),
            _ => return self.state.edit_key(key, 1),
        }
        true
    }

    /// Draw a plain-text field with the same window used by `caret_from_column`.
    /// For secrets, use `display(width, true)` and render only the masked value.
    pub fn render(
        &self,
        area: Rect,
        buf: &mut Buffer,
        theme: &ThemeDefinition,
        focused: bool,
        placeholder: &str,
    ) {
        let area = area.intersection(buf.area);
        if area.is_empty() {
            return;
        }
        self.line(Span::default(), area.width, theme, focused, placeholder)
            .render(Rect { height: 1, ..area }, buf);
    }

    /// Same plain-text field for panels that compose styled lines. The prefix
    /// counts towards the total width and never scrolls with the input.
    #[must_use]
    pub fn line(
        &self,
        prefix: Span<'static>,
        width: u16,
        theme: &ThemeDefinition,
        focused: bool,
        placeholder: &str,
    ) -> Line<'static> {
        let budget = usize::from(width).saturating_sub(prefix.width());
        let mut line = Line::from(prefix);
        if budget == 0 {
            return line;
        }
        let view = self.display(budget as u16, false);
        let styles = TextAreaStyles::from_theme(theme);
        let (text, base) = if self.value().is_empty() {
            (placeholder, styles.placeholder)
        } else {
            (
                view.text.as_str(),
                Style::new().fg(theme.semantic.text.primary),
            )
        };
        // Group adjacent graphemes into runs. Keep the cursor and selection
        // on the same cell boundaries as the field's horizontal viewport.
        let mut col = 0;
        let mut start = 0;
        let mut visible = 0;
        let mut current = base;
        for (byte, glyph) in text.grapheme_indices(true) {
            let end = col + glyph.width();
            if end > budget {
                break;
            }
            let mut style = base;
            if focused
                && view
                    .selection
                    .is_some_and(|(from, to)| usize::from(from) < end && col < usize::from(to))
            {
                style = style.patch(styles.selection);
            }
            if focused && (col..end).contains(&usize::from(view.caret_col)) {
                style = style.patch(styles.cursor);
            }
            if style != current {
                if start < byte {
                    line.push_span(Span::styled(text[start..byte].to_owned(), current));
                }
                start = byte;
                current = style;
            }
            col = end;
            visible = byte + glyph.len();
        }
        if start < visible {
            line.push_span(Span::styled(text[start..visible].to_owned(), current));
        }
        if focused && col == usize::from(view.caret_col) && col < budget {
            line.push_span(Span::styled(" ", styles.cursor));
        }
        line
    }

    /// Visible window for the current caret.
    #[must_use]
    pub fn display(&self, width: u16, masked: bool) -> FieldDisplay {
        self.window(width, masked).1
    }

    /// Return the first character index and the painted cells together. A
    /// character cursor inside a combined glyph uses its leading cell.
    fn window(&self, width: u16, masked: bool) -> (usize, FieldDisplay) {
        let width = usize::from(width.max(1));
        let selection = self.state.selection_range();
        if masked {
            let caret = self.caret_char();
            let first = caret.saturating_sub(width - 1);
            let visible = (self.state.len() - first).min(width);
            return (
                first,
                FieldDisplay {
                    text: MASK.to_string().repeat(visible),
                    caret_col: (caret - first) as u16,
                    selection: selection.and_then(|(a, b)| {
                        let a = a.saturating_sub(first);
                        let b = b.saturating_sub(first).min(visible);
                        (a < b).then_some((a as u16, b as u16))
                    }),
                },
            );
        }

        let value = self.value();
        let caret = self.caret();
        let mut start = caret;
        let mut col = 0;
        // Walk whole glyphs once instead of measuring every prefix of a long URL.
        for (byte, glyph) in value.grapheme_indices(true).rev() {
            if byte >= caret {
                continue;
            }
            if byte + glyph.len() <= caret {
                let next = col + glyph.width();
                if next >= width {
                    break;
                }
                col = next;
            }
            start = byte;
        }

        let first = value[..start].chars().count();
        let mut index = first;
        let mut used = 0;
        let mut view = FieldDisplay {
            caret_col: col as u16,
            ..FieldDisplay::default()
        };
        for glyph in value[start..].graphemes(true) {
            let end = used + glyph.width();
            if end > width {
                break;
            }
            let next = index + glyph.chars().count();
            if used < end && selection.is_some_and(|(a, b)| a < next && b > index) {
                view.selection.get_or_insert((used as u16, end as u16)).1 = end as u16;
            }
            view.text.push_str(glyph);
            used = end;
            index = next;
        }
        (first, view)
    }

    /// Reuse the painted window, including wide glyphs and the masked view.
    pub fn caret_from_column(&mut self, column: u16, width: u16, masked: bool) {
        let (mut target, view) = self.window(width, masked);
        let mut cells = 0;
        for glyph in view.text.graphemes(true) {
            cells += glyph.width();
            if usize::from(column) < cells {
                break;
            }
            target += glyph.chars().count();
        }
        self.state.cursor = target;
        self.state.cancel_selection();
    }

    /// Caret character index, clamped to the text length.
    #[must_use]
    pub fn caret_char(&self) -> usize {
        self.state.cursor.min(self.state.len())
    }
}

#[cfg(test)]
#[path = "input_test.rs"]
mod tests;
