//! Local adaptation of vercel-labs/tui's profile form (908ff8e).

use peri_tui_components::button::{Button, ButtonChrome, ButtonState, ButtonTone};
use peri_tui_components::form::{FieldMode, Form, FormEvent, FormField, FormStyles};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use super::{StoryState, Variant, theme};

pub(crate) const VARIANTS: &[Variant] = &[
    Variant {
        key: "edit",
        note: "Edit a local profile. Tab skips the read-only handle.",
        initial: || preview("Ada Chen", false),
    },
    Variant {
        key: "required",
        note: "Enter a name to clear the error, then click Save profile.",
        initial: || preview("", true),
    },
    Variant {
        key: "saved",
        note: "The submitted values stay in this preview until you switch stories.",
        initial: || preview("Ada Chen", true),
    },
];

fn preview(name: &str, submit: bool) -> StoryState {
    let mut display = FormField::text("name", "Display name", name);
    display.set_placeholder("Enter a name");
    display.required = Some("A display name is required.".into());
    display.validate =
        Some(|value| (value.chars().count() > 32).then(|| "Use up to 32 characters.".into()));
    let mut slug = FormField::text("slug", "Handle", "@ada");
    slug.mode = FieldMode::ReadOnly;
    slug.description = "Read only".into();
    let mut bio = FormField::textarea(
        "bio",
        "Bio",
        "Design engineer at Orbit.\nBuilding tools for the terminal.",
        3,
    );
    bio.description = "Enter adds a line. Ctrl-Enter saves.".into();
    let mut preview = Preview {
        form: Form::new(vec![display, slug, bio]),
        save: Rect::default(),
        saved: None,
    };
    if submit {
        let event = preview.form.submit();
        preview.update(event);
    }
    StoryState::Profile(Box::new(preview))
}

pub(crate) struct Preview {
    form: Form,
    save: Rect,
    saved: Option<Vec<String>>,
}

impl Preview {
    fn update(&mut self, event: FormEvent) -> bool {
        match event {
            FormEvent::Submit => {
                self.saved = Some(
                    self.form
                        .fields()
                        .iter()
                        .map(|f| f.value().to_owned())
                        .collect(),
                )
            }
            FormEvent::Ignored | FormEvent::Cancel => return false,
            FormEvent::Handled | FormEvent::Invalid => {}
        }
        true
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> bool {
        let event = self.form.key(key);
        self.update(event)
    }

    pub(crate) fn mouse(&mut self, event: MouseEvent) -> bool {
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && self.save.contains((event.column, event.row).into())
        {
            let result = self.form.submit();
            return self.update(result);
        }
        self.form.mouse(event)
    }

    pub(crate) fn render(&mut self, area: Rect, buf: &mut Buffer, focused: bool) {
        let styles = FormStyles::from_theme(theme());
        let mut area = area;
        area.x += area.width.saturating_sub(62) / 2;
        area.width = area.width.min(62);
        let heading = u16::from(area.height >= 15) * 2;
        if area.height >= 19 {
            area.y += 1;
            area.height -= 1;
        }
        if heading > 0 {
            Line::from(vec![
                Span::styled("  Public profile", styles.title),
                Span::styled("  /  Personal account", styles.muted),
            ])
            .render(area, buf);
        }
        let height = area.height.saturating_sub(heading + 1).min(11);
        let body = Rect::new(area.x, area.y + heading, area.width, height);
        self.form.render(body, buf, theme(), focused);
        self.save = Rect::default();
        if body.bottom() >= area.bottom() || area.width < 3 {
            return;
        }
        let compact = area.width < 37;
        let button = Button::new(
            if compact { "Save" } else { "Save profile" },
            ButtonChrome::Filled,
            ButtonTone::Primary,
            ButtonState::Normal,
        );
        self.save = Rect::new(
            area.x + 2,
            body.bottom() + u16::from(area.height >= 16),
            button.width().min(area.width - 2),
            1,
        );
        button.render(buf, self.save, theme());
        let saved = self.saved.as_ref().is_some_and(|values| {
            values
                .iter()
                .map(String::as_str)
                .eq(self.form.fields().iter().map(FormField::value))
        });
        let (message, style) = if saved {
            (
                if compact {
                    "✓ Saved"
                } else {
                    "✓ Saved in preview"
                },
                styles.success,
            )
        } else {
            (
                if compact {
                    "Unsaved"
                } else {
                    "Unsaved changes"
                },
                styles.muted,
            )
        };
        let x = self.save.right().saturating_add(2);
        if x < area.right() {
            buf.set_stringn(
                x,
                self.save.y,
                message,
                usize::from(area.right() - x),
                style,
            );
        }
    }
}
