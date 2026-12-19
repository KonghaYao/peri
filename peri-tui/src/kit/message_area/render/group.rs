use crate::i18n;
use crate::kit::entry_render_cache::RenderEnv;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::tui_render_unit::{
    FoldKey, FoldState, TuiCollapsedGroup, TuiRenderUnit, TuiSubAgentGroup, TuiToolCard,
};

use fluent_bundle::FluentValue;
use peri_tui_components::activity::{ActivityLevel, ActivitySummary, group_heading};
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// running 子 agent 最多展示的最近工具调用行数（§6.7 工具行展示）。
pub(super) const SUBAGENT_TOOL_LINES: usize = 3;

/// §6.7 SubAgent：有工具时展示最近 ≤3 个工具行 + 失败原因行；无工具时
/// 展示一行可聚焦的 Agent 入口，供纯文本子会话打开详情。
///
/// 停止递归内联铺开——嵌套消息不进入主时间轴（Enter 打开详情面板）。
///
/// 过程区缩进只由过程区前缀承担：组头与组内工具行、失败原因行同列，不再叠加
/// 子工具级缩进；文本区 → 过程区的入口台阶由 render 层在转场后的 entry 行首
/// 插入（§6），组内渲染器不感知转场。
pub(super) fn render_subagent_group_lines(
    env: &RenderEnv,
    data: &TuiSubAgentGroup,
    grid: &GridSpec,
) -> Vec<Line<'static>> {
    // parent 终态由 canonical is_error 决定（SubagentStopped.is_error）；
    // nested child tool error 保持局部可见但不提升 block error。
    // 组只展示子工具调用（任意状态同款样式，§6.7 工具行展示）：
    // 最近几个工具行 + 失败原因行。
    let recent: Vec<&TuiToolCard> = data
        .view_models
        .iter()
        .rev()
        .filter_map(|vm| match vm {
            TuiRenderUnit::TuiToolCard(t) => Some(t),
            _ => None,
        })
        .take(SUBAGENT_TOOL_LINES)
        .collect();
    let mut lines: Vec<Line<'static>> = if recent.is_empty() {
        // 无工具时组头行即 entry 首行。
        vec![subagent_entry_line(env, data, grid)]
    } else {
        // 工具行结构上是过程区续行（永远不是 entry 首行，设计文档 §3）——统一走
        // 续行前缀，组头/工具行/原因行同列；入口台阶因此不落在工具行上。
        recent
            .iter()
            .map(|t| subagent_tool_line(env, t, grid, data.is_background))
            .collect()
    };
    // 失败原因行（§6.7 failed 显示错误原因），优先级：canonical error_reason
    // （SubagentStopped.result）→ 子工具 last_error 兜底。仅 running（实时
    // 反馈）与 genuine parent error（终态）显示；completed 成功组即使有
    // nested child tool error 也不显示（保持原 §6.7 语义）。
    if let Some(reason) = subagent_error_reason(data) {
        lines.extend(subagent_error_reason_lines(env, grid, reason));
    }
    lines
}

fn subagent_entry_line(env: &RenderEnv, data: &TuiSubAgentGroup, grid: &GridSpec) -> Line<'static> {
    let sem = env.theme.semantic;
    let (symbol, color) = super::helpers::status_symbol_and_color(
        env,
        data.is_running,
        data.is_error,
        data.is_background,
    );
    let mut spans =
        super::helpers::process_first_prefix(env, grid, &symbol, Style::default().fg(color));
    let name = if data.agent_name.trim().is_empty() {
        &data.agent_id
    } else {
        &data.agent_name
    };
    ActivitySummary {
        level: ActivityLevel::Primary,
        label: name,
        summary: "",
        suffix: "",
    }
    .append_to(&mut spans, grid.process_content_width(), None, &sem);
    Line::from(spans)
}

/// §6.7 单个子工具调用行（设计文档 §3 形态规格）：
/// `[outer 空][indent 留空][│][gap]{⠋|◐|✓|×} {Verb}  {summary}  {duration}`——嵌套
/// 从属弱化形态：过程区续行前缀 + 无 bold label + dim 符号，与主时间线 tool
/// activity row（bold label + 状态色符号）差异化（P2）；error 符号与错误词
/// 不弱化（P3 错误不弱化）。后台子运行的 running 符号为静态 `◐`（ASCII `*`），
/// 不走 loading 动画。全部行（含首行）走过程区续行风格——工具行永远
/// 不是独立 entry 首行，结构上即从属；缩进由过程区前缀承担（与组头同列）。
fn subagent_tool_line(
    env: &RenderEnv,
    card: &TuiToolCard,
    grid: &GridSpec,
    is_background: bool,
) -> Line<'static> {
    let sem = env.theme.semantic;
    let mut spans = super::helpers::process_cont_prefix(grid, sem.text.dim);
    // Narrow 断点：符号位省略（设计文档 §6 断点表——极端窄屏接受状态字符
    // 丢失，错误信号由错误词与原因行兜底；§11 与主时间线 accent 退化同哲学）。
    if !grid.is_narrow() || card.is_error {
        // 符号复用状态三元组（前台 running braille 帧、后台 ◐ / ✓ / ×）；颜色就地决定：
        // running/success 低显著 text.dim（P2），error 升级 status.error（P3）。
        let (symbol, color) = super::helpers::status_symbol_and_color(
            env,
            card.is_running,
            card.is_error,
            is_background,
        );
        let symbol_color = if card.is_error { color } else { sem.text.dim };
        spans.push(Span::styled(
            format!("{symbol} "),
            Style::default().fg(symbol_color),
        ));
    }
    let name = crate::kit::tool_display::format_tool_name(&card.tool_name);
    super::helpers::tool_header_line(
        env,
        grid,
        card,
        spans,
        ActivitySummary {
            level: ActivityLevel::Nested,
            label: &name,
            summary: &card.input_summary,
            suffix: "",
        },
    )
}

/// 子 agent 失败原因行（§6.7：failed 自动显示错误原因；正文保持可读，不整块染红）。
/// 前缀与工具行同列（过程区续行前缀，缩进由过程区承担、不叠加子工具缩进）——与
/// 工具行同属一层级；正文预算减去符号位宽度（保持整行不越过程区预算，§8）。
pub(crate) fn subagent_error_reason_lines(
    env: &RenderEnv,
    grid: &GridSpec,
    reason: &str,
) -> Vec<Line<'static>> {
    let sem = env.theme.semantic;
    super::error::preview_lines(reason, grid.process_content_width().saturating_sub(2), 3)
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            let mut spans = super::helpers::process_cont_prefix(grid, sem.text.dim);
            spans.push(Span::styled(
                if index == 0 {
                    format!("{} ", super::helpers::sym(env).error)
                } else {
                    "  ".to_owned()
                },
                Style::default().fg(sem.status.error),
            ));
            spans.push(Span::styled(
                text,
                Style::default().fg(super::process_body_color(&sem.text)),
            ));
            Line::from(spans)
        })
        .collect()
}

pub(crate) fn subagent_error_reason(data: &TuiSubAgentGroup) -> Option<&str> {
    let fallback = || {
        data.view_models.iter().rev().find_map(|vm| match vm {
            TuiRenderUnit::TuiToolCard(card)
                if card.is_error && !card.output_summary.is_empty() =>
            {
                Some(card.output_summary.as_str())
            }
            _ => None,
        })
    };
    if data.is_error {
        data.error_reason
            .as_deref()
            .filter(|reason| !reason.is_empty())
            .or_else(fallback)
    } else if data.is_running {
        fallback()
    } else {
        None
    }
}

/// 正文空档折叠组行：`[outer 空][indent 留空][▸|▾][gap]{title}[ · N failed]`。
///
/// 折叠 = 一组一行；展开时组内成员按过程区接续渲染
/// （[`ZoneTransition::None`](crate::kit::message_area::grid::ZoneTransition::None)），
/// 同区继续、不重复画入口台阶；成员与组头同列。成员渲染保留自己的 fold
/// （默认单行），另返回「成员标题逻辑行 → FoldKey」命中表供单击定位——
/// 组头只切换整组，成员标题只切换该成员。
///
/// `frame` 由两种时间线宿主提供（孤立组成员传 `None`）：尾部工作组把
/// 以同一 muted 字色改变标题字重（不是追加状态标签）；`None` 时标题保持静态，避免
/// 详情里复制出的旧快照继续闪。
pub(super) fn render_collapsed_group_lines(
    env: &RenderEnv,
    data: &TuiCollapsedGroup,
    grid: &GridSpec,
    frame: Option<u64>,
) -> (Vec<Line<'static>>, Vec<(usize, FoldKey)>) {
    let sem = env.theme.semantic;
    let expanded = data.fold != FoldState::Collapsed;
    let symbol = if expanded {
        super::helpers::sym(env).expanded
    } else {
        super::helpers::sym(env).collapsed
    };
    let mut spans =
        super::helpers::process_first_prefix(env, grid, symbol, Style::default().fg(sem.text.dim));
    let failed_suffix = if data.failed_count > 0 {
        format!(
            " \u{b7} {}",
            i18n::tr_args(
                "render-group-failed-count",
                &[("count".to_string(), FluentValue::from(data.failed_count))],
            )
        )
    } else {
        String::new()
    };
    let phase = frame
        .filter(|_| data.is_working && !env.reduced_motion)
        .map(|frame| frame.saturating_mul(100));
    // 极窄屏仍保留一个标题字位和完整失败计数，供滚动与语义复制使用。
    let width = grid.process_content_width().max(failed_suffix.width() + 1);
    spans.extend(group_heading(
        &data.title,
        &failed_suffix,
        width,
        phase,
        &sem,
    ));
    let mut lines = vec![Line::from(spans)];
    let mut fold_hits: Vec<(usize, FoldKey)> = Vec::new();
    if expanded {
        let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
        for vm in &data.view_models {
            let start = lines.len();
            let options = crate::kit::entry_render_cache::EntryRenderOptions {
                inline_images: false,
                ..crate::kit::entry_render_cache::EntryRenderOptions::nested(false)
            };
            let member_lines =
                super::render_entry(env, vm, grid, &mut md_cache, None, options).lines;
            // 成员标题=首行；无折叠键（如普通通知）或空渲染的成员不参与点击。
            if !member_lines.is_empty()
                && let Some(key) = FoldKey::of(vm)
            {
                fold_hits.push((start, key));
            }
            lines.extend(member_lines);
        }
    }
    (lines, fold_hits)
}
