//! Coordinator 激活时的 footer 看板摘要。
//!
//! 数据来自 `KANBAN_PANEL` 已有快照，不额外发请求。loading / 空 / 错 / 禁用与
//! Ready 共用同一入口，保证 footer 在原 todo 行位置始终有明确状态。

use std::collections::HashSet;

use fluent_bundle::FluentValue;
use peri_acp_types::kanban::{KanbanGoal, KanbanItem, KanbanSnapshot, KanbanTask};
use peri_theme::atoms::THEME_ATOM;
use peri_theme::semantic::SemanticTokens;
use ratatui_kit::ratatui::style::{Color, Modifier, Style};
use ratatui_kit::ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::i18n;
use crate::kit::atoms::{KANBAN_FOOTER_COLLAPSED_GOALS, KANBAN_FOOTER_EXPANDED_TASKS};
use crate::kit::kanban_snapshot::KanbanPanelState;

/// footer 是摘要，不替代面板：目标/任务/子项内容行合计超过上限时只保留计数。
/// 常量名沿用历史，现按三者合计计数。
const MAX_TASK_LINES: usize = 8;

const GOAL_INDENT: &str = "";
const TASK_INDENT: &str = "  ";
const ITEM_INDENT: &str = "    ";
const META_INDENT: &str = "  ";

/// 所有状态图标占用同一显示宽度，未知状态补空格对齐。
const ICON_COLUMNS: usize = 1;
const UNKNOWN_ICON: &str = "?";

#[derive(Clone, Copy)]
struct StatusVisual {
    icon: &'static str,
    color: Color,
}

/// 某一行对应的点击目标。终态或没有子内容行不产生目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum KanbanClickTarget {
    Goal(String),
    Task(String),
}

impl KanbanClickTarget {
    /// 点击只翻转对应 id 的展开集合；渲染层保持只读。
    pub(super) fn toggle(&self) {
        match self {
            Self::Goal(id) => {
                let atom = KANBAN_FOOTER_COLLAPSED_GOALS.state();
                let mut collapsed = atom.write();
                if !collapsed.remove(id) {
                    collapsed.insert(id.clone());
                }
            }
            Self::Task(id) => {
                let atom = KANBAN_FOOTER_EXPANDED_TASKS.state();
                let mut expanded = atom.write();
                if !expanded.remove(id) {
                    expanded.insert(id.clone());
                }
            }
        }
    }
}

/// footer 逻辑行索引（相对 footer 首行）与其点击目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct KanbanFooterTargetLine {
    pub(super) line_index: usize,
    pub(super) target: KanbanClickTarget,
}

/// 一次渲染同时产出文本行与逐行点击目标，保证热区与绘制同源。
#[derive(Debug, Default)]
pub(super) struct KanbanSummary {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) targets: Vec<Option<KanbanClickTarget>>,
}

impl KanbanSummary {
    fn push(&mut self, line: Line<'static>, target: Option<KanbanClickTarget>) {
        self.lines.push(line);
        self.targets.push(target);
    }
}

pub(super) fn render_kanban_summary(state: &KanbanPanelState) -> KanbanSummary {
    let goals_atom = KANBAN_FOOTER_COLLAPSED_GOALS.state();
    let tasks_atom = KANBAN_FOOTER_EXPANDED_TASKS.state();
    let collapsed_goals = goals_atom.read().clone();
    let expanded_tasks = tasks_atom.read().clone();
    render_kanban_summary_with(state, &collapsed_goals, &expanded_tasks)
}

fn render_kanban_summary_with(
    state: &KanbanPanelState,
    collapsed_goals: &HashSet<String>,
    expanded_tasks: &HashSet<String>,
) -> KanbanSummary {
    let semantic = THEME_ATOM.state().read().semantic;
    let mut summary = KanbanSummary::default();
    match state {
        KanbanPanelState::Loading => {
            summary.push(meta(i18n::tr("footer-kanban-loading"), semantic), None);
        }
        KanbanPanelState::Disabled => {
            summary.push(meta(i18n::tr("footer-kanban-disabled"), semantic), None);
        }
        KanbanPanelState::Error { message, .. } => {
            summary.push(
                Line::from(Span::styled(
                    i18n::tr_args(
                        "footer-kanban-error",
                        &[("message".to_string(), FluentValue::from(message.clone()))],
                    ),
                    Style::default().fg(semantic.status.warning),
                )),
                None,
            );
        }
        KanbanPanelState::Ready(snapshot) => push_ready(
            &mut summary,
            snapshot,
            semantic,
            collapsed_goals,
            expanded_tasks,
        ),
    }
    summary
}

fn push_ready(
    summary: &mut KanbanSummary,
    snapshot: &KanbanSnapshot,
    semantic: SemanticTokens,
    collapsed_goals: &HashSet<String>,
    expanded_tasks: &HashSet<String>,
) {
    if snapshot.goals.is_empty() {
        summary.push(meta(i18n::tr("footer-kanban-empty"), semantic), None);
        summary.push(meta(i18n::tr("footer-kanban-empty-hint"), semantic), None);
        return;
    }

    let mut content_lines = 0usize;
    let mut hidden_goals = 0usize;
    let mut hidden_tasks = 0usize;
    let mut hidden_items = 0usize;
    for goal in sorted_goals(&snapshot.goals) {
        if content_lines >= MAX_TASK_LINES {
            hidden_goals += 1;
            continue;
        }
        // goal 行可点击：终态 goal 不展开，空任务列表没有可切换内容。
        let goal_target = (!goal_is_terminal(&goal.status) && !goal.tasks.is_empty())
            .then(|| KanbanClickTarget::Goal(goal.id.clone()));
        summary.push(goal_line(goal, semantic), goal_target);
        content_lines += 1;
        // 终态 goal 只保留标题行：其任务与子项都是历史，不再展开。
        if goal_is_terminal(&goal.status) {
            continue;
        }
        // 折叠的 goal 有意隐藏任务列表，不计入 hidden 预算提示。
        if collapsed_goals.contains(&goal.id) {
            continue;
        }
        for task in sorted_tasks(&goal.tasks) {
            if content_lines >= MAX_TASK_LINES {
                // 终态任务默认收起，不算被预算截掉的内容。
                if !task_is_terminal(&task.status) {
                    hidden_tasks += 1;
                }
                continue;
            }
            // task 行可点击：终态任务与空验收项没有可切换内容。
            let task_target = (!task_is_terminal(&task.status) && !task.items.is_empty())
                .then(|| KanbanClickTarget::Task(task.id.clone()));
            summary.push(task_line(task, semantic), task_target);
            content_lines += 1;
            // 终态任务的子项不渲染，也不占预算。
            if task_is_terminal(&task.status) {
                continue;
            }
            // 默认折叠子项；有意隐藏的子项不计入 hidden 预算提示。
            if !expanded_tasks.contains(&task.id) {
                continue;
            }
            for item in sorted_items(&task.items) {
                if content_lines < MAX_TASK_LINES {
                    summary.push(item_line(item, semantic), None);
                    content_lines += 1;
                } else {
                    hidden_items += 1;
                }
            }
        }
    }

    let hidden_total = hidden_goals + hidden_tasks + hidden_items;
    if hidden_total > 0 {
        summary.push(
            meta(
                i18n::tr_args(
                    "footer-kanban-more",
                    &[("count".to_string(), FluentValue::from(hidden_total))],
                ),
                semantic,
            ),
            None,
        );
    }

    let tasks_total = snapshot
        .goals
        .iter()
        .map(|goal| goal.tasks.len())
        .sum::<usize>();
    let running = snapshot
        .goals
        .iter()
        .flat_map(|goal| goal.tasks.iter())
        .filter(|task| matches!(task.status.as_str(), "running" | "verifying"))
        .count();
    let mut counts = i18n::tr_args(
        "footer-kanban-counts",
        &[
            ("goals".to_string(), FluentValue::from(snapshot.goals.len())),
            ("tasks".to_string(), FluentValue::from(tasks_total)),
            ("running".to_string(), FluentValue::from(running)),
        ],
    );
    // 提示并入统计行，不新增内容行；没有可点击行时不提示，避免噪音。
    if summary.targets.iter().any(Option::is_some) {
        counts.push_str(" · ");
        counts.push_str(&i18n::tr("footer-kanban-click-hint"));
    }
    summary.push(meta(counts, semantic), None);
}

fn goal_line(goal: &KanbanGoal, semantic: SemanticTokens) -> Line<'static> {
    let visual = goal_visual(&goal.status, semantic);
    Line::from(vec![
        icon_span(GOAL_INDENT, visual),
        Span::styled(
            i18n::tr_args(
                "footer-kanban-goal",
                &[("title".to_string(), FluentValue::from(goal.title.clone()))],
            ),
            Style::default()
                .fg(visual.color)
                .add_modifier(Modifier::BOLD),
        ),
    ])
}

fn task_line(task: &KanbanTask, semantic: SemanticTokens) -> Line<'static> {
    let visual = task_visual(&task.status, semantic);
    Line::from(vec![
        icon_span(TASK_INDENT, visual),
        Span::styled(
            i18n::tr_args(
                "footer-kanban-task",
                &[("title".to_string(), FluentValue::from(task.title.clone()))],
            ),
            Style::default().fg(visual.color),
        ),
    ])
}

fn item_line(item: &KanbanItem, semantic: SemanticTokens) -> Line<'static> {
    let visual = item_visual(&item.status, semantic);
    Line::from(vec![
        icon_span(ITEM_INDENT, visual),
        Span::styled(item.text.clone(), Style::default().fg(visual.color)),
    ])
}

fn icon_span(indent: &str, visual: StatusVisual) -> Span<'static> {
    Span::styled(
        format!("{indent}{} ", icon_cell(visual.icon)),
        Style::default()
            .fg(visual.color)
            .add_modifier(Modifier::BOLD),
    )
}

/// 未知图标也补到统一列宽；宽度由项目统一的 unicode 显示宽度计算。
fn icon_cell(icon: &str) -> String {
    let pad = ICON_COLUMNS.saturating_sub(icon.width());
    format!("{icon}{}", " ".repeat(pad))
}

fn meta(text: String, semantic: SemanticTokens) -> Line<'static> {
    Line::from(Span::styled(
        format!("{META_INDENT}{text}"),
        Style::default().fg(semantic.text.muted),
    ))
}

fn goal_visual(status: &str, semantic: SemanticTokens) -> StatusVisual {
    match status {
        "active" => visual("●", semantic.accent),
        "paused" => visual("◐", semantic.status.warning),
        "done" => visual("✓", semantic.text.dim),
        "cancelled" => visual("✗", semantic.text.dim),
        _ => unknown_visual(semantic),
    }
}

fn task_visual(status: &str, semantic: SemanticTokens) -> StatusVisual {
    match status {
        "pending" => visual("○", semantic.text.primary),
        "ready" => visual("◎", semantic.text.primary),
        "running" => visual("●", semantic.accent),
        "blocked" => visual("▲", semantic.status.warning),
        "verifying" => visual("◐", semantic.accent),
        "failed" => visual("✗", semantic.status.error),
        "done" => visual("✓", semantic.text.dim),
        "cancelled" => visual("✗", semantic.text.dim),
        _ => unknown_visual(semantic),
    }
}

fn item_visual(status: &str, semantic: SemanticTokens) -> StatusVisual {
    match status {
        "pending" => visual("○", semantic.text.primary),
        "in_progress" => visual("●", semantic.accent),
        "done" => visual("✓", semantic.text.dim),
        "skipped" => visual("✗", semantic.text.dim),
        _ => unknown_visual(semantic),
    }
}

fn visual(icon: &'static str, color: Color) -> StatusVisual {
    StatusVisual { icon, color }
}

fn unknown_visual(semantic: SemanticTokens) -> StatusVisual {
    visual(UNKNOWN_ICON, semantic.text.primary)
}

fn task_is_terminal(status: &str) -> bool {
    matches!(status, "done" | "cancelled")
}

fn goal_is_terminal(status: &str) -> bool {
    matches!(status, "done" | "cancelled")
}

/// `sort_by_key` 是稳定排序：同 rank 保留快照输入顺序。
fn sorted_goals(goals: &[KanbanGoal]) -> Vec<&KanbanGoal> {
    let mut goals: Vec<&KanbanGoal> = goals.iter().collect();
    goals.sort_by_key(|goal| goal_rank(&goal.status));
    goals
}

fn sorted_tasks(tasks: &[KanbanTask]) -> Vec<&KanbanTask> {
    let mut tasks: Vec<&KanbanTask> = tasks.iter().collect();
    tasks.sort_by_key(|task| task_rank(&task.status));
    tasks
}

fn sorted_items(items: &[KanbanItem]) -> Vec<&KanbanItem> {
    let mut items: Vec<&KanbanItem> = items.iter().collect();
    items.sort_by_key(|item| item_rank(&item.status));
    items
}

// 未知状态按未完成处理，排在 done/cancelled 之前。
fn goal_rank(status: &str) -> u8 {
    match status {
        "active" => 0,
        "paused" => 1,
        "done" => 3,
        "cancelled" => 4,
        _ => 2,
    }
}

fn task_rank(status: &str) -> u8 {
    match status {
        "running" => 0,
        "verifying" => 1,
        "blocked" => 2,
        "ready" => 3,
        "pending" => 4,
        "failed" => 6,
        "done" => 7,
        "cancelled" => 8,
        _ => 5,
    }
}

fn item_rank(status: &str) -> u8 {
    match status {
        "in_progress" => 0,
        "pending" => 1,
        "done" => 3,
        "skipped" => 4,
        _ => 2,
    }
}

#[cfg(test)]
#[path = "footer_kanban_test.rs"]
mod tests;
