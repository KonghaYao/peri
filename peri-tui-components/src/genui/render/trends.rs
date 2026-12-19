//! Aligned small multiples. Independent Sparklines would exaggerate a quiet
//! series and make equal samples look different across rows.
use peri_theme::theme::ThemeDefinition;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Widget,
};
use serde_json::{Map, Value};
use tui_chart::Sparkline;
use unicode_width::UnicodeWidthStr;

use super::{GenUiRender, muted_error, plain, sanitize, theme_for};

pub(super) fn render(
    props: &Map<String, Value>,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    let invalid = |why| {
        if partial {
            GenUiRender::default()
        } else {
            muted_error(why, width, theme)
        }
    };
    let items = props
        .get("series")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if items.len() > 8 || title.len() > 2048 {
        return muted_error("trends exceeds rendering limit", width, theme);
    }
    if items.len() < 2 {
        return invalid("trends needs two or more series");
    }
    let mut rows = Vec::new();
    let mut labels = 0;
    let mut last_width = 0;
    let mut samples = 0;
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    for item in items {
        let Some(label) = item
            .get("label")
            .and_then(Value::as_str)
            .filter(|s| s.len() <= 256 && !s.trim().is_empty())
        else {
            return invalid("trends needs a short label for each series");
        };
        let label = sanitize(label).replace('\n', " ");
        let Some(values) = item
            .get("values")
            .and_then(Value::as_array)
            .filter(|v| (2..=128).contains(&v.len()))
        else {
            return invalid("trends needs 2 to 128 samples per series");
        };
        if samples != 0 && samples != values.len() {
            return invalid("trends needs equal sample counts");
        }
        samples = values.len();
        let mut numbers = Vec::with_capacity(samples);
        for raw in values {
            let Some(n) = raw.as_f64().filter(|n| n.is_finite()) else {
                return invalid("trends needs numeric samples");
            };
            low = low.min(n);
            high = high.max(n);
            numbers.push(n);
        }
        let last = values[samples - 1].to_string();
        last_width = last_width.max(last.len());
        labels = labels.max(label.width());
        rows.push((label, numbers, last));
    }
    if !(high - low).is_finite() {
        return invalid("trends range exceeds rendering limit");
    }
    let mut out = GenUiRender::default();
    let body = Style::default().fg(theme.component.markdown.text);
    let accent = Style::default().fg(theme.semantic.accent);
    if !title.is_empty() {
        out.append(plain(title, width, accent.add_modifier(Modifier::BOLD)));
    }
    // Render each whole series once. Group by time slice only after scaling,
    // keeping the same columns together even when a pane is very narrow.
    let area = Rect::new(0, 0, samples as u16, 1);
    let rows: Vec<_> = rows
        .into_iter()
        .map(|(label, data, last)| {
            let mut buf = Buffer::empty(area);
            Sparkline::new(data)
                .min(low)
                .max(high)
                .theme(theme_for(theme))
                .render(area, &mut buf);
            (label, buf, last)
        })
        .collect();
    let room = width.saturating_sub(labels + last_width + 4);
    let compact = room < samples.min(4);
    let chunk = if compact { width.max(1) } else { room };
    for start in (0..samples).step_by(chunk) {
        let end = (start + chunk).min(samples);
        if start > 0 {
            out.lines.push(Line::default());
        }
        for (label, buf, last) in &rows {
            let glyphs: String = buf.content[start..end].iter().map(|c| c.symbol()).collect();
            if compact {
                out.append(plain(label, width, body));
                out.lines.push(Line::styled(glyphs, accent));
                if end == samples {
                    out.append(plain(last, width, body.add_modifier(Modifier::BOLD)));
                }
            } else {
                let mut line = Line::from(vec![
                    Span::styled(label.clone(), body),
                    Span::raw(" ".repeat(labels + 2 - label.width())),
                    Span::styled(glyphs, accent),
                ]);
                if end == samples {
                    line.spans.push(Span::styled(
                        format!("  {last:>last_width$}"),
                        body.add_modifier(Modifier::BOLD),
                    ));
                }
                out.lines.push(line);
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "trends_test.rs"]
mod tests;
