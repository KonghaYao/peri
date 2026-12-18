//! Frame the real editor like a follow-up in the chat workbench.
//! Only the returned rectangle is editable. Decorative lines never move the caret.

use peri_tui_components::text::truncate_to_width;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Widget};

use crate::stories::{muted_style, normal_style, theme};

pub(crate) fn draw(buf: &mut Buffer, area: Rect, focused: bool, text: &str) -> Rect {
    let sem = theme().semantic;
    let input = &theme().component.input;
    let active = if focused { sem.accent } else { input.border };
    let status = u16::from(area.height >= 7);
    let height = area.height.saturating_sub(status).min(9);
    let draft = Rect::new(area.x, area.bottom() - status - height, area.width, height);
    let above = Rect::new(area.x, area.y, area.width, draft.y - area.y);
    if above.height >= 5 && above.width >= 30 {
        transcript(buf, above);
    }
    let shell = Block::new()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::new().fg(active))
        .title(if focused { " Editing " } else { " Draft " });
    let inner = shell.inner(draft);
    shell.render(draft, buf);
    buf.set_style(inner, Style::new().bg(sem.surface.raised));
    buf.set_string(
        inner.x,
        inner.y,
        " ❯",
        Style::new().fg(active).add_modifier(Modifier::BOLD),
    );
    if status != 0 {
        let count = text.chars().count();
        let state = if focused { "Editing" } else { "Click to edit" };
        let hint = if area.width >= 45 {
            format!(" {state}  ·  {count} chars  ·  Enter for newline")
        } else {
            format!(" {state}")
        };
        buf.set_stringn(
            area.x,
            draft.bottom(),
            hint,
            usize::from(area.width),
            muted_style(),
        );
    }
    Rect::new(
        inner.x + 3,
        inner.y,
        inner.width.saturating_sub(4),
        inner.height,
    )
}

fn transcript(buf: &mut Buffer, area: Rect) {
    let sem = theme().semantic;
    let width = usize::from(area.width);
    let rows = if area.height >= 9 { 8 } else { 5 };
    let top = area.bottom() - rows;
    let row = |n| Rect::new(area.x, top + n, area.width, 1);
    let prompt = if width >= 46 {
        "Why does the session title break on 中文?"
    } else {
        "Check the title width."
    };
    buf.set_style(row(0), Style::new().bg(sem.surface.user));
    Line::from(vec![
        Span::styled(" ❯ ", Style::new().fg(sem.accents.user)),
        Span::styled(prompt, normal_style()),
    ])
    .render(row(0), buf);
    if rows == 8 {
        Line::from(vec![
            Span::styled(" ✓ ", Style::new().fg(sem.status.success)),
            Span::styled("Read  ", normal_style().add_modifier(Modifier::BOLD)),
            Span::styled("src/title.rs", Style::new().fg(sem.syntax.path)),
        ])
        .render(row(2), buf);
        Line::styled("   └  lines 24–29", muted_style()).render(row(3), buf);
    }
    let answer = if width >= 50 {
        [
            "The title is sliced by byte offset.",
            "Measure display columns before truncating.",
        ]
    } else {
        ["The title uses byte offsets.", "Use display columns."]
    };
    for (i, text) in answer.into_iter().enumerate() {
        Line::from(vec![
            Span::styled(
                if i == 0 { " ● " } else { "   " },
                Style::new().fg(sem.accents.assistant),
            ),
            Span::styled(truncate_to_width(text, width - 3), normal_style()),
        ])
        .render(row(rows - 3 + i as u16), buf);
    }
}
