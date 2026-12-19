//! Answer-level views. Preserve supplied values, including units and precision.
//! A direction is not a verdict: more throughput and more latency mean different things.
use peri_theme::theme::ThemeDefinition;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use serde_json::{Map, Value};
use unicode_width::UnicodeWidthStr;

use super::{GenUiRender, muted_error, plain, sanitize};

fn field(text: &str) -> String {
    sanitize(text).replace('\n', " ")
}

pub(super) fn changes(
    props: &Map<String, Value>,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if items.len() > 64 {
        return muted_error("changes supports at most 64 rows", width, theme);
    }
    let mut records = Vec::with_capacity(items.len());
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut bytes = title.len();
    let (mut labels, mut values, mut results) = (0, 0, 0);
    for (idx, item) in items.iter().enumerate() {
        let [label, before, after] = ["label", "before", "after"]
            .map(|key| field(item.get(key).and_then(Value::as_str).unwrap_or_default()));
        if [&label, &before, &after]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            // A trailing object may still be arriving. Do not emit a false transition.
            if partial && idx + 1 == items.len() {
                break;
            }
            return muted_error("changes needs a label, before and after", width, theme);
        }
        bytes = bytes.saturating_add(label.len() + before.len() + after.len());
        labels = labels.max(label.width());
        values = values.max(before.width());
        results = results.max(after.width());
        records.push((label, before, after));
    }
    if bytes > 16_384 {
        return muted_error("changes contents exceed rendering limit", width, theme);
    }
    if records.is_empty() && !partial {
        return muted_error("changes needs at least one row", width, theme);
    }
    let body = Style::default().fg(theme.component.markdown.text);
    let accent = Style::default().fg(theme.semantic.accent);
    let strong = body.add_modifier(Modifier::BOLD);
    let previous = Style::default().fg(theme.semantic.text.secondary);
    let mut output = GenUiRender::default();
    if !title.is_empty() {
        output.append(plain(title, width, accent.add_modifier(Modifier::BOLD)));
    }
    // Switch the entire group together to keep the transition arrows aligned.
    let one_line = labels + 2 + values + 3 + results <= width;
    for (label, before, after) in records {
        let mut spans = Vec::new();
        if one_line {
            let pad = labels - label.width() + 2 + values - before.width();
            spans.push(Span::styled(label, body));
            spans.push(Span::raw(" ".repeat(pad)));
        } else {
            output.append(plain(&label, width, strong));
        }
        if before.width() + 3 + after.width() <= width {
            spans.push(Span::styled(before, previous));
            spans.push(Span::styled(" → ", accent));
            spans.push(Span::styled(after, strong));
            output.lines.push(Line::from(spans));
        } else {
            output.append(plain(&before, width, previous));
            output.append(plain(&format!("→ {after}"), width, strong));
        }
    }
    output
}

pub(super) fn callout(
    title: &str,
    body: &str,
    tone: &str,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    let title = field(title);
    let body = sanitize(body);
    if title.trim().is_empty() || body.trim().is_empty() {
        return if partial {
            GenUiRender::default()
        } else {
            muted_error("callout needs a title and body", width, theme)
        };
    }
    if title.len() + body.len() > 4096 {
        return muted_error("callout contents exceed rendering limit", width, theme);
    }
    let warning = tone == "warning";
    let accent = Style::default().fg(if warning {
        theme.semantic.status.warning
    } else {
        theme.semantic.accent
    });
    let gutter = if width >= 6 { 2 } else { 0 };
    let mut output = plain(&title, width - gutter, accent.add_modifier(Modifier::BOLD));
    output.append(plain(
        &body,
        width - gutter,
        Style::default().fg(theme.component.markdown.text),
    ));
    if gutter > 0 {
        for (i, line) in output.lines.iter_mut().enumerate() {
            let marker = if warning && i == 0 { "! " } else { "│ " };
            line.spans.insert(0, Span::styled(marker, accent));
        }
    }
    // Keep the caveat separate from nearby metrics and actions. The parent
    // coalesces adjacent blank rows and trims the edges of the result.
    output.lines.insert(0, Line::default());
    output.lines.push(Line::default());
    output
}

#[cfg(test)]
#[path = "answer_test.rs"]
mod tests;
