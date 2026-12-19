//! Keep a comparison on one shared grid when every cell fits. In a split pane,
//! preserve the field names and values together, one record at a time.
use peri_theme::{bridge::ThemeDefinitionExt, theme::ThemeDefinition};
use pulldown_cmark_012::Alignment;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use ratatui_kit::{ComponentTheme, components::TableTheme};
use serde_json::{Map, Value};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{GenUiRender, display_value, field_row, muted_error, plain};
use crate::markdown::{TableData, table_data_to_lines};

const MAX_BYTES: usize = 16_384;
const MAX_LINES: usize = 4096;
const MAX_CELLS: usize = 262_144;
const MAX_EXPANDED_BYTES: usize = 262_144;

// The shared grid paints one char at a time. If char widths differ from
// grapheme widths, it would overwrite combining marks or clip joined emoji.
fn grid_safe(text: &str, width: usize) -> bool {
    text.chars().try_fold(0usize, |sum, c| {
        c.width().filter(|n| *n > 0).map(|n| sum + n)
    }) == Some(width)
}

pub(super) fn render(
    props: &Map<String, Value>,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    let (Some(columns), Some(rows)) = (
        props.get("columns").and_then(Value::as_array),
        props.get("rows").and_then(Value::as_array),
    ) else {
        return if partial {
            GenUiRender::default()
        } else {
            muted_error("table needs columns and rows", width, theme)
        };
    };
    if partial && columns.is_empty() {
        return GenUiRender::default();
    }
    if columns.is_empty() || columns.len() > 32 || rows.len() > 256 {
        return muted_error("table dimensions exceed rendering limit", width, theme);
    }
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut bytes = title.len();
    let mut widths = vec![1; columns.len()];
    let mut grid = true;
    let mut cells = |row: &[Value]| {
        row.iter()
            .enumerate()
            .map(|(index, value)| {
                let cell = display_value(value);
                bytes = bytes.saturating_add(cell.len());
                let width = cell.width();
                widths[index] = widths[index].max(width);
                grid &= grid_safe(&cell, width);
                cell
            })
            .collect::<Vec<_>>()
    };
    let headers = cells(columns);
    let mut records = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let Some(row) = row.as_array().filter(|r| r.len() <= columns.len()) else {
            return muted_error("table row exceeds the column count", width, theme);
        };
        // Do not replace the whole comparison with an error as a row arrives.
        // A completed ragged table keeps the original empty-cell convention.
        if partial && index + 1 == rows.len() && row.len() < columns.len() {
            break;
        }
        let mut record = cells(row);
        record.resize_with(columns.len(), String::new);
        records.push(record);
    }
    if bytes > MAX_BYTES {
        return muted_error("table contents exceed rendering limit", width, theme);
    }

    let mut output = GenUiRender::default();
    if !title.is_empty() {
        output.append(plain(
            title,
            width,
            Style::default()
                .fg(theme.semantic.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    // A framed table has two pads and one separator per column plus its left edge.
    let grid_width = widths.iter().sum::<usize>() + 3 * columns.len() + 1;
    let body = Style::default().fg(theme.component.markdown.text);
    let line_limit = MAX_LINES.min(MAX_CELLS / width.max(1));
    if grid && grid_width <= width {
        // Every cell fits on a single line. Include the header and the separators.
        if output.lines.len() + records.len() * 2 + 4 > line_limit {
            return muted_error("table buffer exceeds rendering limit", width, theme);
        }
        let rows = &rows[..records.len()];
        let spans = |row: Vec<String>| row.into_iter().map(|s| vec![Span::raw(s)]).collect();
        let data = TableData {
            headers: spans(headers),
            rows: records.into_iter().map(spans).collect(),
            alignments: (0..columns.len())
                .map(|i| {
                    if !rows.is_empty() && rows.iter().all(|row| row[i].is_number()) {
                        Alignment::Right
                    } else {
                        Alignment::Left
                    }
                })
                .collect(),
            col_widths: widths,
        };
        let mut table_theme = TableTheme::from_palette(&theme.to_palette());
        table_theme.row_style = body;
        output
            .lines
            .extend(table_data_to_lines(&data, &table_theme, width));
    } else {
        // Repeating a long header for each record can expand even a small source.
        let repeated = headers
            .iter()
            .map(String::len)
            .sum::<usize>()
            .saturating_mul(records.len().saturating_sub(1));
        if bytes.saturating_add(repeated) > MAX_EXPANDED_BYTES {
            return muted_error("table buffer exceeds rendering limit", width, theme);
        }
        return render_records(output, &headers, &records, width, theme, line_limit);
    }
    output
}

fn render_records(
    mut output: GenUiRender,
    headers: &[String],
    records: &[Vec<String>],
    width: usize,
    theme: &ThemeDefinition,
    line_limit: usize,
) -> GenUiRender {
    let body = Style::default().fg(theme.component.markdown.text);
    if records.is_empty() {
        output.append(plain(&headers.join(" · "), width, body));
        if output.lines.len() > line_limit {
            return muted_error("table buffer exceeds rendering limit", width, theme);
        }
    }
    for (index, record) in records.iter().enumerate() {
        if index > 0 && headers.len() > 1 {
            output.lines.push(Line::default());
        }
        for (i, (header, value)) in headers.iter().zip(record).enumerate() {
            let style = if i == 0 {
                body.add_modifier(Modifier::BOLD)
            } else {
                body
            };
            let fallback;
            let key = if header.is_empty() {
                fallback = format!("#{}", i + 1);
                &fallback
            } else {
                header
            };
            output.append(field_row(key, value, width, style, theme));
            if output.lines.len() > line_limit {
                return muted_error("table buffer exceeds rendering limit", width, theme);
            }
        }
    }
    output
}

#[cfg(test)]
#[path = "table_test.rs"]
mod tests;
