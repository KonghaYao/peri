//! Stateful adaptation of vercel-labs/tui Form (908ff8e) for Peri's editors.
//! Only validation and field focus are local. The host handles submission.

use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{StatefulWidgetRef, Widget};

use super::FormStyles;
use crate::input::TextField;
use crate::textarea::{TextArea, TextAreaState, TextAreaStyles};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum FieldMode {
    #[default]
    Editable,
    ReadOnly,
    Disabled,
}

enum Editor {
    Single(TextField),
    Multi(TextAreaState, u16),
}

/// A labelled plain-text field. All labels and validation messages come from the caller.
pub struct FormField {
    pub name: String,
    pub label: String,
    pub description: String,
    pub mode: FieldMode,
    /// Error message for an empty or whitespace-only value.
    pub required: Option<String>,
    /// Optional additional validation, run on submit and on edits after a failure.
    pub validate: Option<fn(&str) -> Option<String>>,
    editor: Editor,
    placeholder: String,
    error: Option<String>,
    area: Rect,
}

impl FormField {
    #[must_use]
    pub fn text(name: &str, label: &str, value: &str) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            description: String::new(),
            mode: FieldMode::Editable,
            required: None,
            validate: None,
            editor: Editor::Single(TextField::new(value)),
            placeholder: String::new(),
            error: None,
            area: Rect::default(),
        }
    }

    #[must_use]
    pub fn textarea(name: &str, label: &str, value: &str, rows: u16) -> Self {
        let mut state = TextAreaState::default();
        state.replace_all_no_undo(value.into());
        Self {
            editor: Editor::Multi(state, rows.max(1)),
            ..Self::text(name, label, "")
        }
    }

    pub fn set_placeholder(&mut self, text: &str) {
        match &mut self.editor {
            Editor::Single(_) => self.placeholder = text.into(),
            Editor::Multi(state, _) => state.set_placeholder(text),
        }
    }

    #[must_use]
    pub fn value(&self) -> &str {
        match &self.editor {
            Editor::Single(field) => field.value(),
            Editor::Multi(editor, _) => &editor.text,
        }
    }

    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn check(&mut self) {
        self.error = if self.mode == FieldMode::Disabled {
            None
        } else if self.required.is_some() && self.value().trim().is_empty() {
            self.required.clone()
        } else {
            self.validate.and_then(|validate| validate(self.value()))
        };
    }

    fn rows(&self) -> u16 {
        match self.editor {
            Editor::Single(_) => 1,
            Editor::Multi(_, rows) => rows,
        }
    }

    fn wrap_width(&self) -> usize {
        usize::from(self.area.width.saturating_sub(2).max(1))
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &ThemeDefinition, focused: bool) {
        let styles = FormStyles::from_theme(theme);
        let mut rows = area.rows();
        let Some(header) = rows.next() else { return };
        let style = if self.error.is_some() {
            styles.error
        } else if focused {
            styles.accent
        } else {
            styles.muted
        };
        let mut label = Line::from(vec![
            styles.marker(focused),
            Span::styled(&self.label, style),
        ]);
        if self.required.is_some() {
            label.push_span(Span::styled(" *", styles.error));
        }
        label.render(header, buf);
        let indent = area.width.min(2);
        self.area = Rect::new(
            area.x + indent,
            area.y + 1,
            area.width - indent,
            self.rows().min(area.height - 1),
        );
        if self.area.is_empty() {
            return;
        }
        let base = styles.text.bg(theme.semantic.surface.raised);
        buf.set_style(self.area, base);
        match &mut self.editor {
            Editor::Single(field) => {
                field.render(self.area, buf, theme, focused, &self.placeholder)
            }
            Editor::Multi(state, _) => TextArea::with_styles(TextAreaStyles::from_theme(theme))
                .show_cursor(focused)
                .base_style(base)
                .render_ref(self.area, buf, state),
        }
        if self.mode == FieldMode::Disabled {
            buf.set_style(self.area, styles.dim);
        }
        if self.area.bottom() < area.bottom() {
            let (message, style) = self
                .error
                .as_ref()
                .map_or((&self.description, styles.muted), |error| {
                    (error, styles.error)
                });
            buf.set_stringn(
                self.area.x,
                self.area.bottom(),
                message,
                usize::from(self.area.width),
                style,
            );
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum FormEvent {
    Ignored,
    Handled,
    Invalid,
    Submit,
    Cancel,
}

/// Fields stay in declaration order. Read values on `FormEvent::Submit`.
pub struct Form {
    fields: Vec<FormField>,
    focus: Option<usize>,
}

impl Form {
    #[must_use]
    pub fn new(fields: Vec<FormField>) -> Self {
        let focus = fields
            .iter()
            .position(|field| field.mode == FieldMode::Editable);
        Self { fields, focus }
    }

    #[must_use]
    pub fn fields(&self) -> &[FormField] {
        &self.fields
    }

    #[must_use]
    pub fn focused(&self) -> Option<usize> {
        self.focus
    }

    fn cycle(&mut self, reverse: bool) {
        let Some(current) = self.focus else { return };
        let len = self.fields.len();
        for delta in 1..=len {
            let next = (current + if reverse { len - delta } else { delta }) % len;
            if self.fields[next].mode == FieldMode::Editable {
                self.focus = Some(next);
                break;
            }
        }
    }

    pub fn submit(&mut self) -> FormEvent {
        for field in &mut self.fields {
            field.check();
        }
        if self.fields.iter().any(|field| field.error.is_some()) {
            if let Some(index) = self
                .fields
                .iter()
                .position(|field| field.mode == FieldMode::Editable && field.error.is_some())
            {
                self.focus = Some(index);
            }
            FormEvent::Invalid
        } else {
            FormEvent::Submit
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> FormEvent {
        if key.kind == KeyEventKind::Release {
            return FormEvent::Ignored;
        }
        match key.code {
            KeyCode::Esc => return FormEvent::Cancel,
            KeyCode::Tab | KeyCode::BackTab => {
                self.cycle(
                    key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT),
                );
                return FormEvent::Handled;
            }
            _ => {}
        }
        let Some(index) = self.focus else {
            return FormEvent::Ignored;
        };
        let field = &mut self.fields[index];
        if key.code == KeyCode::Enter
            && (matches!(field.editor, Editor::Single(_))
                || key.modifiers.contains(KeyModifiers::CONTROL))
        {
            return self.submit();
        }
        let width = field.wrap_width();
        let handled = match &mut field.editor {
            Editor::Single(input) => input.key(key),
            Editor::Multi(state, _) => state.edit_key(key, width),
        };
        if !handled {
            return FormEvent::Ignored;
        }
        if field.error.is_some() {
            field.check();
        }
        FormEvent::Handled
    }

    /// Hit-test only the most recently drawn input rows.
    pub fn mouse(&mut self, event: MouseEvent) -> bool {
        if event.kind != MouseEventKind::Down(MouseButton::Left) {
            return false;
        }
        for (index, field) in self.fields.iter_mut().enumerate() {
            let area = field.area;
            if field.mode != FieldMode::Editable || !area.contains((event.column, event.row).into())
            {
                continue;
            }
            self.focus = Some(index);
            let col = event.column - area.x;
            let width = field.wrap_width();
            match &mut field.editor {
                Editor::Single(input) => input.caret_from_column(col, area.width, false),
                Editor::Multi(editor, _) => editor.place_caret(
                    usize::from(event.row - area.y),
                    usize::from(col),
                    width,
                    usize::from(area.height),
                ),
            }
            return true;
        }
        false
    }

    /// Reserve label and message rows so validation never moves a field.
    /// Keep the focused editor visible even on a short terminal.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &ThemeDefinition, focused: bool) {
        let area = area.intersection(buf.area);
        let mut first = self.focus.unwrap_or(0);
        let mut space = area.height.saturating_sub(
            self.fields
                .get(first)
                .map_or(0, |f| f.rows().saturating_add(2)),
        );
        while first > 0 {
            let cost = self.fields[first - 1].rows().saturating_add(2);
            if cost > space {
                break;
            }
            space -= cost;
            first -= 1;
        }
        let mut y = area.y;
        for (index, field) in self.fields.iter_mut().enumerate() {
            field.area = Rect::default();
            if index < first || y >= area.bottom() {
                continue;
            }
            let height = field.rows().saturating_add(2).min(area.bottom() - y);
            field.render(
                Rect::new(area.x, y, area.width, height),
                buf,
                theme,
                focused && self.focus == Some(index),
            );
            y += height;
        }
    }
}

#[cfg(test)]
#[path = "fields_test.rs"]
mod tests;
