use peri_genui::EvalContext;
use peri_theme::theme::ThemeDefinition;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Widget,
};
use serde_json::Value;
use tui_chart::{BarChart, BarGroup, BarOrientation, Sparkline};
use unicode_width::UnicodeWidthStr;

use crate::button::{
    ButtonChrome, ButtonSpec, ButtonState, ButtonTone, button_style, button_visual,
};
use crate::charts::theme_for;
use crate::markdown::{GenUiSegment, buffer_to_lines};

use super::{GenUiAction, GenUiButton, GenUiButtonInfo};

mod answer;
mod heatmap;
mod table;
mod timeline;
mod trends;

#[derive(Debug, Default)]
pub struct GenUiRender {
    pub lines: Vec<Line<'static>>,
    pub buttons: Vec<GenUiButtonInfo>,
}

impl GenUiRender {
    fn append(&mut self, mut other: Self) {
        // 标题自带上下空行；块与块相接时只保留一个空行，避免连续标题之间出现双空行。
        let dropped = usize::from(
            self.lines.last().is_some_and(|line| line.width() == 0)
                && other.lines.first().is_some_and(|line| line.width() == 0),
        );
        if dropped == 1 {
            other.lines.remove(0);
        }
        let offset = self.lines.len();
        for button in &mut other.buttons {
            button.line_start = button
                .line_start
                .saturating_sub(dropped)
                .saturating_add(offset);
            button.line_end = button
                .line_end
                .saturating_sub(dropped)
                .saturating_add(offset);
        }
        self.lines.extend(other.lines);
        self.buttons.extend(other.buttons);
    }
}

/// 块首/块尾的空行没有隔离对象，裁掉；同时修正按钮的行偏移。
fn trim_blank_edges(output: &mut GenUiRender) {
    let leading = output
        .lines
        .iter()
        .take_while(|line| line.width() == 0)
        .count();
    if leading > 0 {
        output.lines.drain(..leading);
        for button in &mut output.buttons {
            button.line_start = button.line_start.saturating_sub(leading);
            button.line_end = button.line_end.saturating_sub(leading);
        }
    }
    while output.lines.last().is_some_and(|line| line.width() == 0) {
        output.lines.pop();
    }
}

/// Render one OpenUI segment.
///
/// `context` carries the host's interaction state (`Set`/`Reset` actions); pass
/// `None` for a read-only preview. Rendering itself is pure.
pub fn render(
    segment: &GenUiSegment,
    width: usize,
    theme: &ThemeDefinition,
    context: Option<&EvalContext>,
) -> GenUiRender {
    if width == 0 {
        return GenUiRender::default();
    }
    let width = width.min(4096);
    let block = segment.block_id();
    let updated = context.map(|context| segment.with_context(context));
    let segment = updated.as_ref().unwrap_or(segment);
    let mut remaining = 100_000;
    let mut output = segment
        .root
        .as_ref()
        .map(|root| element(root, width, theme, segment.partial, 0, &mut remaining))
        .unwrap_or_default();
    // The parser auto-closes incomplete expressions. A missing field may be
    // the next token. Keep the completed rows and defer diagnostics until close.
    if segment.partial && (segment.parsed.incomplete || !segment.parsed.unresolved.is_empty()) {
        output.append(plain(
            "…",
            width,
            Style::default().fg(theme.semantic.text.muted),
        ));
    } else {
        for error in &segment.errors {
            output.append(muted_error(error, width, theme));
        }
    }
    trim_blank_edges(&mut output);
    for button in &mut output.buttons {
        button.block = Some(block);
        button.partial = segment.partial;
        button.parsed = matches!(button.action, GenUiAction::Set(..) | GenUiAction::Reset(..))
            .then(|| std::sync::Arc::clone(&segment.parsed));
    }
    output
}

fn element(
    value: &Value,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
    depth: usize,
    remaining: &mut usize,
) -> GenUiRender {
    if depth >= 64 || *remaining == 0 {
        return muted_error("component tree exceeds rendering limit", width, theme);
    }
    *remaining -= 1;
    if value.is_null() {
        return GenUiRender::default();
    }
    let Some(props) = value.get("props").and_then(Value::as_object) else {
        return muted_error("invalid component", width, theme);
    };
    let name = value
        .get("typeName")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let text = |key: &str| props.get(key).and_then(Value::as_str).unwrap_or_default();
    let body = Style::default().fg(theme.component.markdown.text);
    let heading = Style::default()
        .fg(theme.semantic.accent)
        .add_modifier(Modifier::BOLD);
    match name {
        "Stack" | "Card" => {
            let framed = name == "Card" && width >= 6;
            let inner = if framed { width - 4 } else { width };
            let children = props
                .get("children")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let row = name == "Stack" && text("direction") == "row" && children.len() > 1;
            let column_width =
                inner.saturating_sub(children.len().saturating_sub(1) * 2) / children.len().max(1);
            // 按钮保持纵向布局，避免窄视口折行后热区跨列重叠。
            // Leave 20 content columns inside a framed card. Short text-only
            // rows can still sit side by side in a smaller pane.
            let framed_child = children.iter().any(|child| child["typeName"] == "Card");
            let min_column = if framed_child { 24 } else { 8 };
            let horizontal = row && column_width >= min_column && !contains_button(value, 0);
            let mut content = GenUiRender::default();
            let mut columns = Vec::new();
            for child in children {
                let rendered = element(
                    child,
                    if horizontal { column_width } else { inner },
                    theme,
                    partial,
                    depth + 1,
                    remaining,
                );
                if horizontal {
                    columns.push(rendered);
                } else {
                    content.append(rendered);
                }
            }
            if horizontal {
                content = join_columns(columns, column_width);
            }
            if name == "Card" {
                if !text("title").is_empty() {
                    let mut titled = plain(text("title"), inner, heading);
                    titled.append(content);
                    content = titled;
                }
                if framed {
                    content = frame(content, width, theme);
                }
            }
            content
        }
        "Text" => {
            let style = match text("variant") {
                "muted" | "caption" => body.fg(theme.semantic.text.muted),
                "heading" | "bold" => body.add_modifier(Modifier::BOLD),
                "code" => body.fg(theme.component.markdown.code),
                _ => body,
            };
            match props.get("content") {
                Some(Value::String(content)) => plain(content, width, style),
                Some(value @ (Value::Number(_) | Value::Bool(_))) => {
                    plain(&display_value(value), width, style)
                }
                Some(_) => muted_error("Text content must be a string", width, theme),
                // 流式解析可能在 content 参数生成前渲染，保留原有空行占位。
                None => plain("", width, style),
            }
        }
        "Heading" => {
            let level = props.get("level").and_then(Value::as_u64).unwrap_or(1);
            let mut output = plain(
                text("text"),
                width,
                if level <= 2 {
                    heading
                } else {
                    body.add_modifier(Modifier::BOLD)
                },
            );
            // 标题与相邻内容之间各留一个空行；块首/块尾的空行在 `render` 末尾裁掉，
            // 相接块之间的重复空行由 `append` 合并。
            output.lines.insert(0, Line::default());
            output.lines.push(Line::default());
            output
        }
        "List" => {
            let mut output = GenUiRender::default();
            if let Some(items) = props.get("items").and_then(Value::as_array) {
                for (index, item) in items.iter().enumerate() {
                    let prefix = if props
                        .get("ordered")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        format!("{}. ", index + 1)
                    } else {
                        "• ".into()
                    };
                    let text = display_value(item);
                    output.append(plain(&format!("{prefix}{text}"), width, body));
                }
            }
            output
        }
        "Timeline" => timeline::render(props, width, theme, partial),
        "Heatmap" => heatmap::render(props, width, theme, partial),
        "Trends" => trends::render(props, width, theme, partial),
        "Table" => table::render(props, width, theme, partial),
        "Changes" => answer::changes(props, width, theme, partial),
        "Callout" => answer::callout(
            text("title"),
            text("body"),
            text("tone"),
            width,
            theme,
            partial,
        ),
        "KeyValue" => {
            let mut output = GenUiRender::default();
            if !text("title").is_empty() {
                output.append(plain(text("title"), width, heading));
            }
            if let Some(items) = props.get("items").and_then(Value::as_array) {
                for item in items {
                    let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
                    let value = item.get("value").map(display_value).unwrap_or_default();
                    output.append(field_row(key, &value, width, body, theme));
                }
            }
            output
        }
        "Progress" => progress(props, width, theme, partial),
        "BarChart" => bar_chart(props, width, theme, partial),
        "Sparkline" => sparkline(props, width, theme, partial),
        "Divider" => GenUiRender {
            lines: vec![Line::from(Span::styled(
                "─".repeat(width),
                Style::default().fg(theme.semantic.border.dim),
            ))],
            buttons: vec![],
        },
        "Button" => button(props, width, theme, partial),
        _ => muted_error(&format!("unsupported component: {name}"), width, theme),
    }
}

fn contains_button(value: &Value, depth: usize) -> bool {
    if depth >= 64 {
        return true;
    }
    if value.get("typeName").and_then(Value::as_str) == Some("Button") {
        return true;
    }
    value
        .get("props")
        .and_then(|props| props.get("children"))
        .and_then(Value::as_array)
        .is_some_and(|children| {
            children
                .iter()
                .any(|child| contains_button(child, depth + 1))
        })
}

fn join_columns(columns: Vec<GenUiRender>, width: usize) -> GenUiRender {
    let height = columns
        .iter()
        .map(|column| column.lines.len())
        .max()
        .unwrap_or(0);
    let mut output = GenUiRender::default();
    for row in 0..height {
        let mut spans = Vec::new();
        for (index, column) in columns.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("  "));
            }
            let line = column.lines.get(row).cloned().unwrap_or_default();
            let padding = width.saturating_sub(line.width());
            spans.extend(line.spans);
            spans.push(Span::raw(" ".repeat(padding)));
        }
        output.lines.push(Line::from(spans));
    }
    output
}

fn frame(mut content: GenUiRender, width: usize, theme: &ThemeDefinition) -> GenUiRender {
    let border = Style::default().fg(theme.semantic.border.default);
    let mut lines = vec![Line::from(Span::styled(
        format!("┌{}┐", "─".repeat(width - 2)),
        border,
    ))];
    for line in content.lines {
        let padding = width.saturating_sub(4).saturating_sub(line.width());
        let mut spans = vec![Span::styled("│ ", border)];
        spans.extend(line.spans);
        spans.push(Span::styled(format!("{} │", " ".repeat(padding)), border));
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(Span::styled(
        format!("└{}┘", "─".repeat(width - 2)),
        border,
    )));
    for button in &mut content.buttons {
        button.line_start += 1;
        button.line_end += 1;
        button.x_start = button.x_start.saturating_add(2);
        button.x_end = button.x_end.saturating_add(2);
    }
    GenUiRender {
        lines,
        buttons: content.buttons,
    }
}

fn button(
    props: &serde_json::Map<String, Value>,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    let descriptor = GenUiButton::from_props(props);
    let action = match descriptor.action {
        Ok(action) => action,
        Err(_) if partial => return GenUiRender::default(),
        Err(error) => return muted_error(&error, width, theme),
    };
    if width < 4 {
        return muted_error("button needs at least four columns", width, theme);
    }
    let label = crate::text::truncate_to_width(
        &sanitize(&descriptor.label).replace('\n', " "),
        width.saturating_sub(2),
    );
    let tone = if props.get("variant").and_then(Value::as_str) == Some("primary") {
        ButtonTone::Primary
    } else {
        ButtonTone::Secondary
    };
    let visual = button_visual(
        ButtonSpec {
            label: &label,
            chrome: ButtonChrome::Filled,
            tone,
            state: ButtonState::Normal,
        },
        theme,
    );
    GenUiRender {
        lines: vec![Line::from(Span::styled(visual.text, visual.style))],
        buttons: vec![GenUiButtonInfo {
            line_start: 0,
            line_end: 1,
            x_start: 0,
            // 命中宽度沿用标签宽度加两列留白的既有契约。
            x_end: label.width().saturating_add(2).min(u16::MAX as usize) as u16,
            block: None,
            parsed: None,
            partial: false,
            action,
            label: descriptor.label,
        }],
    }
}

/// 从 Normal 按钮的前景色恢复 tone，无需在按钮布局数据中保存样式。
pub fn pressed_button_style(normal_fg: Color, theme: &ThemeDefinition) -> Style {
    let tone = if normal_fg == theme.semantic.accent {
        ButtonTone::Primary
    } else {
        ButtonTone::Secondary
    };
    button_style(ButtonChrome::Filled, tone, ButtonState::Pressed, theme)
}

fn progress(
    props: &serde_json::Map<String, Value>,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    let Some(raw) = props.get("value").filter(|n| n.is_number()) else {
        return if partial {
            GenUiRender::default()
        } else {
            muted_error("progress needs a number", width, theme)
        };
    };
    let value = raw.as_f64().unwrap_or(f64::NAN);
    let default_max = Value::from(100);
    let total = props.get("max").unwrap_or(&default_max);
    if partial && total.is_null() {
        return GenUiRender::default();
    }
    let max = total.as_f64().unwrap_or(f64::NAN);
    if !max.is_finite() || max <= 0.0 || !(0.0..=max).contains(&value) {
        return muted_error("invalid progress range", width, theme);
    }
    let ratio = value / max;
    let label = props
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // A rounded 100% or a fully filled track would imply finished work.
    let percent = if value == max {
        100
    } else {
        ((ratio * 100.0).round() as usize).min(99)
    };
    let summary = format!(
        "{} {percent}%  {raw}/{total}",
        sanitize(label).replace('\n', " ")
    );
    let body = Style::default().fg(theme.component.markdown.text);
    let fraction = format!("{raw}/{total}");
    let mut output = if summary.trim_start().width() > width && fraction.width() <= width {
        let prefix = summary
            .trim_start()
            .strip_suffix(&fraction)
            .unwrap_or_default()
            .trim_end();
        let mut lines = plain(prefix, width, body);
        lines.append(plain(&fraction, width, body));
        lines
    } else {
        plain(summary.trim_start(), width, body)
    };
    // Omit decoration before sacrificing the exact numerator and denominator.
    let cells = width.saturating_sub(summary.width() + 2).min(24);
    if cells >= 6 {
        let filled = if value == max {
            cells
        } else {
            ((cells as f64 * ratio).round() as usize).min(cells - 1)
        };
        output.lines[0].spans.extend([
            Span::raw("  "),
            Span::styled(
                "━".repeat(filled),
                Style::default().fg(theme.semantic.accent),
            ),
            Span::styled(
                "─".repeat(cells - filled),
                Style::default().fg(theme.semantic.border.dim),
            ),
        ]);
    }
    output
}

const MAX_CHART_LABEL_BYTES: usize = 16_384;

fn bar_chart(
    props: &serde_json::Map<String, Value>,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    let Some(items) = props.get("items").and_then(Value::as_array) else {
        if partial {
            return GenUiRender::default();
        }
        return muted_error("bar chart needs an items array", width, theme);
    };
    if items.len() > 64 {
        return muted_error("bar chart supports at most 64 items", width, theme);
    }
    let mut entries = Vec::with_capacity(items.len());
    let title = props
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut label_bytes = title.len();
    for item in items {
        if partial
            && (item.get("label").is_none_or(Value::is_null)
                || item.get("value").is_none_or(Value::is_null))
        {
            break;
        }
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(raw) = item.get("value") else {
            return muted_error("bar chart items need a value", width, theme);
        };
        let Some(value) = raw.as_f64() else {
            return muted_error("bar chart values must be numbers", width, theme);
        };
        if !value.is_finite() || value < 0.0 {
            return muted_error(
                "bar chart values must be non-negative numbers",
                width,
                theme,
            );
        }
        // 标签由我们绘制，不受 tui-chart 内部 16 列限制。限制折行前的总量，
        // 不截掉可区分两个条目的尾部。
        label_bytes += label.len();
        if label_bytes > MAX_CHART_LABEL_BYTES {
            return muted_error("bar chart labels exceed rendering limit", width, theme);
        }
        entries.push((
            sanitize(label).replace('\n', " "),
            value,
            display_value(raw),
        ));
    }
    if entries.is_empty() {
        return if partial {
            GenUiRender::default()
        } else {
            muted_error("bar chart needs at least one item", width, theme)
        };
    }
    let peak = entries
        .iter()
        .map(|(_, value, _)| *value)
        .fold(0.0, f64::max);
    let max = match props.get("max").filter(|v| !partial || !v.is_null()) {
        None if peak > 0.0 => peak,
        None => 1.0,
        Some(raw) => match raw.as_f64() {
            Some(max) if max.is_finite() && max > 0.0 => max,
            _ => return muted_error("bar chart max must be a positive number", width, theme),
        },
    };
    let gutter = entries
        .iter()
        .map(|(label, _, _)| label.width())
        .max()
        .unwrap_or(0);
    // tui-chart 的 outside 数值标签在条形贴边或值为 0 时不绘制（`total > 0`
    // 与右边界检查），这里保留独立数值列：绘图区让出最宽数值 + 1 列间隔，
    // 数值由本函数逐行补齐，保证每个条目都可见。
    let value_width = entries
        .iter()
        .map(|(_, _, text)| text.width())
        .max()
        .unwrap_or(1)
        .max(1);
    let chart_width = width.saturating_sub(value_width + 1);
    let heading = Style::default()
        .fg(theme.semantic.accent)
        .add_modifier(Modifier::BOLD);
    let mut output = GenUiRender::default();
    if !title.is_empty() {
        output.append(plain(title, width, heading));
    }
    let label_style = Style::default().fg(theme.component.markdown.text);
    let as_values = |mut output: GenUiRender| {
        let value_style = label_style.add_modifier(Modifier::BOLD);
        // 没有坐标轴时仍对齐数值。放不下整行时优先让完整数字另起一行。
        let row_width = (gutter + 1 + value_width).min(width);
        for (label, _, text) in &entries {
            let gap = row_width.saturating_sub(label.width() + text.width());
            if gap > 0 {
                output.lines.push(Line::from(vec![
                    Span::styled(label.clone(), label_style),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(text.clone(), value_style),
                ]));
            } else {
                output.append(plain(label, width, label_style));
                output.append(plain(text, width, value_style));
            }
        }
        output
    };
    // 轴以外至少留四列。给定上界不足时也保留数值，避免多个长条被截成等长。
    if chart_width < gutter + 5 || peak > max {
        return as_values(output);
    }
    // 1 行 x 轴 + 1 行刻度 + 至少 2 行绘图区；该高度下每条 bar 正好 1 行。
    let height = (entries.len() + 2).max(4);
    let area = Rect::new(0, 0, width as u16, height as u16);
    let chart_area = Rect::new(
        gutter as u16,
        0,
        (chart_width - gutter) as u16,
        height as u16,
    );
    let mut buffer = Buffer::empty(area);
    // 标签由本函数绘制：tui-chart 按 `chars().take(yw)` 截断 y 标签，
    // 组合字符（如 e + U+0301）会被截掉尾部字符；空标签让图表的 gutter 归零，
    // 坐标轴仍落在同一列（area.x 为标签保留的 gutter，轴在 gutter 列）。
    let groups = entries
        .iter()
        .map(|(_, value, _)| BarGroup::new(String::new(), [*value]))
        .collect::<Vec<_>>();
    BarChart::new(groups)
        .orientation(BarOrientation::Horizontal)
        .show_values(false)
        .max(max)
        .theme(theme_for(theme))
        .render(chart_area, &mut buffer);
    for (row, (label, _, text)) in entries.iter().enumerate() {
        // y 标签右对齐到轴列，数值列右对齐，与旧渲染器的空格补齐行为一致。
        buffer.set_string(
            gutter.saturating_sub(label.width()) as u16,
            row as u16,
            label,
            label_style,
        );
        let x = width.saturating_sub(text.width());
        buffer.set_string(x as u16, row as u16, text, label_style);
    }
    if (gutter..chart_width)
        .all(|x| (0..height).all(|y| buffer[(x as u16, y as u16)].symbol() == " "))
    {
        return as_values(output);
    }
    output.lines.extend(buffer_to_lines(&buffer, area));
    output
}

fn sparkline(
    props: &serde_json::Map<String, Value>,
    width: usize,
    theme: &ThemeDefinition,
    partial: bool,
) -> GenUiRender {
    let Some(values) = props.get("values").and_then(Value::as_array) else {
        if partial {
            return GenUiRender::default();
        }
        return muted_error("sparkline needs a values array", width, theme);
    };
    if values.len() > 4096 {
        return muted_error("sparkline supports at most 4096 values", width, theme);
    }
    let mut numbers = Vec::with_capacity(values.len());
    for value in values {
        if partial && value.is_null() {
            break;
        }
        let Some(number) = value.as_f64() else {
            return muted_error("sparkline values must be numbers", width, theme);
        };
        if !number.is_finite() {
            return muted_error("sparkline values must be finite numbers", width, theme);
        }
        numbers.push(number);
    }
    let Some(last) = values[..numbers.len()].last() else {
        return if partial {
            GenUiRender::default()
        } else {
            muted_error("sparkline needs at least one value", width, theme)
        };
    };
    let label = props
        .get("label")
        .and_then(Value::as_str)
        .map(|label| sanitize(label).replace('\n', " "))
        .unwrap_or_default();
    if label.len() > MAX_CHART_LABEL_BYTES {
        return muted_error("sparkline label exceeds rendering limit", width, theme);
    }
    let last = display_value(last);
    let suffix = format!("  {last}");
    // tui-chart 会按区域宽度取最后 N 点再定标。先画全序列，再按终端列切行，
    // 让早期峰值和各行的比例在缩放后仍与完整图一致。
    let area = Rect::new(0, 0, numbers.len() as u16, 1);
    let mut buffer = Buffer::empty(area);
    Sparkline::new(numbers)
        .theme(theme_for(theme))
        .render(area, &mut buffer);
    let body = Style::default().fg(theme.component.markdown.text);
    let value_style = Style::default().fg(theme.semantic.text.muted);
    let mut output = GenUiRender::default();
    let inline = label.width() + 2 + buffer.content.len() + suffix.width() <= width;
    if !label.is_empty() && !inline {
        output.append(plain(&label, width, body));
    }
    // 默认 Bar 样式的每个点占一格，整条序列使用同一主题色。
    for row in buffer.content.chunks(width) {
        let glyphs: String = row.iter().map(|cell| cell.symbol()).collect();
        let mut line = Line::from(Span::styled(glyphs, row[0].style()));
        if !label.is_empty() && inline {
            line.spans
                .insert(0, Span::styled(format!("{label}  "), body));
        }
        output.lines.push(line);
    }
    if let Some(line) = output.lines.last_mut()
        && line.width() + suffix.width() <= width
    {
        line.spans.push(Span::styled(suffix, value_style));
    } else {
        output.append(plain(&last, width, value_style));
    }
    output
}

fn field_row(
    key: &str,
    value: &str,
    width: usize,
    style: Style,
    theme: &ThemeDefinition,
) -> GenUiRender {
    let key = format!("{}: ", sanitize(key));
    if key.width() + value.width() > width || key.contains('\n') || value.contains('\n') {
        return plain(&format!("{key}{value}"), width, style);
    }
    GenUiRender {
        lines: vec![Line::from(vec![
            Span::styled(key, Style::default().fg(theme.semantic.text.muted)),
            Span::styled(value.to_owned(), style),
        ])],
        buttons: vec![],
    }
}

fn display_value(value: &Value) -> String {
    sanitize(
        &value
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| value.to_string()),
    )
}

fn sanitize(text: &str) -> String {
    crate::markdown::safety::sanitize_for_terminal(text).replace('\t', " ")
}

// Avoid splitting a measurement like "200" across two rows when it fits on
// the next line. Only oversized words need grapheme-by-grapheme wrapping.
fn wrap_field(line: &str, width: usize) -> Vec<String> {
    use unicode_segmentation::UnicodeSegmentation;
    if line.width() <= width {
        return vec![line.to_owned()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut used = 0;
    for word in line.split_word_bounds() {
        let size = word.width();
        if used + size > width && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            used = 0;
        }
        if size > width {
            let mut parts = crate::text::wrap_by_width(word, width);
            current = parts.pop().unwrap_or_default();
            lines.extend(parts);
            used = current.width();
        } else {
            current.push_str(word);
            used += size;
        }
    }
    lines.push(current);
    lines
}

fn plain(text: &str, width: usize, style: Style) -> GenUiRender {
    let lines = sanitize(text)
        .split('\n')
        .flat_map(|line| wrap_field(line, width))
        // A single grapheme can exceed a one-cell pane. Mark the omission.
        .map(|line| {
            Line::from(Span::styled(
                crate::text::truncate_to_width(&line, width),
                style,
            ))
        })
        .collect();
    GenUiRender {
        lines,
        buttons: vec![],
    }
}

fn muted_error(error: &str, width: usize, theme: &ThemeDefinition) -> GenUiRender {
    plain(
        &format!("gen-ui: {error}"),
        width,
        Style::default().fg(theme.semantic.text.muted),
    )
}
