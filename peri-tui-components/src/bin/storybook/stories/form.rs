//! A local focus preview. Values are display fixtures and never come from a profile.
use peri_tui_components::form::FormStyles;
use peri_tui_components::text::truncate_to_width;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use super::{StoryState, Variant, rect_contains, theme};

pub(super) const VARIANTS: &[Variant] = &[
    Variant {
        key: "profile",
        note: "Click a field to preview focus. Values are read-only.",
        initial: || {
            StoryState::Form(Preview {
                focus: 0,
                narrow: false,
            })
        },
    },
    Variant {
        key: "masked",
        note: "The caret sits inside a masked value. No credentials are read.",
        initial: || {
            StoryState::Form(Preview {
                focus: 2,
                narrow: false,
            })
        },
    },
    Variant {
        key: "narrow",
        note: "A 26-column form keeps the caret and clips long values.",
        initial: || {
            StoryState::Form(Preview {
                focus: 1,
                narrow: true,
            })
        },
    },
];

const FIELDS: [(&str, &str, usize); 4] = [
    ("Profile", "本地开发", 2),
    ("Base URL", "https://gateway.example.com/team/dev/v1", 27),
    ("API key", "••••••••••••••••••••••••", 15),
    ("Model", "local-coder", 11),
];

pub(crate) struct Preview {
    focus: usize,
    narrow: bool,
}

impl Preview {
    fn fields(&self, area: Rect) -> Rect {
        let width = if self.narrow { 26 } else { 62 };
        Rect::new(
            area.x,
            area.y,
            area.width.min(width),
            area.height.min(FIELDS.len() as u16),
        )
    }

    pub(super) fn render(&self, area: Rect, buf: &mut Buffer) {
        let styles = FormStyles::from_theme(theme());
        let fields = self.fields(area);
        for (index, row) in fields.rows().enumerate() {
            let (name, value, cursor) = FIELDS[index];
            let focused = self.focus == index;
            let mut spans = Vec::from(styles.field_prefix(format!("{name:<10}"), focused));
            let width = usize::from(row.width).saturating_sub(spans.iter().map(Span::width).sum());
            if focused {
                spans.extend(styles.editable_value(value, cursor, width));
            } else {
                spans.push(Span::styled(truncate_to_width(value, width), styles.text));
            }
            Line::from(spans).render(row, buf);
        }
        if fields.bottom() + 1 < area.bottom() {
            styles.hints([("Click", "move focus".into())]).render(
                Rect::new(fields.x, fields.bottom() + 1, fields.width, 1),
                buf,
            );
        }
    }

    pub(super) fn click(&mut self, mouse: &MouseEvent, area: Rect) -> bool {
        let fields = self.fields(area);
        if mouse.kind != MouseEventKind::Down(MouseButton::Left)
            || !rect_contains(fields, mouse.column, mouse.row)
        {
            return false;
        }
        self.focus = usize::from(mouse.row - fields.y);
        true
    }
}
