use crate::i18n;
use crate::kit::entry_render_cache::RenderEnv;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::tui_render_unit::{
    FoldKey, FoldState, TuiCollapsedGroup, TuiRenderUnit, TuiSubAgentGroup, TuiToolCard,
};

use fluent_bundle::FluentValue;
use ratatui_kit::ratatui::style::{Modifier, Style};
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
    spans.push(Span::styled(
        crate::truncate::truncate_to_width(name, grid.process_content_width().max(1)),
        Style::default()
            .fg(sem.text.muted)
            .add_modifier(Modifier::BOLD),
    ));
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
    let content = grid.process_content_width();
    let mut spans = super::helpers::process_cont_prefix(grid, sem.text.dim);
    // Narrow 断点：符号位省略（设计文档 §6 断点表——极端窄屏接受状态字符
    // 丢失，错误信号由错误词与原因行兜底；§11 与主时间线 accent 退化同哲学）。
    if !grid.is_narrow() || card.is_error {
        // 符号复用状态三元组（前台 running braille 帧、后台 ◐ / ✓ / ×）；颜色就地决定：
        // running/success 低显著 text.dim（P2），error 升级 status.error（P3）。
        let (symbol, _) = super::helpers::status_symbol_and_color(
            env,
            card.is_running,
            card.is_error,
            is_background,
        );
        let symbol_color = if card.is_error {
            sem.status.error
        } else {
            sem.text.dim
        };
        spans.push(Span::styled(
            format!("{symbol} "),
            Style::default().fg(symbol_color),
        ));
    }
    // label 去 bold（P2 权重弱化——bold + 状态色是主时间线工具的专属锚点）。
    let name = crate::kit::tool_display::format_tool_name(&card.tool_name);
    spans.push(Span::styled(
        name.clone(),
        Style::default().fg(sem.text.muted),
    ));
    // duration：running 秒 / completed 冻结值（与工具卡片同一口径；亚秒极快
    // 无值可显示时不占位）。
    let duration_text = super::helpers::tool_duration(card, env);
    // error 错误词 ` — Failed`（§6.4 主时间线同款，P3 错误不弱化）。
    let error_word = if card.is_error {
        format!(" \u{2014} {}", i18n::tr("msg-status-failed"))
    } else {
        String::new()
    };
    // summary 预算：预留符号位、label、错误词与 duration 列，避免截断后无处可放。
    let dur_w = duration_text.as_deref().map(|d| d.width()).unwrap_or(0);
    let budget = content
        .saturating_sub(name.width() + error_word.width() + dur_w + 6)
        .max(1);
    if !card.input_summary.is_empty() {
        let summary = crate::truncate::truncate_to_width(&card.input_summary, budget);
        if !summary.is_empty() {
            spans.push(Span::styled(
                format!("  {summary}"),
                Style::default().fg(sem.text.muted),
            ));
        }
    }
    // 错误词：summary 之后、duration 之前（§6.4 同序），参与 used 计算。
    if !error_word.is_empty() {
        spans.push(Span::styled(
            error_word,
            Style::default()
                .fg(sem.status.error)
                .add_modifier(Modifier::BOLD),
        ));
    }
    // 正文裁剪先于 gutter 放置（helpers `fit_summary_to_content` 的调用约定）：
    // duration 是右缘元数据，不做正文裁剪的目标；`used` 在裁剪后重算。
    super::helpers::fit_summary_to_content(&mut spans, grid);
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    if let Some(meta) = duration_text.as_deref().and_then(|d| {
        super::helpers::place_meta(grid, used, d, Style::default().fg(sem.text.muted))
    }) {
        spans.extend(meta);
    }
    Line::from(spans)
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
    // 宽度预算：失败后缀先扣（§15「error 永不隐藏」），再截标题（至少 1 列）。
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
    let content_width = grid.process_content_width();
    let keep = content_width.saturating_sub(failed_suffix.width()).max(1);
    let title_trunc = crate::truncate::truncate_to_width(&data.title, keep);
    // 尾部工作组以字重表示活动，前景仍然为统一的过程灰。
    if data.is_working
        && let Some(frame) = frame
    {
        let title = peri_tui_components::shimmer::shimmer_spans(
            &title_trunc,
            frame.saturating_mul(100),
            peri_tui_components::shimmer::ShimmerStyle {
                base: sem.text.muted,
                highlight: sem.text.muted,
                // 只变化字重，不引入更亮或更暗的字色。
                truecolor: false,
                animated: !env.reduced_motion,
            },
        );
        spans.extend(title.into_iter().map(|mut span| {
            span.style = span.style.remove_modifier(Modifier::DIM);
            span
        }));
    } else {
        spans.push(Span::styled(
            title_trunc,
            Style::default().fg(sem.text.muted),
        ));
    }
    if !failed_suffix.is_empty() {
        spans.push(Span::styled(
            failed_suffix,
            Style::default().fg(sem.status.error),
        ));
    }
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
