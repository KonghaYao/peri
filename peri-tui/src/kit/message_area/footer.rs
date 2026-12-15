use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use super::footer_kanban::KanbanFooterTargetLine;
use super::selection::WrappedLineInfo;
use crate::components::spinner::verb;
use crate::components::spinner::{SpinnerMode, SpinnerState};
use crate::i18n;
use crate::kit::kanban_snapshot::KanbanPanelState;
use fluent_bundle::FluentValue;
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::button::{
    ButtonChrome, ButtonSpec, ButtonState, ButtonTone, button_visual,
};
use peri_tui_components::spinner::Spinner;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::style::{Color, Modifier, Style};
use ratatui_kit::ratatui::text::{Line, Span};

/// Fixed viewport chrome shared by both timeline surfaces.
pub(crate) fn new_output_line(
    grid: super::grid::GridSpec,
    unicode: bool,
    color: Color,
) -> Line<'static> {
    let arrow = if unicode { "↓" } else { "v" };
    Line::from(vec![
        Span::raw(" ".repeat(grid.first_prefix_width())),
        Span::styled(
            format!("{arrow} {}", i18n::tr("msg-new-output")),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
    ])
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TodoStatus {
    InProgress,
    Completed,
    Pending,
}

#[derive(Debug, Clone)]
pub struct TodoItem {
    pub status: TodoStatus,
    pub content: String,
}

pub(crate) fn hash_todo_items(items: &[TodoItem]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for item in items {
        item.status.hash(&mut hasher);
        item.content.hash(&mut hasher);
    }
    hasher.finish()
}

pub(super) fn render_todo_lines(items: &[TodoItem]) -> Vec<Line<'static>> {
    let sem = THEME_ATOM.state().read().semantic;
    let mut lines = Vec::new();
    for item in items {
        let (icon, icon_color, text_color, crossed) = match item.status {
            TodoStatus::InProgress => ("◼", sem.accent, sem.text.primary, false),
            TodoStatus::Completed => ("✔", sem.status.success, sem.text.muted, true),
            TodoStatus::Pending => ("◻", sem.text.muted, sem.text.muted, false),
        };
        let prefix_style = Style::default().fg(icon_color).add_modifier(Modifier::BOLD);
        let mut text_style = Style::default().fg(text_color);
        if crossed {
            text_style = text_style.add_modifier(Modifier::CROSSED_OUT);
        }
        let prefix = Span::styled(format!("  {}  ", icon), prefix_style);
        let mut content = item.content.clone();
        if item.status == TodoStatus::Pending {
            content.push_str(&i18n::tr("msg-todo-available"));
        }
        let text = Span::styled(content, text_style);
        lines.push(Line::from(vec![prefix, text]));
    }
    for _ in 0..1 {
        lines.push(Line::from(""));
    }
    lines
}

// ── footer 行构建 ─────────────────────────────────────────────────────────

/// idle 态静止图标行：固定第一帧（不参与动画），muted 色，附带默认 verb。
///
/// spinner 组件常驻——active 时动画转动，inactive 时以此占位，永不 hidden。
/// [Why 固定帧] render_to_lines 的帧由壁钟纯计算（Idle 态也会转），
/// inactive 应静止，故固定传帧序号 0，而不是复用动画路径。
/// [Why 带 verb] 历史会话恢复等场景没有耗时 summary，若只显示图标会显得
/// 突兀（只有符号没有文字），附带一句默认成语占位，与 loading 行视觉一致。
pub(super) fn render_idle_spinner_line(color: Color, verb: &str) -> Line<'static> {
    Spinner::new(crate::components::spinner::animation::BRAILLE_FRAMES, 0)
        .icon_style(Style::default().fg(color))
        .text(Line::from(Span::styled(
            verb.to_string(),
            Style::default().fg(color),
        )))
        .line()
}

/// keepgoing 按钮在 footer 行内的布局信息（供 MessageArea 计算屏幕点击区域）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct KeepGoingLayout {
    /// 按钮所在行在 footer_lines 中的索引（spinner/summary 行）。
    pub(super) line_index: usize,
    /// 按钮起始列（行内，按显示宽度计）。
    pub(super) start_col: u16,
    /// 按钮显示宽度（列）。
    pub(super) width: u16,
}

/// footer 主体：Coordinator 激活时看板摘要优先占用原 todo 行，否则沿用 todo/idle。
#[derive(Debug, Clone, Copy)]
pub(super) enum FooterBody<'a> {
    Kanban(&'a KanbanPanelState),
    Todo(&'a [TodoItem]),
    Idle,
    Empty,
}

pub(super) fn footer_body<'a>(
    coordinator_active: bool,
    todo_items: &'a [TodoItem],
    kanban_state: &'a KanbanPanelState,
    is_loading: bool,
    has_summary: bool,
) -> FooterBody<'a> {
    if coordinator_active {
        FooterBody::Kanban(kanban_state)
    } else if !todo_items.is_empty() {
        FooterBody::Todo(todo_items)
    } else if is_loading || has_summary {
        FooterBody::Empty
    } else {
        FooterBody::Idle
    }
}

/// 消息区吸底跟随锚点：`visual_rows` 是跟随态的可滚动高度，`content_rows` 是
/// 锚点内容底（不含滚动 padding，供新输出指示器判定）。
///
/// 看板 footer 存在时只把 Kanban 块之前的 footer 前缀计入锚点（core + 前缀），
/// 不把 padding 计入锚点：padding 属于完整内容末尾，计入会把看板首行拉进跟随视口。
/// 无看板 footer 时 `visual_rows` 沿用完整总高度，与非 Coordinator 路径一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FollowAnchor {
    pub(super) visual_rows: usize,
    pub(super) content_rows: usize,
}

/// 计算吸底跟随锚点。`kanban_start_line` 是看板块首行（含其前置空行）在
/// `footer_lines` 中的逻辑行索引；`None` 表示当前 footer 不是看板 body。
pub(super) fn follow_anchor(
    core_rows: usize,
    footer_rows: usize,
    footer_wrap_map: &[WrappedLineInfo],
    kanban_start_line: Option<usize>,
    total_rows: usize,
) -> FollowAnchor {
    let content_rows = match kanban_start_line {
        Some(0) => core_rows,
        Some(start) => {
            let prefix_rows = footer_wrap_map
                .get(start - 1)
                .map_or(0, |entry| entry.visual_end);
            core_rows.saturating_add(prefix_rows)
        }
        None => core_rows.saturating_add(footer_rows),
    };
    let visual_rows = if kanban_start_line.is_some() {
        content_rows
    } else {
        total_rows
    };
    FollowAnchor {
        visual_rows,
        content_rows,
    }
}

/// footer 看板块：先留一行空行与上方 spinner/耗时行分开，再渲染摘要。
/// 摘要不设固定行数上限，随内容自然展开并由消息区滚动承载。
/// 返回逐行点击目标；`line_index` 已把顶部空行计入。
pub(super) fn push_kanban_lines(
    lines: &mut Vec<Line<'static>>,
    state: &KanbanPanelState,
) -> Vec<KanbanFooterTargetLine> {
    let base = lines.len();
    lines.push(Line::from(""));
    let summary = super::footer_kanban::render_kanban_summary(state);
    let targets = summary
        .targets
        .iter()
        .enumerate()
        .filter_map(|(index, target)| {
            target.clone().map(|target| KanbanFooterTargetLine {
                line_index: base + index + 1,
                target,
            })
        })
        .collect();
    lines.extend(summary.lines);
    targets
}

/// 构建 footer 行 + keepgoing 按钮布局信息 + 看板逐行点击目标。
///
/// `keepgoing_blocked` 为 true 时按钮以禁用样式渲染（防抖中，不可点击）。
/// 返回 `(lines, layout, has_content, kanban_targets, kanban_start_line)`：layout 仅在按钮实际渲染时存在；
/// `has_content` 表示 footer 是否有实质内容（loading / summary / todo / 看板），
/// 供调用方区分"footer 常驻占位"与"真实内容"（如 Welcome 空态判定）；
/// `kanban_start_line` 非空表示当前 footer body 是看板，其值是看板块首行索引。
pub(super) fn build_footer_lines(
    hooks: &mut Hooks,
    is_loading: bool,
    todo_items: &[TodoItem],
    kanban_state: &KanbanPanelState,
    coordinator_active: bool,
    keepgoing_blocked: bool,
    vis_width: u16,
) -> (
    Vec<Line<'static>>,
    Option<KeepGoingLayout>,
    bool,
    Vec<KanbanFooterTargetLine>,
    Option<usize>,
) {
    let theme = THEME_ATOM.state();
    let theme = std::sync::Arc::clone(&theme.read());
    let semantic = theme.semantic;

    let spinner_state = hooks.use_state(|| SpinnerState::new(SpinnerMode::Thinking));
    let load_start = hooks.use_state(|| Option::<Instant>::None);
    let was_loading = hooks.use_state(|| false);
    let summary_elapsed_ms = hooks.use_state(|| 0u64);
    let loading_epoch = hooks.use_atom(&LOADING_EPOCH);
    let last_epoch = hooks.use_state(|| 0u64);
    // idle 占位行的默认 verb：会话期间固定一句成语，避免每次渲染随机闪变。
    let idle_verb = hooks.use_state(|| verb::pick_verb(None));

    let last_reset_counter = hooks.use_state(|| crate::kit::atoms::BRIDGE_RESET_COUNTER.get());
    {
        let current = crate::kit::atoms::BRIDGE_RESET_COUNTER.get();
        // [TRAP] read guard 必须 drop 后再 write——同线程 parking_lot::RwLock read+write 会死锁
        // （deadlock_detection 默认关闭，静默卡死）。先把 read 值 copy 到 owned。
        let prev_counter = *last_reset_counter.read();
        if prev_counter != current {
            *summary_elapsed_ms.write() = 0;
            *last_reset_counter.write() = current;
        }
    }

    {
        let current_epoch = *loading_epoch.read();
        // [TRAP] 同上：read+write 同一 state 不可并存
        let prev_epoch = *last_epoch.read();
        if is_loading && prev_epoch != current_epoch {
            *last_epoch.write() = current_epoch;
            *load_start.write() = Some(peri_time::monotonic_now());
            *spinner_state.write() = SpinnerState::new(SpinnerMode::Thinking);
            *was_loading.write() = true;
        }

        let prev_loading = *was_loading.read();
        if prev_loading != is_loading {
            let mut ls = load_start.write();
            if is_loading {
                if ls.is_none() {
                    *ls = Some(peri_time::monotonic_now());
                    *spinner_state.write() = SpinnerState::new(SpinnerMode::Thinking);
                }
            } else {
                *summary_elapsed_ms.write() = ls.map_or(0, |start| {
                    peri_time::elapsed_since(start).as_millis() as u64
                });
                *ls = None;
            }
            *was_loading.write() = is_loading;
        }
    }

    let has_summary = *summary_elapsed_ms.read() > 0;
    let has_content = is_loading || has_summary || !todo_items.is_empty() || coordinator_active;

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut keepgoing_layout: Option<KeepGoingLayout> = None;
    // footer 常驻：spinner 组件永远渲染在消息区下方（active 动画 / summary / idle 静止图标）。
    // [Why] 无早退——恢复历史（rewind/session new）会清零 summary，若此时 idle 且无 todo，
    // 旧实现提前返回空导致 spinner 组件整体消失（hidden），违背 active/inactive 二态约定。
    lines.push(Line::from(""));
    lines.push(Line::from(""));
    if is_loading {
        let token_count = crate::kit::atoms::SPINNER_TOKEN_COUNT.get();
        let summary = crate::kit::atoms::PREDICTION.state().read().summary.clone();
        lines.extend(spinner_state.read().render_to_lines(
            semantic.accent,
            semantic.text.muted,
            true,
            true,
            token_count,
            summary.as_deref(),
        ));
    } else if has_summary {
        let elapsed =
            crate::components::spinner::animation::format_elapsed(*summary_elapsed_ms.read());
        let summary_text = i18n::tr_args(
            "msg-spinner-brewed",
            &[("duration".to_string(), FluentValue::from(elapsed))],
        );
        let summary_line = Line::from(Span::styled(
            summary_text,
            Style::default().fg(semantic.text.muted),
        ));
        // 防抖期间沿用 muted 反色填充；是否可点击仍由现有 handler 决定。
        let button = button_visual(
            ButtonSpec {
                label: &i18n::tr("msg-keepgoing"),
                chrome: ButtonChrome::Filled,
                tone: if keepgoing_blocked {
                    ButtonTone::Secondary
                } else {
                    ButtonTone::Primary
                },
                state: ButtonState::Normal,
            },
            &theme,
        );
        let btn_span = Span::styled(button.text, button.style);
        let btn_width = btn_span.width() as u16;
        // 右对齐：按钮起始列 = vis_width - btn_width，summary 文本与按钮之间填充空格。
        let start_col = vis_width.saturating_sub(btn_width);
        // [Fix m4] 窄终端下 summary 文本超宽时会与按钮重叠——超宽时跳过按钮渲染。
        let summary_text_width = summary_line.width() as u16;
        if summary_text_width
            .saturating_add(btn_width)
            .saturating_add(1)
            <= vis_width
        {
            keepgoing_layout = Some(KeepGoingLayout {
                line_index: lines.len(),
                start_col,
                width: btn_width,
            });
            let mut line = summary_line;
            let gap = vis_width.saturating_sub(summary_text_width + btn_width);
            line.spans.push(Span::raw(" ".repeat(gap as usize)));
            line.spans.push(btn_span);
            lines.push(line);
        } else {
            tracing::debug!(
                start_col,
                btn_width,
                vis_width,
                "keepgoing: footer line exceeds vis_width, button hidden"
            );
            lines.push(summary_line);
        }
    }
    let mut kanban_targets = Vec::new();
    let mut kanban_start_line = None;
    match footer_body(
        coordinator_active,
        todo_items,
        kanban_state,
        is_loading,
        has_summary,
    ) {
        FooterBody::Kanban(state) => {
            kanban_start_line = Some(lines.len());
            kanban_targets = push_kanban_lines(&mut lines, state);
        }
        FooterBody::Todo(items) => lines.extend(render_todo_lines(items)),
        FooterBody::Idle => {
            // idle：静止图标 + 默认 verb 占位（inactive 态）。todo/summary 存在时本身即为占位内容。
            lines.push(render_idle_spinner_line(
                semantic.text.muted,
                &idle_verb.read(),
            ));
        }
        FooterBody::Empty => {}
    }
    lines.push(Line::from(""));
    (
        lines,
        keepgoing_layout,
        has_content,
        kanban_targets,
        kanban_start_line,
    )
}

#[cfg(test)]
#[path = "footer_test.rs"]
mod tests;

use crate::kit::atoms::LOADING_EPOCH;
