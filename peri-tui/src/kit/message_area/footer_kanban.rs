//! Coordinator 激活时的 footer 看板摘要。
//!
//! 数据来自 `KANBAN_PANEL` 已有快照，不额外发请求。loading / 空 / 错 / 禁用与
//! Ready 共用同一入口，保证 footer 在原 todo 行位置始终有明确状态。

use std::collections::HashSet;

use fluent_bundle::FluentValue;
use peri_acp_types::kanban::{KanbanItem, KanbanSnapshot, KanbanTask};
use peri_theme::atoms::THEME_ATOM;
use peri_theme::semantic::SemanticTokens;
use ratatui_kit::ratatui::style::{Color, Modifier, Style};
use ratatui_kit::ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::i18n;
use crate::kit::atoms::KANBAN_FOOTER_EXPANDED_TASKS;
use crate::kit::kanban_snapshot::KanbanPanelState;

const TASK_INDENT: &str = "";
const ITEM_INDENT: &str = "  ";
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
    Task(String),
}

impl KanbanClickTarget {
    /// 点击只翻转对应 id 的展开集合；渲染层保持只读。
    pub(super) fn toggle(&self) {
        match self {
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
    let tasks_atom = KANBAN_FOOTER_EXPANDED_TASKS.state();
    let expanded_tasks = tasks_atom.read().clone();
    render_kanban_summary_with(state, &expanded_tasks)
}

fn render_kanban_summary_with(
    state: &KanbanPanelState,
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
        KanbanPanelState::Ready(snapshot) => {
            push_ready(&mut summary, snapshot, semantic, expanded_tasks);
        }
    }
    summary
}

fn push_ready(
    summary: &mut KanbanSummary,
    snapshot: &KanbanSnapshot,
    semantic: SemanticTokens,
    expanded_tasks: &HashSet<String>,
) {
    if snapshot.tasks.is_empty() {
        summary.push(meta(i18n::tr("footer-kanban-empty"), semantic), None);
        summary.push(meta(i18n::tr("footer-kanban-empty-hint"), semantic), None);
        return;
    }

    // 摘要不设固定行数上限：全部 task 与已展开子项自然展开，超出视口由消息区滚动承载。
    for task in sorted_tasks(&snapshot.tasks) {
        // task 行可点击：终态任务与空验收项没有可切换内容。
        let task_target = (!task_is_terminal(&task.status) && !task.items.is_empty())
            .then(|| KanbanClickTarget::Task(task.id.clone()));
        summary.push(task_line(task, semantic), task_target);
        // 终态任务只渲染标题行，不展开子项。
        if task_is_terminal(&task.status) {
            continue;
        }
        // 默认折叠子项。
        if !expanded_tasks.contains(&task.id) {
            continue;
        }
        for item in sorted_items(&task.items) {
            summary.push(item_line(item, semantic), None);
        }
    }

    let tasks_total = snapshot.tasks.len();
    let running = snapshot
        .tasks
        .iter()
        .filter(|task| matches!(task.status.as_str(), "running" | "verifying"))
        .count();
    let mut counts = i18n::tr_args(
        "footer-kanban-counts",
        &[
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

fn task_line(task: &KanbanTask, semantic: SemanticTokens) -> Line<'static> {
    let visual = task_visual(&task.status, semantic);
    // 警示放在标题之前，窄屏折行也能先看到；只展示快照事实，不推断线程存活。
    let warning = match task.status.as_str() {
        "running" | "verifying" if task.stale_dispatch => Some(i18n::tr("footer-kanban-stale")),
        "done" => {
            let skipped = task
                .items
                .iter()
                .filter(|item| item.status == "skipped")
                .count();
            (skipped > 0).then(|| {
                i18n::tr_args(
                    "footer-kanban-skipped",
                    &[
                        ("count".to_string(), FluentValue::from(skipped)),
                        ("total".to_string(), FluentValue::from(task.items.len())),
                    ],
                )
            })
        }
        _ => None,
    };
    let mut spans = Vec::with_capacity(if warning.is_some() { 3 } else { 2 });
    spans.push(icon_span(TASK_INDENT, visual));
    if let Some(label) = warning {
        spans.push(Span::styled(
            format!("[{label}] "),
            Style::default().fg(semantic.status.warning),
        ));
    }
    spans.push(Span::styled(
        i18n::tr_args(
            "footer-kanban-task",
            &[("title".to_string(), FluentValue::from(task.title.clone()))],
        ),
        Style::default().fg(visual.color),
    ));
    Line::from(spans)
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

/// `sort_by_key` 是稳定排序：同 rank 保留快照输入顺序。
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

#[cfg(test)]
#[path = "footer_kanban_hit_test.rs"]
mod hit_tests;
