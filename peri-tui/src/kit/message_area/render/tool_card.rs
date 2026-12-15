use crate::i18n;
use crate::kit::entry_render_cache::{EntryRenderOptions, RenderEnv};
use crate::kit::message_area::grid::{Breakpoint, GridSpec};
use crate::kit::tui_render_unit::{
    FoldState, TuiDiffBlock, TuiHunkLineKind, TuiShellPresentation, TuiTodoChangeKind,
    TuiTodoPresentation, TuiToolCard, TuiToolPresentation,
};

use ratatui_kit::ratatui::style::{Modifier, Style};
use ratatui_kit::ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::helpers::diff_change_summary;
use super::{ImageLineInfo, InlineImagePlacement};

/// 工具输出展开的最大行数（与历史 expanded 行为一致）。
const TOOL_OUTPUT_MAX_LINES: usize = 4;

/// §6.4 Tool activity：compact 行，不是重型 card。
///
/// - 首行 `[outer][留空][◐|✓|×][gap]{Verb}`（单 bold 锚点）`{summary}` 加
///   suffix 与 duration 三档——状态符号占过程区左缘标记列（§3）；进入/退出
///   台阶由入口包装统一插入（§6）。
/// - 续行 `[outer][留空][│][gap]{内容}`：与首行标签同列（§4/§5）。
/// - 工具标题和时长使用 muted，摘要和纯文本输出用过程正文灰；保留语法、diff 与错误配色。
/// - error：× + status.error 符号色 + 明确错误词（`— Failed`），正文不整块染红。
/// - 默认 Collapsed：running / completed / error 都只有单行 header；展开后
///   completed 输出 ≤4 行，Bash 展开显示 `$ command` + 分隔线 + 输出。
/// - Shell presentation 例外：header 只放工具链，完整命令作为常驻第二行，
///   展开后直接接输出，不再重复命令。
pub(super) fn render_tool_card_lines(
    env: &RenderEnv,
    data: &TuiToolCard,
    grid: &GridSpec,
    options: EntryRenderOptions,
) -> (
    Vec<Line<'static>>,
    Vec<ImageLineInfo>,
    Vec<super::ImageAnchor>,
) {
    let plan = project_tool_render_plan(env, data, grid);
    let resolved = resolve_tool_render_plan(data, plan);
    let mut image_lines = Vec::new();
    let mut image_anchors = Vec::new();
    let lines = render_tool_plan(
        env,
        data,
        resolved,
        grid,
        options,
        &mut image_lines,
        &mut image_anchors,
    );
    (lines, image_lines, image_anchors)
}

/// Presentation 只投影 header/detail 候选内容；状态、fold、prefix 与时长由
/// `resolve_tool_render_plan` / `render_tool_plan` 的统一路径消费。
struct ToolRenderPlan {
    label: String,
    summary: String,
    completed_suffix: String,
    hide_completed_summary_when_expanded: bool,
    /// 不受折叠状态影响的续行（Shell 的完整命令）。
    always_visible_details: Vec<Line<'static>>,
    running_details: Vec<Line<'static>>,
    completed_details: Vec<Line<'static>>,
    error_details: Vec<Line<'static>>,
}

struct ResolvedToolRenderPlan {
    label: String,
    summary: String,
    suffix: String,
    always_visible_details: Vec<Line<'static>>,
    details: Vec<Line<'static>>,
}

fn project_tool_render_plan(
    env: &RenderEnv,
    data: &TuiToolCard,
    grid: &GridSpec,
) -> ToolRenderPlan {
    match &data.presentation {
        TuiToolPresentation::Generic => project_generic_tool(env, data, grid),
        TuiToolPresentation::Skill(skill) => project_skill_tool(env, &skill.name),
        TuiToolPresentation::Todo(todo) => project_todo_tool(env, data, todo, grid),
        TuiToolPresentation::Shell(shell) => project_shell_tool(env, data, shell, grid),
    }
}

/// 语义复制与视觉 header 共用同一投影，避免 presentation 文案双重实现。
pub(super) fn projected_tool_header_text(
    env: &RenderEnv,
    data: &TuiToolCard,
    grid: &GridSpec,
) -> String {
    let plan = resolve_tool_render_plan(data, project_tool_render_plan(env, data, grid));
    let mut text = plan.label;
    if !plan.summary.is_empty() {
        text.push(' ');
        text.push_str(&plan.summary);
    }
    text.push_str(&plan.suffix);
    if data.is_error {
        text.push_str(" \u{2014} ");
        text.push_str(&i18n::tr("msg-status-failed"));
    }
    // Shell 的完整命令是常驻可见内容；语义复制不能只剩工具链。
    if let TuiToolPresentation::Shell(shell) = &data.presentation {
        text.push('\n');
        text.push_str("$ ");
        text.push_str(&shell.command);
    }
    text
}

/// 生命周期只在此处解析一次：presentation 提供候选内容，统一路径选择当前状态
/// 对应的 suffix/detail，并处理展开态 header 摘要。
fn resolve_tool_render_plan(data: &TuiToolCard, plan: ToolRenderPlan) -> ResolvedToolRenderPlan {
    let ToolRenderPlan {
        label,
        mut summary,
        completed_suffix,
        hide_completed_summary_when_expanded,
        always_visible_details,
        running_details,
        completed_details,
        error_details,
    } = plan;
    if hide_completed_summary_when_expanded
        && !data.is_running
        && !data.is_error
        && data.fold == FoldState::Expanded
    {
        summary.clear();
    }
    let (suffix, details) = if data.is_running {
        (String::new(), running_details)
    } else if data.is_error {
        (String::new(), error_details)
    } else {
        (completed_suffix, completed_details)
    };
    ResolvedToolRenderPlan {
        label,
        summary,
        suffix,
        always_visible_details,
        details,
    }
}

/// 工具卡片的唯一结构 renderer。所有 presentation 共用同一条状态与折叠路径：
/// header 恒可见；Shell 的完整命令是 always-visible 续行；Collapsed 不消费折叠
/// detail；Preview/Expanded 消费解析后的 detail。
fn render_tool_plan(
    env: &RenderEnv,
    data: &TuiToolCard,
    plan: ResolvedToolRenderPlan,
    grid: &GridSpec,
    options: EntryRenderOptions,
    image_lines: &mut Vec<ImageLineInfo>,
    image_anchors: &mut Vec<super::ImageAnchor>,
) -> Vec<Line<'static>> {
    let sem = env.theme.semantic;
    let (status_symbol, symbol_color) =
        super::helpers::status_symbol_and_color(env, data.is_running, data.is_error);
    let symbol = if !data.is_running && !data.is_error && data.fold == FoldState::Expanded {
        super::helpers::sym(env).expanded.to_string()
    } else {
        status_symbol
    };
    let mut spans =
        super::helpers::process_first_prefix(env, grid, &symbol, Style::default().fg(symbol_color));
    if data.is_error {
        // 错误符号恒在前缀的倒数第二位（末位是 gap）——窄屏首行前缀把符号位
        // 退化为 bullet，错误态换回显式错误符号（§15 error 永不隐藏）。
        let symbol_span = spans.len().saturating_sub(2);
        spans[symbol_span] = Span::styled(
            super::helpers::sym(env).error,
            Style::default().fg(symbol_color),
        );
    }
    let label =
        crate::truncate::truncate_to_width(&plan.label, grid.process_content_width().max(1));
    let label_width = label.width();
    spans.push(Span::styled(
        label,
        Style::default()
            .fg(sem.text.muted)
            .add_modifier(Modifier::BOLD),
    ));

    let error_word =
        if data.is_error && grid.process_content_width() > label_width.saturating_add(2) {
            format!(" \u{2014} {}", i18n::tr("msg-status-failed"))
        } else {
            String::new()
        };
    let fixed_width = error_word.width() + plan.suffix.width() + 2;
    let used_width = label_width;
    let budget = grid
        .process_content_width()
        .saturating_sub(used_width + fixed_width)
        .max(1);
    let summary = crate::truncate::truncate_to_width(&plan.summary, budget);
    if !summary.is_empty() {
        spans.push(Span::styled(
            format!(" {summary}"),
            Style::default().fg(super::process_body_color(&sem.text)),
        ));
    }
    if !plan.suffix.is_empty() {
        spans.push(Span::styled(
            plan.suffix,
            Style::default().fg(sem.text.muted),
        ));
    }
    if !error_word.is_empty() {
        spans.push(Span::styled(
            error_word,
            Style::default()
                .fg(sem.status.error)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let duration_text = super::helpers::tool_duration(data, env);
    // 正文裁剪先于 gutter 放置（helpers `fit_summary_to_content` 的调用约定）：
    // 裁剪会改变行宽，`used` 必须在裁剪后重算，duration 才落在带右缘。
    super::helpers::fit_summary_to_content(&mut spans, grid);
    let used: usize = spans.iter().map(|span| span.content.width()).sum();
    if let Some(meta) = duration_text.as_deref().and_then(|duration| {
        super::helpers::place_meta(grid, used, duration, Style::default().fg(sem.text.muted))
    }) {
        spans.extend(meta);
    }

    let mut lines = vec![Line::from(spans)];
    for detail in plan.always_visible_details {
        let mut spans = super::helpers::process_cont_prefix(grid, sem.accents.tool);
        spans.extend(detail.spans);
        lines.push(Line::from(spans));
    }
    // 工具返回的图片属于结果本身：错误卡片同样展示（错误文本只占错误 preview 行）。
    push_tool_image_lines(
        env,
        data,
        grid,
        options,
        &mut lines,
        image_lines,
        image_anchors,
    );
    if data.is_error {
        if data.fold != FoldState::Collapsed {
            let width = grid.process_content_width();
            for text in super::error::preview_lines(&data.output_summary, width, 2) {
                let mut spans = super::helpers::process_cont_prefix(grid, sem.accents.tool);
                spans.push(Span::styled(text, Style::default().fg(sem.status.error)));
                lines.push(Line::from(spans));
            }
        }
        return lines;
    }
    if data.fold != FoldState::Collapsed {
        for detail in plan.details {
            let mut spans = super::helpers::process_cont_prefix(grid, sem.accents.tool);
            spans.extend(detail.spans);
            lines.push(Line::from(spans));
        }
    }
    lines
}

/// 工具结果图片：在输出区之后插入像素占位行（折叠状态不影响——工具返回的
/// 图片是 agent 回复的一部分，默认折叠也必须可见）。
///
/// 预算：单图 `single_image_rows(H)` 行、合计 `group_image_rows(H)` 行、最多
/// [`TOOL_IMAGE_MAX`] 张。编码中不占行（展开输出里已有 `[image: mime]` 文本）；
/// 编码失败、超出数量/行预算、以及服务端展示预算省略的图片降级为 meta 行。
fn push_tool_image_lines(
    env: &RenderEnv,
    data: &TuiToolCard,
    grid: &GridSpec,
    options: EntryRenderOptions,
    lines: &mut Vec<Line<'static>>,
    image_lines: &mut Vec<ImageLineInfo>,
    image_anchors: &mut Vec<super::ImageAnchor>,
) {
    use crate::kit::image_view::{Budget, ImageSource};
    use crate::kit::inline_image::TOOL_IMAGE_MAX;

    if !options.inline_images || (data.images.is_empty() && data.images_omitted == 0) {
        return;
    }
    let sem = env.theme.semantic;
    let cols = u16::try_from(grid.process_content_width()).unwrap_or(u16::MAX);
    let prefix = u16::try_from(grid.process_prefix_width()).unwrap_or(u16::MAX);
    let budget = Budget::new(
        cols,
        crate::kit::inline_image::single_image_rows(options.image_area_height),
    );
    let mut rows_left = crate::kit::inline_image::group_image_rows(options.image_area_height);
    // 无图形协议 / 缺单元格尺寸：`request` 不会登记编码，`lookup` 永远查不到
    // Ready——编码标签会永久停留。这里给终态（不可点的 meta 行），不假装编码中。
    let graphics_available = {
        let caps = env.caps;
        crate::kit::image_preview::protocol_available(
            &caps,
            crate::kit::image_preview::cell_pixel_size(),
        )
    };
    for (index, id) in data.images.iter().enumerate() {
        let anchor_start = lines.len();
        let source = ImageSource::Uploaded(*id);
        if index < TOOL_IMAGE_MAX {
            let looked = crate::kit::image_view::lookup(&source, budget);
            if let Some(placement) = looked.as_ref()
                && placement.rows > 0
                && placement.rows <= rows_left
            {
                let logical_idx = lines.len();
                for _ in 0..placement.rows {
                    lines.push(super::helpers::prefixed_cont_line(
                        grid,
                        sem.text.secondary,
                        Line::default(),
                    ));
                }
                image_lines.push(ImageLineInfo {
                    logical_idx,
                    image_ordinal: index,
                    // 内联像素图没有 meta 语义：路径/大小留空。
                    path: String::new(),
                    managed: false,
                    size_text: String::new(),
                    inline: Some(InlineImagePlacement {
                        pixels: placement.pixels,
                        cols: placement.cols,
                        rows: placement.rows,
                        x_offset: prefix.saturating_add(placement.x_offset),
                        image: Some(std::sync::Arc::clone(&placement.image)),
                        label: None,
                        source: crate::kit::image_viewer::ViewerSourceId::Uploaded(*id),
                    }),
                });
                image_anchors.push(super::ImageAnchor {
                    logical_idx: anchor_start,
                    logical_rows: usize::from(placement.rows),
                });
                rows_left = rows_left.saturating_sub(placement.rows);
                continue;
            }
            if crate::kit::image_view::upload_available(*id)
                && !crate::kit::image_view::failed(&source, budget)
                && graphics_available
                && rows_left > 0
            {
                // 有源但当前帧不可画：编码中显示「编码中」，行预算不足显示超预算
                // 标签。都只占 1 行、保留打开动作，图片就绪后原位换成像素行。
                // 行预算用尽（0 行）时让位给硬上限：降级 meta 行，不再挤入标签。
                let text = if looked.is_some() {
                    i18n::tr_args(
                        "tool-image-over-budget",
                        &[
                            (
                                "index".to_string(),
                                fluent_bundle::FluentValue::from((index + 1) as u64),
                            ),
                            (
                                "mime".to_string(),
                                fluent_bundle::FluentValue::from(id.media.mime()),
                            ),
                        ],
                    )
                } else {
                    i18n::tr_args(
                        "tool-image-encoding",
                        &[(
                            "index".to_string(),
                            fluent_bundle::FluentValue::from((index + 1) as u64),
                        )],
                    )
                };
                let logical_idx = lines.len();
                lines.push(super::helpers::process_prefixed_cont_line(
                    grid,
                    sem.accents.tool,
                    Line::from(Span::styled(
                        crate::truncate::truncate_to_width(&text, grid.process_content_width()),
                        Style::default().fg(sem.text.dim),
                    )),
                ));
                image_lines.push(ImageLineInfo {
                    logical_idx,
                    image_ordinal: index,
                    path: String::new(),
                    managed: false,
                    size_text: String::new(),
                    inline: Some(InlineImagePlacement::status_label(
                        cols,
                        prefix,
                        text,
                        crate::kit::image_viewer::ViewerSourceId::Uploaded(*id),
                    )),
                });
                image_anchors.push(super::ImageAnchor {
                    logical_idx: anchor_start,
                    logical_rows: 1,
                });
                rows_left = rows_left.saturating_sub(1);
                continue;
            }
        }
        // 终态 meta 行：无图形协议（查看器同样无像素可画）与失败/缺载荷/超数量
        // 上限共用同一不可点形态，只换文案。无图形协议是稳定终态——不会等成
        // 「编码中」。
        let no_graphics = !graphics_available
            && index < TOOL_IMAGE_MAX
            && crate::kit::image_view::upload_available(*id)
            && !crate::kit::image_view::failed(&source, budget);
        let mut spans = super::helpers::process_cont_prefix(grid, sem.accents.tool);
        spans.push(Span::styled(
            if no_graphics {
                i18n::tr_args(
                    "tool-image-no-graphics",
                    &[
                        (
                            "index".to_string(),
                            fluent_bundle::FluentValue::from((index + 1) as u64),
                        ),
                        (
                            "mime".to_string(),
                            fluent_bundle::FluentValue::from(id.media.mime()),
                        ),
                    ],
                )
            } else {
                i18n::tr_args(
                    "tool-image-meta",
                    &[
                        (
                            "index".to_string(),
                            fluent_bundle::FluentValue::from((index + 1) as u64),
                        ),
                        (
                            "mime".to_string(),
                            fluent_bundle::FluentValue::from(id.media.mime()),
                        ),
                    ],
                )
            },
            Style::default().fg(sem.text.dim),
        ));
        lines.push(Line::from(spans));
        image_anchors.push(super::ImageAnchor {
            logical_idx: anchor_start,
            logical_rows: 1,
        });
    }
    if data.images_omitted > 0 {
        let mut spans = super::helpers::process_cont_prefix(grid, sem.accents.tool);
        spans.push(Span::styled(
            i18n::tr_args(
                "tool-image-omitted",
                &[(
                    "count".to_string(),
                    fluent_bundle::FluentValue::from(u64::from(data.images_omitted)),
                )],
            ),
            Style::default().fg(sem.text.dim),
        ));
        lines.push(Line::from(spans));
    }
}

fn project_skill_tool(env: &RenderEnv, name: &str) -> ToolRenderPlan {
    let running_details = vec![Line::from(Span::styled(
        i18n::tr("msg-status-loading"),
        Style::default().fg(env.theme.semantic.text.muted),
    ))];
    ToolRenderPlan {
        label: format!("Skill ({name})"),
        summary: String::new(),
        completed_suffix: String::new(),
        hide_completed_summary_when_expanded: false,
        always_visible_details: Vec::new(),
        running_details,
        completed_details: Vec::new(),
        error_details: Vec::new(),
    }
}

fn project_todo_tool(
    env: &RenderEnv,
    data: &TuiToolCard,
    todo: &TuiTodoPresentation,
    grid: &GridSpec,
) -> ToolRenderPlan {
    let sem = env.theme.semantic;
    const TODO_DETAIL_PREFIX_WIDTH: usize = 2;
    let detail_width = grid.process_content_width().max(1);
    let label = format!("TodoUpdate ({}/{})", todo.completed_count, todo.total_count);
    let completed_details: Vec<Line<'static>> = todo
        .changes
        .iter()
        .map(|change| {
            let symbols = super::helpers::sym(env);
            let (icon, color) = match change.kind {
                TuiTodoChangeKind::Completed => (symbols.success, sem.status.success),
                TuiTodoChangeKind::Added => ("+", sem.status.success),
                TuiTodoChangeKind::Removed => ("-", sem.text.muted),
                TuiTodoChangeKind::Started => (symbols.todo_started, sem.status.success),
                TuiTodoChangeKind::Reopened => (symbols.todo_reopened, sem.status.success),
                TuiTodoChangeKind::ActiveFormUpdated => (symbols.todo_edited, sem.status.success),
            };
            if detail_width <= TODO_DETAIL_PREFIX_WIDTH {
                return Line::from(Span::styled(
                    crate::truncate::truncate_to_width(icon, detail_width),
                    Style::default().fg(color),
                ));
            }
            let content_width = detail_width - TODO_DETAIL_PREFIX_WIDTH;
            Line::from(vec![
                Span::styled(format!("{icon} "), Style::default().fg(color)),
                Span::styled(
                    crate::truncate::truncate_to_width(&change.content, content_width),
                    Style::default().fg(sem.text.muted),
                ),
            ])
        })
        .collect();
    let error_details = vec![Line::from(Span::styled(
        crate::truncate::truncate_to_width(&data.output_summary, detail_width),
        Style::default().fg(sem.text.muted),
    ))];
    ToolRenderPlan {
        label,
        summary: String::new(),
        completed_suffix: String::new(),
        hide_completed_summary_when_expanded: false,
        always_visible_details: Vec::new(),
        running_details: completed_details.clone(),
        completed_details,
        error_details,
    }
}

fn project_shell_tool(
    env: &RenderEnv,
    data: &TuiToolCard,
    shell: &TuiShellPresentation,
    grid: &GridSpec,
) -> ToolRenderPlan {
    let sem = env.theme.semantic;
    let content = grid.process_content_width();
    // 空行（如 heredoc 正文）也是命令内容：保留并计入行数上限。
    let command_lines: Vec<&str> = shell.command.lines().collect();
    let shown = command_lines
        .len()
        .min(crate::kit::shell_summary::MAX_COMMAND_LINES);
    let mut always_visible_details = Vec::with_capacity(shown + 1);
    for (index, line) in command_lines.iter().take(shown).enumerate() {
        let prompt = if index == 0 { "$ " } else { "> " };
        let text = if line.trim().is_empty() {
            prompt.trim_end().to_string()
        } else {
            format!("{prompt}{}", line.trim_end())
        };
        // 整行（含提示符）按内容宽度裁剪，避免窄布局越界。
        always_visible_details.push(Line::from(Span::styled(
            crate::truncate::truncate_to_width(&text, content),
            Style::default().fg(sem.syntax.command),
        )));
    }
    if command_lines.len() > shown {
        let indicator = format!("\u{2026} +{} lines", command_lines.len() - shown);
        always_visible_details.push(Line::from(Span::styled(
            crate::truncate::truncate_to_width(&indicator, content),
            Style::default().fg(sem.text.dim),
        )));
    }

    let max_lines = if matches!(grid.bp, Breakpoint::Compact | Breakpoint::Narrow) {
        2
    } else {
        TOOL_OUTPUT_MAX_LINES
    };
    let output_details = |output: &str, color| {
        super::helpers::compact_output_lines(output, max_lines, content)
            .into_iter()
            .map(|line| Line::from(Span::styled(line, Style::default().fg(color))))
            .collect::<Vec<_>>()
    };
    let mut completed_details = Vec::new();
    if let Some(diff) = &data.diff {
        completed_details.extend(render_diff_lines(env, diff, grid));
    } else if !data.output_summary.is_empty() {
        completed_details.push(divider_fill_line(env, grid));
        completed_details.extend(output_details(
            &data.output_summary,
            super::process_body_color(&sem.text),
        ));
    }

    ToolRenderPlan {
        label: crate::kit::tool_display::format_tool_name(&data.tool_name),
        summary: shell.tool_chain.clone(),
        completed_suffix: completed_header_suffix(data),
        hide_completed_summary_when_expanded: false,
        always_visible_details,
        running_details: Vec::new(),
        completed_details,
        error_details: Vec::new(),
    }
}

fn project_generic_tool(env: &RenderEnv, data: &TuiToolCard, grid: &GridSpec) -> ToolRenderPlan {
    let sem = env.theme.semantic;
    // 展开体都是过程区续行——正文可用宽度 = 过程区预算（§8，右缘不动）。
    let content = grid.process_content_width();
    // builtin 一等工具的模型面名字是 effective name（`mcp__workspace__Bash`）：
    // 按名判定先经 IF-D15 归一 helper 换回原始工具名，未命中回落原样。
    let name = peri_acp_types::builtin_mcp::original_tool_name_of_effective(&data.tool_name)
        .unwrap_or(data.tool_name.as_str());
    let bash = name == "Bash";
    let mut completed_details = Vec::new();
    if bash {
        completed_details.push(Line::from(Span::styled(
            format!(
                "$ {}",
                crate::truncate::truncate_to_width(&data.input_summary, content.saturating_sub(2))
            ),
            Style::default().fg(sem.syntax.command),
        )));
        completed_details.push(divider_fill_line(env, grid));
    }

    let max_lines = if matches!(grid.bp, Breakpoint::Compact | Breakpoint::Narrow) {
        2
    } else {
        TOOL_OUTPUT_MAX_LINES
    };
    let output_details = |output: &str, color| {
        super::helpers::compact_output_lines(output, max_lines, content)
            .into_iter()
            .map(|line| Line::from(Span::styled(line, Style::default().fg(color))))
            .collect::<Vec<_>>()
    };
    if let Some(diff) = &data.diff {
        completed_details.extend(render_diff_lines(env, diff, grid));
    } else if !data.output_summary.is_empty() {
        completed_details.extend(output_details(
            &data.output_summary,
            super::process_body_color(&sem.text),
        ));
    }

    let mut error_details = Vec::new();
    if bash {
        error_details.push(Line::from(Span::styled(
            format!(
                "$ {}",
                crate::truncate::truncate_to_width(&data.input_summary, content.saturating_sub(2))
            ),
            Style::default().fg(sem.syntax.command),
        )));
        error_details.push(divider_fill_line(env, grid));
    }
    if let Some(diff) = &data.diff {
        error_details.extend(render_diff_lines(env, diff, grid));
    } else {
        let output = data.output_summary.replacen(" - Error: ", "\n- Error: ", 1);
        error_details.extend(output_details(&output, sem.status.error));
    }

    ToolRenderPlan {
        label: crate::kit::tool_display::format_tool_name(&data.tool_name),
        summary: data.input_summary.clone(),
        completed_suffix: completed_header_suffix(data),
        hide_completed_summary_when_expanded: bash,
        always_visible_details: Vec::new(),
        running_details: Vec::new(),
        completed_details,
        error_details,
    }
}

/// §6.5 Diff 展开体（G-Diff）：
///
/// ```text
/// src/render.rs  +3 −1              ← header：path（syntax.path）+ 计数（dim）
/// @@ -1,3 +1,4 @@                   ← hunk 头（dim）
///  10   context line                ← 行号 gutter（dim） + 符号 + 正文
///  11 - old line                    ← Del：error fg；Add：success fg
///  11 + new line
/// … +2 more lines                   ← 截断指示（本 hunk 或后续 hunk 的剩余 change）
/// ```
///
/// - insert/delete 同时使用 `+`/`-`、foreground 与低对比背景（surface.sunken），
///   不只靠红绿（§6.5）；
/// - 行号 gutter 使用 dim（不参与正文复制——§9 由语义复制层剥离）；
/// - 窄屏（Compact/Narrow）先隐藏行号列，再硬截断代码（不软换行，§6.5）；
/// - 只展示首个 hunk（§6.5「默认展示首个 hunk」）；剩余 change 行计数进
///   `… +N more lines`。
fn render_diff_lines(env: &RenderEnv, diff: &TuiDiffBlock, grid: &GridSpec) -> Vec<Line<'static>> {
    let sem = env.theme.semantic;
    // diff 行是过程区续行：正文预算用过程区宽度（§8）。
    let content = grid.process_content_width();
    // 行号列宽度（4 位右对齐 + 1 空格）——窄屏先隐藏（§6.5）。
    let show_gutter = !matches!(grid.bp, Breakpoint::Compact | Breakpoint::Narrow);
    let mut lines: Vec<Line<'static>> = Vec::new();

    // header：`{path} {+N} {−M}`（path syntax.path；计数 dim）。
    let (adds, dels) = crate::kit::tui_render_unit::diff_change_counts(diff);
    let mut count_parts = Vec::new();
    if adds > 0 {
        count_parts.push(format!("+{adds}"));
    }
    if dels > 0 {
        count_parts.push(format!("\u{2212}{dels}"));
    }
    let count_text = count_parts.join(" ");
    let mut spans = Vec::new();
    if !diff.path.is_empty() {
        spans.push(Span::styled(
            crate::truncate::truncate_to_width(
                &diff.path,
                content.saturating_sub(count_text.width().min(content)),
            ),
            Style::default().fg(sem.syntax.path),
        ));
    }
    if !count_text.is_empty() {
        if !diff.path.is_empty() {
            spans.push(Span::styled(" ", Style::default()));
        }
        spans.push(Span::styled(
            crate::truncate::truncate_to_width(&count_text, content),
            Style::default().fg(sem.text.dim),
        ));
    }
    lines.push(Line::from(spans));

    // 首个 hunk（§6.5「默认展示首个 hunk」）。
    let Some(hunk) = diff.hunks.first() else {
        return lines;
    };
    // hunk 头（dim）。
    let mut hunk_header = Vec::new();
    hunk_header.push(Span::styled(
        crate::truncate::truncate_to_width(
            &format!("@@ {} {} @@", hunk.old_range, hunk.new_range),
            content,
        ),
        Style::default().fg(sem.text.dim),
    ));
    lines.push(Line::from(hunk_header));

    // change / context 行：gutter（dim）+ `+`/`-` fg + 低对比 bg（sunken）。
    let diff_bg = sem.surface.sunken;
    let gutter_width = 4usize;
    for l in &hunk.lines {
        let (gutter, symbol, fg) = match l.kind {
            TuiHunkLineKind::Add => (l.new_no, "+", sem.status.success),
            TuiHunkLineKind::Del => (l.old_no, "-", sem.status.error),
            TuiHunkLineKind::Context => (l.old_no, " ", sem.text.muted),
        };
        let mut spans = Vec::new();
        if show_gutter {
            let no = gutter
                .map(|n| format!("{n:>gutter_width$}"))
                .unwrap_or_else(|| " ".repeat(gutter_width));
            spans.push(Span::styled(
                no,
                Style::default().fg(sem.text.dim).bg(diff_bg),
            ));
            spans.push(Span::styled(" ", Style::default().bg(diff_bg)));
        }
        let symbol_span = Span::styled(symbol, Style::default().fg(fg).bg(diff_bg));
        spans.push(symbol_span);
        spans.push(Span::styled(" ", Style::default().bg(diff_bg)));
        // 代码不软换行——超宽硬截断（§6.5「窄屏先隐行号再裁切代码」）。
        let used = spans.iter().map(|s| s.content.width()).sum::<usize>();
        let budget = content.saturating_sub(used).max(1);
        let body = crate::truncate::truncate_to_width(&l.text, budget);
        spans.push(Span::styled(
            body,
            Style::default().fg(sem.text.primary).bg(diff_bg),
        ));
        lines.push(Line::from(spans));
    }

    // 截断指示：本 hunk 截断 + 后续 hunk 的剩余 change 行（§6.5 `… +N more lines`）。
    let remaining = hunk.truncated_lines + diff.more_change_lines;
    if remaining > 0 {
        let mut more = Vec::new();
        more.push(Span::styled(
            format!("\u{2026} +{remaining} more lines"),
            Style::default().fg(sem.text.dim),
        ));
        lines.push(Line::from(more));
    }

    lines
}

/// 完成工具头行后缀（历史行为保留）：Read `— N lines`；Glob/Grep `— N matches`；
/// Edit/Write `· +N −M`（只保留 diff 计数——摘要文本含路径，与 header 的
/// `input_summary` 重复，不再拼接）。错误态不加后缀（§6.4）。
///
/// 按名分支先经 IF-D15 归一 helper（effective name → 原始名），未命中回落原样。
pub(super) fn completed_header_suffix(data: &TuiToolCard) -> String {
    if data.output_summary.is_empty() {
        return String::new();
    }
    let name = peri_acp_types::builtin_mcp::original_tool_name_of_effective(&data.tool_name)
        .unwrap_or(data.tool_name.as_str());
    match name {
        "Read" => {
            let total_lines = data
                .output_summary
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count();
            let truncated = data.output_summary.contains("[Output truncated:");
            if truncated {
                format!(" \u{2014} {} lines · truncated", total_lines)
            } else {
                format!(" \u{2014} {} lines", total_lines)
            }
        }
        "Glob" | "Grep" => {
            let total = data
                .output_summary
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count();
            format!(" \u{2014} {} matches", total)
        }
        "Edit" | "Write" => data
            .diff
            .as_ref()
            .and_then(diff_change_summary)
            .map(|s| format!(" \u{b7} {}", s))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// 过程区续行内铺满的 dim 分隔线；统一 renderer 负责添加续行前缀。
fn divider_fill_line(env: &RenderEnv, grid: &GridSpec) -> Line<'static> {
    Line::from(Span::styled(
        "\u{2500}".repeat(grid.process_content_width()),
        Style::default().fg(env.theme.semantic.text.dim),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_detail_respects_extremely_narrow_content_width() {
        let todo = TuiTodoPresentation {
            current_items: Vec::new(),
            changes: vec![crate::kit::tui_render_unit::TuiTodoChange {
                kind: TuiTodoChangeKind::Added,
                content: "task".into(),
            }],
            is_initial: true,
            completed_count: 0,
            total_count: 1,
        };
        let card = TuiToolCard {
            images: Vec::new(),
            images_omitted: 0,
            tool_id: "todo".into(),
            tool_name: "TodoWrite".into(),
            input_summary: String::new(),
            output_summary: String::new(),
            is_error: false,
            is_running: false,
            running_duration_ms: None,
            completed_duration_ms: None,
            diff: None,
            presentation: TuiToolPresentation::Todo(todo.clone()),
            fold: FoldState::Expanded,
            user_modified: false,
            content_hash: 0,
            tool_calls_count: 0,
        };
        for width in [1, 2] {
            let plan = project_todo_tool(
                &RenderEnv::current(),
                &card,
                &todo,
                &GridSpec::with_content(width),
            );
            assert!(plan.completed_details[0].width() <= usize::from(width));
        }
    }
}
