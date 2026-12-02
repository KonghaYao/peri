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
            let label = clean.first().cloned().unwrap_or_default();
            let mut spans = super::helpers::process_first_prefix(
                env,
                grid,
                "\u{2502}",
                Style::default().fg(sem.text.dim),
            );
            spans.push(Span::styled(
                crate::truncate::truncate_to_width(&label, grid.process_content_width()),
                Style::default().fg(sem.text.dim),
            ));
            vec![Line::from(spans)]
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

/// Turn boundary: the left timeline joins the rule at `├`, then the rule
/// crosses the gap and fills the content columns.
fn divider_with_label_line(env: &RenderEnv, grid: &GridSpec, label: &str) -> Line<'static> {
    let sem = env.theme.semantic;
    let content = grid.content_width();
    let inner = match label {
        "" => "\u{2500}\u{2500}".to_string(),
        l => format!("\u{2500}\u{2500} {l}"),
    };
    let inner = crate::truncate::truncate_to_width(&inner, content);
    let fill = content.saturating_sub(inner.width());
    Line::from(vec![
        Span::raw(" "),
        Span::styled(
            format!(
                "\u{251c}{}{}{}",
                "\u{2500}".repeat(grid.gap as usize),
                inner,
                "\u{2500}".repeat(fill)
            ),
            Style::default().fg(sem.text.secondary),
        ),
    ])
}

/// The rule is the only row before the next user prompt.
pub(super) fn render_divider_lines(
    env: &RenderEnv,
    data: &TuiDivider,
    grid: &GridSpec,
) -> Vec<Line<'static>> {
    let label = data.label.as_deref().unwrap_or("");
    vec![divider_with_label_line(env, grid, label)]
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
