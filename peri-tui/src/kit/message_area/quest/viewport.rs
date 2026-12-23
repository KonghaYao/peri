//! Keep the filter row fixed and anchor browsing to a Quest, not a mutable
//! index in the original transcript.
use super::ScrollbarFields;
use super::view::{Action, Row};
use crate::kit::message_area::viewport_policy::{clamp_top, max_scroll};
use peri_tui_components::scrollbar::SCROLL_LINES;
use ratatui_kit::ratatui::text::Line;
use std::sync::Arc;

pub(super) type Hits = Vec<Vec<(u16, u16, Action)>>;

pub(super) struct Visible {
    pub lines: Vec<Line<'static>>,
    pub hits: Hits,
    pub fields: ScrollbarFields,
}

#[derive(Default)]
pub(super) struct Position {
    pub offset: usize,
    pub grab: Option<u16>,
    anchor: Option<Anchor>,
    browsing: bool,
    following: Option<String>,
}

struct Anchor {
    id: String,
    // First actual reading row, excluding the pinned title.
    within: usize,
    pinned: bool,
    // The reading row is the blank separator immediately before this Quest.
    leading_gap: bool,
}

impl Anchor {
    fn resolve(&self, rows: &[Row], viewport: usize) -> Option<usize> {
        let first = rows
            .iter()
            .position(|r| r.owner.as_ref() == Some(&self.id))?;
        if self.leading_gap {
            if let Some(gap) = first.checked_sub(1)
                && rows[gap].owner.is_none()
            {
                return Some(gap);
            }
            return Some(first);
        }
        let reading = first + self.within;
        if rows.get(reading).and_then(|r| r.owner.as_ref()) != Some(&self.id) {
            // Folding can remove the reading row, leaving just a title and,
            // on narrow screens, a separate line of buttons. Show the title.
            return Some(first);
        }
        // A resize can add or remove the pinned slot. Keep the same first
        // reading row even when a taller window starts showing the title.
        let reserve = self.within > 0
            && (self.pinned
                || rows.get(reading + 1).and_then(|r| r.owner.as_ref()) == Some(&self.id))
            && can_pin(&rows[first], viewport);
        Some(reading - usize::from(reserve))
    }
}

fn can_pin(first: &Row, viewport: usize) -> bool {
    // Keep at least one wheel step of text visible below the title.
    viewport > usize::from(SCROLL_LINES)
        && first
            .hits
            .iter()
            .any(|(_, _, action)| matches!(action, Action::Fold(..)))
}

fn pin_and_anchor(rows: &mut [Row], top: usize, viewport: usize) -> Option<Anchor> {
    if rows.get(top)?.owner.is_none() {
        let next = rows[top..].iter().position(|row| row.owner.is_some())? + top;
        return Some(Anchor {
            id: rows[next].owner.clone()?,
            within: 0,
            pinned: false,
            leading_gap: true,
        });
    }
    let id = rows.get(top)?.owner.clone()?;
    let within = rows[..top]
        .iter()
        .rev()
        .take_while(|r| r.owner.as_ref() == Some(&id))
        .count();
    let first = top - within;
    // Let a lone final row push the title away instead of hiding it.
    let pinned = within > 0
        && rows.get(top + 1).and_then(|r| r.owner.as_ref()) == Some(&id)
        && can_pin(&rows[first], viewport);
    if pinned {
        // Overlay one already scrolled row, keeping both text and hit ranges
        // together. The content extent, bottom and scrollbar stay unchanged.
        rows.swap(first, top);
    }
    Some(Anchor {
        id,
        within: within + usize::from(pinned),
        pinned,
        leading_gap: false,
    })
}

/// Frame the pinned toolbar and task rows, keeping one blank header row below
/// the tabs whenever the viewport has room for a task row as well.
#[cfg(test)]
pub(super) fn frame_with_header_gap(
    position: &mut Position,
    rows: Vec<Row>,
    height: u16,
) -> Visible {
    frame_with_header_gap_and_footer(position, rows, height, false)
}

/// Render the task list above a footer row (the Quest loading status line).
/// The footer shares the viewport budget, so even a one-row body keeps its
/// toolbar instead of dropping filter and fold controls.
pub(super) fn frame_with_header_gap_and_footer(
    position: &mut Position,
    rows: Vec<Row>,
    height: u16,
    footer: bool,
) -> Visible {
    let gap = height > 2;
    let mut visible = position.frame_inner(rows, height - u16::from(gap), footer);
    if gap {
        visible.lines.insert(1, Line::default());
        visible.hits.insert(1, Vec::new());
    }
    visible
}

impl Position {
    pub fn top() -> Self {
        Self {
            browsing: true,
            ..Self::default()
        }
    }

    pub fn at_title(id: &str) -> Self {
        Self {
            anchor: Some(Anchor {
                id: id.to_owned(),
                within: 0,
                pinned: false,
                leading_gap: false,
            }),
            ..Self::top()
        }
    }

    pub fn jump(&mut self, offset: usize, max: usize, earlier: bool) {
        self.stop_following();
        self.anchor = None;
        self.offset = offset.min(max);
        self.browsing = self.offset < max || earlier;
    }

    pub fn follow_quest(&mut self, id: &str) {
        self.following = Some(id.to_owned());
        self.browsing = true;
    }

    pub fn stop_following(&mut self) {
        self.following = None;
    }

    fn follow_top(&mut self, rows: &[Row], top: usize, viewport: usize) -> usize {
        let Some(id) = &self.following else {
            return top;
        };
        let Some(last) = rows.iter().rposition(|r| r.owner.as_ref() == Some(id)) else {
            self.stop_following();
            return top;
        };
        // A folded Quest ends in the title or its separate controls line.
        if rows[last].hits.iter().any(|(_, _, action)| {
            matches!(
                action,
                Action::Fold(..) | Action::Star(_) | Action::Archive(_)
            )
        }) {
            self.stop_following();
            return top;
        }
        // A later Quest can keep growing independently. Only scroll when
        // our own tail leaves the current window.
        if viewport > 0 && !(top..top.saturating_add(viewport)).contains(&last) {
            (last + 1).saturating_sub(viewport)
        } else {
            top
        }
    }

    #[cfg(test)]
    pub fn frame(&mut self, rows: Vec<Row>, height: u16) -> Visible {
        self.frame_inner(rows, height, false)
    }

    fn frame_inner(&mut self, rows: Vec<Row>, height: u16, footer: bool) -> Visible {
        let mut rows = rows.into_iter();
        // The first row is the pinned toolbar when `draw_grid` emits one.
        // Keep it as long as there is a height slot: normally a 1-row body
        // borrows that slot for the last content row, but a footer row means
        // dropping it would hide the only controls without revealing content.
        let toolbar = rows
            .next()
            .filter(|_| height > 1 || footer || rows.as_slice().is_empty());
        let n = rows.len();
        let viewport = usize::from(height).saturating_sub(usize::from(toolbar.is_some()));
        let max = max_scroll(n, viewport);
        let mut top = if self.browsing {
            self.anchor
                .as_ref()
                .and_then(|anchor| anchor.resolve(rows.as_slice(), viewport))
                .unwrap_or(self.offset)
        } else {
            max
        };
        top = self.follow_top(rows.as_slice(), top, viewport);
        self.offset = clamp_top(top, n, viewport);
        self.anchor = pin_and_anchor(rows.as_mut_slice(), self.offset, viewport);
        let (lines, hits) = toolbar
            .into_iter()
            .chain(rows.skip(self.offset))
            .take(usize::from(height))
            .map(|row| (Arc::unwrap_or_clone(row.line), row.hits))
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

#[cfg(test)]
#[path = "viewport_test.rs"]
mod tests;
