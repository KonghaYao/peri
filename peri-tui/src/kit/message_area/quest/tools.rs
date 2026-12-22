//! One session-wide summary above the Quest list. Read the same cards as
//! Chat, including tools hidden inside a collapsed progress group.
use crate::i18n::{tr, tr_args};
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::tool_display::format_tool_name;
use crate::kit::tui_render_unit::TuiRenderUnit;
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::markdown::sanitize_for_terminal;
use peri_tui_components::text::truncate_to_width;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::{Line, Span};
use std::cmp::Reverse;
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;

const LIMIT: usize = 20;

#[derive(Default)]
struct Recent<'a> {
    ids: HashSet<&'a str>,
    names: Vec<&'a str>,
}

impl<'a> Recent<'a> {
    fn collect(&mut self, units: impl DoubleEndedIterator<Item = &'a TuiRenderUnit>) {
        for unit in units.rev() {
            if self.names.len() == LIMIT {
                break;
            }
            match unit {
                // History and the live tail can overlap. Keep the newest
                // representation of a call, even while it's still running.
                TuiRenderUnit::TuiToolCard(card)
                    if card.tool_id.is_empty() || self.ids.insert(&card.tool_id) =>
                {
                    self.names.push(&card.tool_name);
                }
                TuiRenderUnit::TuiCollapsedGroup(group) => self.collect(group.view_models.iter()),
                _ => {}
            }
        }
    }

    fn counts(&self) -> Vec<(String, usize)> {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for name in &self.names {
            let label = format_tool_name(name);
            let label = sanitize_for_terminal(&label).replace(['\n', '\t'], " ");
            let label = if label.trim().is_empty() {
                tr("render-interaction-tool-unknown")
            } else {
                label
            };
            if let Some((_, count)) = counts.iter_mut().find(|(key, _)| *key == label) {
                *count += 1;
            } else {
                counts.push((label, 1));
            }
        }
        // Stable ties preserve the most recently used tool first.
        counts.sort_by_key(|(_, count)| Reverse(*count));
        counts
    }
}

pub(super) fn summary(
    snapshot: &ViewModelsSnapshot,
    width: usize,
    theme: &ThemeDefinition,
) -> Option<Line<'static>> {
    let mut recent = Recent::default();
    recent.collect(snapshot.items.iter());
    let total = recent.names.len();
    if total == 0 {
        return None;
    }
    let title = tr_args("quest-tools", &[("count".into(), total.to_string().into())]);
    let muted = Style::new().fg(theme.semantic.text.muted);
    let mut line = Line::from(Span::styled(format!(" {title}"), muted));
    if line.width() > width {
        return None;
    }
    let other = tr("quest-tools-other");
    let mut left = total;
    for (name, count) in recent.counts() {
        let rest = left - count;
        let reserve = if rest > 0 {
            format!("  {other} ×{rest}").width()
        } else {
            0
        };
        let room = width - line.width();
        let suffix = format!(" ×{count}");
        let label_width = room.saturating_sub(2 + suffix.width() + reserve);
        if label_width == 0 || (name.width() > label_width && (label_width < 4 || left != total)) {
            let tail = format!("  {other} ×{left}");
            if tail.width() <= room {
                line.push_span(Span::styled(tail, muted));
            }
            break;
        }
        let label = truncate_to_width(&name, label_width);
        line.push_span(Span::styled(
            format!("  {label}"),
            Style::new().fg(theme.semantic.text.primary),
        ));
        line.push_span(Span::styled(suffix, muted));
        left = rest;
    }
    Some(line)
}

#[cfg(test)]
#[path = "tools_test.rs"]
mod tests;
