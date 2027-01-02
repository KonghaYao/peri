use crate::kit::entry_render_cache::RenderEnv;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::tui_render_unit::{TuiDivider, TuiNoteLevel, TuiSystemNote, TuiTodoSummary};

use ratatui_kit::ratatui::style::{Color, Modifier, Style};
use ratatui_kit::ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// §6.6 System event：普通事件单行注记；warning/error 用符号 + accent。
///
/// - Info：`[│][gap]{来源文本}`（左缘标记列 `│` + 正文，[用户定案
///   2026-10-14] 不再画 `── label ──` 横线——注记是过程行，与 reasoning
///   摘要同形）。
/// - Warning/Error：`[!|×]{文本}` + 后续行 muted（错误含恢复动作文本）。
///
/// 全部行属过程区（§7 sysnote = 过程/过程）：首行符号占左缘标记列，正文列与
/// 续行同列（§3/§4），宽度预算同步收窄为 `process_content_width()`（§8 右缘不动）。
pub(super) fn render_system_note_lines(
    env: &RenderEnv,
    data: &TuiSystemNote,
    grid: &GridSpec,
) -> Vec<Line<'static>> {
    let sem = env.theme.semantic;
    if data.level == TuiNoteLevel::Error {
        return super::error::preview_lines(&data.text, grid.process_content_width(), 3)
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let mut spans = if index == 0 {
                    let style = Style::default()
                        .fg(sem.status.error)
                        .add_modifier(Modifier::BOLD);
                    let mut spans = super::helpers::process_first_prefix(
                        env,
                        grid,
                        super::helpers::sym(env).error,
                        style,
                    );
                    if grid.is_narrow() {
                        // Narrow 回退形态把符号位降级为 bullet（§11）；错误行保留
                        // `×`——错误信号优先于窄屏降级。
                        spans[1] = Span::styled(super::helpers::sym(env).error, style);
                    }
                    spans
                } else {
                    super::helpers::process_cont_prefix(grid, sem.text.dim)
                };
                spans.push(Span::styled(
                    text,
                    Style::default().fg(if index == 0 {
                        sem.status.error
                    } else {
                        sem.text.muted
                    }),
                ));
                Line::from(spans)
            })
            .collect();
    }
    // 剥离旧版 ✻/⏿ 前缀标记，统一走新符号层
    let clean: Vec<String> = data
        .text
        .lines()
        .map(|l| {
            l.trim_start()
                .trim_start_matches('\u{273b}')
                .trim_start_matches("\u{23bf}")
                .trim_start()
                .to_string()
        })
        .collect();

    match data.level {
        TuiNoteLevel::Info => {
            // [用户定案 2026-10-14] 注记不画 `── label ──` 横线——走普通过程行：
            // 左缘标记列 `│` + 正文（与 reasoning 摘要同形），不填充行尾。
            // 内容超过可用列宽时按宽度折行，完整保留正文而不是尾部截断。
            let text_style = Style::default().fg(sem.text.dim);
            let width = grid.process_content_width();
            let mut lines = Vec::new();
            for line in clean.iter().filter(|line| !line.is_empty()) {
                for wrapped in peri_tui_components::text::wrap_by_width(line, width) {
                    let mut spans = if lines.is_empty() {
                        super::helpers::process_first_prefix(env, grid, "\u{2502}", text_style)
                    } else {
                        super::helpers::process_cont_prefix(grid, sem.text.dim)
                    };
                    spans.push(Span::styled(wrapped, text_style));
                    lines.push(Line::from(spans));
                }
            }
            if lines.is_empty() {
                lines.push(Line::from(super::helpers::process_first_prefix(
                    env, grid, "\u{2502}", text_style,
                )));
            }
            lines
        }
        TuiNoteLevel::Warning => {
            let (symbol, color) = (super::helpers::sym(env).warning, sem.status.warning);
            render_note_lines(env, grid, symbol, color, &clean)
        }
        TuiNoteLevel::Error => {
            let (symbol, color) = (super::helpers::sym(env).error, sem.status.error);
            render_note_lines(env, grid, symbol, color, &clean)
        }
    }
}

fn render_note_lines(
    env: &RenderEnv,
    grid: &GridSpec,
    symbol: &str,
    color: Color,
    clean: &[String],
) -> Vec<Line<'static>> {
    let sem = env.theme.semantic;
    let mut lines = Vec::new();
    {
        let iteration_items = clean.iter().enumerate();
        for (i, text) in iteration_items {
            if text.is_empty() {
                continue;
            }
            let mut spans = if i == 0 {
                super::helpers::process_first_prefix(
                    env,
                    grid,
                    symbol,
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                )
            } else {
                super::helpers::process_cont_prefix(grid, sem.text.dim)
            };
            let fg = if i == 0 { color } else { sem.text.muted };
            spans.push(Span::styled(
                crate::truncate::truncate_to_width(text, grid.process_content_width()),
                Style::default().fg(fg),
            ));
            lines.push(Line::from(spans));
        }
    }
    if lines.is_empty() {
        // 空 note 兜底：至少渲染一条符号行
        lines.push(Line::from(super::helpers::process_first_prefix(
            env,
            grid,
            symbol,
            Style::default().fg(color),
        )));
    }
    lines
}

/// Turn/reply boundary: the left timeline joins the rule at `├`, then the rule
/// crosses the gap and fills the content columns. `indent` shifts the connector
/// onto the process track (and shortens the rule by the same amount so the
/// right edge stays fixed); `0` keeps the Chat text track. Clip to the grid's
/// line width on ultra-narrow grids so the separator stays a single row instead
/// of wrapping.
fn divider_with_label_line(
    env: &RenderEnv,
    grid: &GridSpec,
    label: &str,
    indent: u16,
) -> Line<'static> {
    let sem = env.theme.semantic;
    let width = usize::from(grid.line_width());
    if width == 0 {
        return Line::default();
    }
    let indent = usize::from(indent.min(grid.indent));
    let start = usize::from(grid.outer) + indent;
    let content = grid.content_width().saturating_sub(indent);
    // 无标签横线直接铺满可用宽度；窄到不足以放下 `──` 时也不引入省略号，
    // 否则 4–6 列会断成 `…` 而失去连接符语义。带标签横线保留标签截断。
    let (inner, fill) = match label {
        "" => ("\u{2500}".repeat(content), 0),
        l => {
            let inner =
                crate::truncate::truncate_to_width(&format!("\u{2500}\u{2500} {l}"), content);
            let fill = content.saturating_sub(inner.width());
            (inner, fill)
        }
    };
    let rule = format!(
        "\u{251c}{}{}{}",
        "\u{2500}".repeat(grid.gap as usize),
        inner,
        "\u{2500}".repeat(fill)
    );
    let style = Style::default().fg(sem.text.secondary);
    let marker_col = start.min(width.saturating_sub(1));
    let mut spans = Vec::new();
    if marker_col > 0 {
        spans.push(Span::raw(" ".repeat(marker_col)));
    }
    spans.push(Span::styled(
        peri_tui_components::text::prefix_by_width(&rule, width - marker_col),
        style,
    ));
    Line::from(spans)
}

/// The rule is the only row before the next user prompt.
pub(super) fn render_divider_lines(
    env: &RenderEnv,
    data: &TuiDivider,
    grid: &GridSpec,
    indent: u16,
) -> Vec<Line<'static>> {
    let label = data.label.as_deref().unwrap_or("");
    vec![divider_with_label_line(env, grid, label, indent)]
}

/// §6.9 Todo 进度摘要行：`[◼][gap]{3/7 tasks · Running tests}`（过程区首行形态）。
pub(super) fn render_todo_summary_lines(
    env: &RenderEnv,
    data: &TuiTodoSummary,
    grid: &GridSpec,
) -> Vec<Line<'static>> {
    let sem = env.theme.semantic;
    let mut spans = super::helpers::process_first_prefix(
        env,
        grid,
        "\u{25fc}",
        Style::default().fg(sem.accent),
    );
    spans.push(Span::styled(
        crate::truncate::truncate_to_width(&data.text, grid.process_content_width()),
        Style::default().fg(sem.text.muted),
    ));
    vec![Line::from(spans)]
}
