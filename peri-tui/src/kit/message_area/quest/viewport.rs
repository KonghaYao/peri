//! Keep the filter row fixed and anchor browsing to a Quest, not a mutable
//! index in the original transcript.
use super::ScrollbarFields;
use super::view::{Action, Row};
use crate::kit::message_area::viewport_policy::{clamp_top, max_scroll};
use ratatui_kit::ratatui::text::Line;

pub(super) type Hits = Vec<Vec<(u16, u16, Action)>>;

pub(super) struct Visible {
    pub lines: Vec<Line<'static>>,
    pub hits: Hits,
    pub fields: ScrollbarFields,
}

#[derive(Default)]
pub(super) struct Position {
    pub offset: usize,
    pub reveal: bool,
    pub grab: Option<u16>,
    anchor: Option<(String, usize)>,
    browsing: bool,
}

impl Position {
    pub fn top() -> Self {
        Self {
            browsing: true,
            ..Self::default()
        }
    }

    pub fn jump(&mut self, offset: usize, max: usize, earlier: bool) {
        self.anchor = None;
        self.reveal = false;
        self.offset = offset.min(max);
        self.browsing = self.offset < max || earlier;
    }

    pub fn frame(&mut self, mut rows: Vec<Row>, height: u16) -> Visible {
        let pinned = rows.drain(..1).next().unwrap_or_default();
        let n = rows.len();
        let viewport = usize::from(height.saturating_sub(1));
        let max = max_scroll(n, viewport);
        let mut top = if self.browsing {
            self.anchor
                .as_ref()
                .and_then(|(id, within)| {
                    let start = rows.iter().position(|row| row.owner.as_ref() == Some(id))?;
                    let size = rows[start..]
                        .iter()
                        .take_while(|r| r.owner.as_ref() == Some(id))
                        .count();
                    Some(start + (*within).min(size.saturating_sub(1)))
                })
                .unwrap_or(self.offset)
        } else {
            max
        };
        if self.reveal && viewport > 0 {
            if let Some(index) = rows.iter().position(|r| r.cursor) {
                let pad = usize::from(viewport > 2);
                top = top
                    .min(index.saturating_sub(pad))
                    .max((index + 1 + pad).saturating_sub(viewport));
                self.browsing = true;
            }
            self.reveal = false;
        }
        self.offset = clamp_top(top, n, viewport);
        self.anchor = rows.get(self.offset).and_then(|row| {
            let id = row.owner.as_ref()?;
            let before = rows[..self.offset]
                .iter()
                .rev()
                .take_while(|r| r.owner.as_ref() == Some(id))
                .count();
            Some((id.clone(), before))
        });
        let (lines, hits) = std::iter::once(pinned)
            .chain(rows.into_iter().skip(self.offset))
            .take(usize::from(height))
            .map(|row| (row.line, row.hits))
            .unzip();
        Visible {
            lines,
            hits,
            fields: ScrollbarFields {
                content_length: n,
                follow_length: n,
                offset: self.offset,
                viewport_length: viewport,
            },
        }
    }
}
