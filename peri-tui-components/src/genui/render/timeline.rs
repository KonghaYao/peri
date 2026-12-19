//! One linear axis for intervals with the same origin and unit. A dedicated
//! one-row layout keeps both endpoints visible and measures labels in terminal
//! cells. The gallery Gantt truncates labels by character count and paints both
//! boundary cells, so adjacent stages can look as if they overlap.
use peri_theme::theme::ThemeDefinition;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use serde_json::{Map, Value};
use unicode_width::UnicodeWidthStr;

use super::{GenUiRender, MAX_CHART_LABEL_BYTES, muted_error, plain, sanitize};

struct Interval {
    label: String,
    range: String,
    start: f64,
    end: f64,
}

pub(super) fn render(
    props: &Map<String, Value>,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    if width == 0 {
        return GenUiRender::default();
    }
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if items.len() > 64 {
        return muted_error("timeline supports at most 64 intervals", width, theme);
    }
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut bytes = title.len();
    let mut intervals = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let (Some(label), Some(start), Some(end)) = (
            item.get("label").and_then(Value::as_str),
            item.get("start").and_then(Value::as_f64),
            item.get("end").and_then(Value::as_f64),
        ) else {
            if partial && idx + 1 == items.len() {
                break;
            }
            return muted_error(
                "timeline needs a label and numeric start and end",
                width,
                theme,
            );
        };
        bytes = bytes.saturating_add(label.len());
        if bytes > MAX_CHART_LABEL_BYTES {
            return muted_error("timeline labels exceed rendering limit", width, theme);
        }
        let label = sanitize(label).replace('\n', " ");
        if label.trim().is_empty() || !start.is_finite() || !end.is_finite() || start >= end {
            return muted_error("timeline needs a label and start < end", width, theme);
        }
        intervals.push(Interval {
            label,
            range: format!("{}–{}", item["start"], item["end"]),
            start,
            end,
        });
    }
    if intervals.is_empty() {
        return if partial {
            GenUiRender::default()
        } else {
            muted_error("timeline needs at least one interval", width, theme)
        };
    }

    let body = Style::default().fg(theme.component.markdown.text);
    let muted = Style::default().fg(theme.semantic.text.muted);
    let accent = Style::default()
        .fg(theme.semantic.accent)
        .add_modifier(Modifier::BOLD);
    let mut output = GenUiRender::default();
    if !title.is_empty() {
        output.append(plain(title, width, accent));
    }
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    let mut labels = 0;
    let mut ranges = 0;
    for item in &intervals {
        lo = lo.min(item.start);
        hi = hi.max(item.end);
        labels = labels.max(item.label.width());
        ranges = ranges.max(item.range.width());
    }
    let first = lo.to_string();
    let last = hi.to_string();
    let axis_min = (first.width() + last.width() + 2).max(10);
    // Reflow all lanes together. Long labels must not shift the scale of one
    // interval relative to the others. Exact text survives even without a plot.
    let inline_width = width.saturating_sub(labels + ranges + 4);
    let inline = inline_width >= axis_min;
    let cells = if inline { inline_width } else { width }.min(64);
    let chart = cells >= axis_min && (hi - lo).is_finite();
    if chart {
        let left = if inline { labels + 2 } else { 0 };
        let gap = cells - first.width() - last.width();
        output.lines.push(Line::styled(
            format!("{}{first}{}{last}", " ".repeat(left), " ".repeat(gap)),
            muted,
        ));
    }
    let col = |t: f64| (((t - lo) / (hi - lo)) * cells as f64).round() as usize;
    for item in intervals {
        let mut spans = Vec::new();
        if chart && inline {
            let pad = labels + 2 - item.label.width();
            spans.push(Span::styled(item.label, body));
            spans.push(Span::raw(" ".repeat(pad)));
        } else if item.label.width() + 2 + item.range.width() <= width {
            let pad = width
                .min(labels + 2)
                .saturating_sub(item.label.width())
                .min(width - item.label.width() - item.range.width());
            output.lines.push(Line::from(vec![
                Span::styled(item.label, body),
                Span::raw(" ".repeat(pad)),
                Span::styled(item.range.clone(), body.add_modifier(Modifier::BOLD)),
            ]));
        } else {
            output.append(plain(&item.label, width, body));
            output.append(plain(&item.range, width, body.add_modifier(Modifier::BOLD)));
        }
        if !chart {
            continue;
        }
        // Quantize shared boundaries once using half-open intervals. A narrow
        // stroke marks a sub-cell span without implying a full cell of work.
        let left = col(item.start);
        let length = col(item.end).min(cells).saturating_sub(left);
        let start = left.min(cells - 1);
        spans.push(Span::styled("·".repeat(start), muted));
        spans.push(Span::styled(
            if length == 0 {
                "│".to_owned()
            } else {
                "━".repeat(length)
            },
            accent,
        ));
        spans.push(Span::styled(
            "·".repeat(cells - start - length.max(1)),
            muted,
        ));
        if inline {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(item.range, body));
        }
        output.lines.push(Line::from(spans));
    }
    output
}

#[cfg(test)]
#[path = "timeline_test.rs"]
mod tests;
