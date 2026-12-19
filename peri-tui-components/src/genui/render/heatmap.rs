//! One scale for all rows and column groups. A glyph and the exact number stay
//! together so differences survive both monochrome terminals and resize.
use peri_theme::theme::ThemeDefinition;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use serde_json::{Map, Value};
use unicode_width::UnicodeWidthStr;

use super::{GenUiRender, field_row, muted_error, plain, sanitize};

struct Row {
    label: String,
    cells: Vec<(f64, String)>,
}

fn label(value: &Value) -> Option<String> {
    let raw = value.as_str().filter(|s| s.len() <= 256)?;
    let text = sanitize(raw).replace('\n', " ").trim().to_owned();
    (text.width() > 0).then_some(text)
}

fn shade(value: f64, peak: f64) -> &'static str {
    if value == 0.0 {
        return "·";
    }
    match value / peak {
        r if r <= 0.25 => "░",
        r if r <= 0.50 => "▒",
        r if r <= 0.75 => "▓",
        _ => "█",
    }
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
    let invalid = |message| {
        if partial {
            GenUiRender::default()
        } else {
            muted_error(message, width, theme)
        }
    };
    let (Some(columns), Some(rows)) = (
        props.get("columns").and_then(Value::as_array),
        props.get("rows").and_then(Value::as_array),
    ) else {
        return invalid("heatmap needs columns and rows");
    };
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if columns.len() > 24 || rows.len() > 32 || title.len() > 2048 {
        return muted_error("heatmap exceeds rendering limit", width, theme);
    }
    if columns.is_empty() || rows.is_empty() {
        return invalid("heatmap needs at least one row and column");
    }
    let Some(columns) = columns.iter().map(label).collect::<Option<Vec<_>>>() else {
        return invalid("heatmap needs nonempty column labels up to 256 bytes");
    };
    let mut cell = columns.iter().map(|s| s.width()).max().unwrap_or_default();
    let mut peak = 0.0_f64;
    let mut gutter = 0;
    let mut records = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        let name = row.get("label").and_then(label);
        let values = row.get("values").and_then(Value::as_array);
        if partial
            && i + 1 == rows.len()
            && (name.is_none() || values.is_none_or(|v| v.len() < columns.len()))
        {
            break;
        }
        let Some(label) = name else {
            return invalid("heatmap needs nonempty row labels up to 256 bytes");
        };
        let Some(values) = values.filter(|v| v.len() == columns.len()) else {
            return invalid("heatmap needs one value per column");
        };
        gutter = gutter.max(label.width());
        let mut cells = Vec::with_capacity(values.len());
        for raw in values {
            let Some(value) = raw.as_f64().filter(|v| v.is_finite() && *v >= 0.0) else {
                return invalid("heatmap values must be non-negative numbers");
            };
            let text = raw.to_string();
            cell = cell.max(2 + text.len());
            peak = peak.max(value);
            cells.push((value, text));
        }
        records.push(Row { label, cells });
    }
    if records.is_empty() {
        return GenUiRender::default();
    }
    let body = Style::default().fg(theme.component.markdown.text);
    let accent = Style::default().fg(theme.semantic.accent);
    let muted = Style::default().fg(theme.semantic.text.muted);
    let mut output = GenUiRender::default();
    if !title.is_empty() {
        output.append(plain(title, width, accent.add_modifier(Modifier::BOLD)));
    }
    let group = width.saturating_sub(gutter) / (cell + 2);
    if group == 0 {
        for row in records {
            output.append(plain(&row.label, width, body.add_modifier(Modifier::BOLD)));
            for (column, (value, text)) in columns.iter().zip(row.cells) {
                let value = format!("{} {text}", shade(value, peak));
                output.append(field_row(column, &value, width, body, theme));
                if output.lines.len() > 4096 {
                    return muted_error("heatmap exceeds rendering limit", width, theme);
                }
            }
        }
        return output;
    }

    for (index, headers) in columns.chunks(group).enumerate() {
        if index > 0 {
            output.lines.push(Line::default());
        }
        let mut header = " ".repeat(gutter);
        for name in headers {
            header.push_str(&" ".repeat(cell + 2 - name.width()));
            header.push_str(name);
        }
        output.lines.push(Line::from(Span::styled(header, muted)));
        let start = index * group;
        for row in &records {
            let mut spans = vec![
                Span::styled(row.label.clone(), body),
                Span::raw(" ".repeat(gutter - row.label.width())),
            ];
            for (value, text) in &row.cells[start..start + headers.len()] {
                spans.push(Span::raw("  "));
                spans.push(Span::styled(
                    shade(*value, peak),
                    if *value == 0.0 { muted } else { accent },
                ));
                spans.push(Span::styled(
                    format!("{text:>size$}", size = cell - 1),
                    body,
                ));
            }
            output.lines.push(Line::from(spans));
        }
    }
    output
}

#[cfg(test)]
#[path = "heatmap_test.rs"]
mod tests;
