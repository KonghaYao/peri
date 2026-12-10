//! Coordinator footer 看板摘要渲染测试：状态、排序、颜色、层级与截断。

use std::collections::HashSet;

use fluent_bundle::FluentValue;
use peri_acp_types::kanban::{KanbanGoal, KanbanItem, KanbanSnapshot, KanbanTask};
use peri_theme::atoms::THEME_ATOM;
use peri_theme::semantic::SemanticTokens;
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::style::{Color, Modifier};
use ratatui_kit::ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::{
    ICON_COLUMNS, KanbanClickTarget, UNKNOWN_ICON, render_kanban_summary,
    render_kanban_summary_with, sorted_tasks,
};
use crate::kit::atoms::{KANBAN_FOOTER_COLLAPSED_GOALS, KANBAN_FOOTER_EXPANDED_TASKS};
use crate::kit::kanban_snapshot::KanbanPanelState;
use serial_test::serial;

fn use_english() {
    crate::i18n::init(Some("en"));
}

fn item(id: &str, text: &str, status: &str) -> KanbanItem {
    KanbanItem {
        id: id.into(),
        text: text.into(),
        status: status.into(),
    }
}

fn task_with_items(id: &str, title: &str, status: &str, items: Vec<KanbanItem>) -> KanbanTask {
    KanbanTask {
        id: id.into(),
        title: title.into(),
        status: status.into(),
        priority: "P2".into(),
        assignee: None,
        depends_on: Vec::new(),
        attempts: 0,
        blocked_by: Vec::new(),
        stale_dispatch: false,
        items,
    }
}

fn task(id: &str, title: &str, status: &str) -> KanbanTask {
    task_with_items(id, title, status, vec![item("item-1", "check", "pending")])
}

fn goal(id: &str, title: &str, status: &str, tasks: Vec<KanbanTask>) -> KanbanGoal {
    KanbanGoal {
        id: id.into(),
        title: title.into(),
        status: status.into(),
        priority: "P1".into(),
        updated: "2026-12-10T02:30:00Z".into(),
        description: None,
        tasks,
    }
}

fn snapshot_with_goals(goals: Vec<KanbanGoal>) -> KanbanSnapshot {
    KanbanSnapshot { revision: 1, goals }
}

fn snapshot(tasks: Vec<KanbanTask>) -> KanbanSnapshot {
    snapshot_with_goals(vec![goal("goal-1", "Ship board", "active", tasks)])
}

fn line_texts_with(
    state: &KanbanPanelState,
    collapsed_goals: &HashSet<String>,
    expanded_tasks: &HashSet<String>,
) -> Vec<String> {
    texts_of(render_kanban_summary_with(state, collapsed_goals, expanded_tasks).lines)
}

fn ids(items: &[&str]) -> HashSet<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

fn all_task_ids(state: &KanbanPanelState) -> HashSet<String> {
    match state {
        KanbanPanelState::Ready(snapshot) => snapshot
            .goals
            .iter()
            .flat_map(|goal| goal.tasks.iter())
            .map(|task| task.id.clone())
            .collect(),
        _ => HashSet::new(),
    }
}

/// 历史断言多为“子项展开”形态；用显式 id 集合复现，不依赖全局 atom。
fn line_texts(state: &KanbanPanelState) -> Vec<String> {
    line_texts_with(state, &HashSet::new(), &all_task_ids(state))
}

fn line_texts_from_atom(state: &KanbanPanelState) -> Vec<String> {
    texts_of(render_kanban_summary(state).lines)
}

fn render_lines_from_atom(state: &KanbanPanelState) -> Vec<Line<'static>> {
    render_kanban_summary(state).lines
}

fn render_expanded(state: &KanbanPanelState) -> Vec<Line<'static>> {
    render_kanban_summary_with(state, &HashSet::new(), &all_task_ids(state)).lines
}

fn texts_of(lines: Vec<Line<'static>>) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect()
}

fn text_of(state: &KanbanPanelState) -> String {
    line_texts(state).concat()
}

fn semantic() -> SemanticTokens {
    THEME_ATOM.state().read().semantic
}

fn assert_line_color(line: &Line<'static>, expected: Color, label: &str) {
    assert_eq!(
        line.spans[0].style.fg,
        Some(expected),
        "{label} 的图标必须使用状态色"
    );
    assert_eq!(
        line.spans[1].style.fg,
        Some(expected),
        "{label} 的文本必须使用状态色"
    );
}

#[test]
fn ready_snapshot_renders_goal_task_status_and_counts() {
    use_english();
    let state = KanbanPanelState::Ready(snapshot(vec![
        task("task-1", "Render footer", "running"),
        task("task-2", "Verify footer", "done"),
    ]));
    let lines = line_texts(&state);

    assert_eq!(
        lines.len(),
        5,
        "goal + running + item + done(无子项) + counts"
    );
    assert!(lines[0].starts_with("●") && lines[0].ends_with("Ship board"));
    assert!(lines[1].starts_with("  ●") && lines[1].ends_with("Render footer"));
    assert!(lines[2].starts_with("    ○") && lines[2].ends_with("check"));
    assert!(lines[3].starts_with("  ✓") && lines[3].ends_with("Verify footer"));
    assert_eq!(
        lines[4],
        "  1 goal · 2 tasks · 1 running · click rows to toggle"
    );
    assert!(
        !lines[..4]
            .iter()
            .any(|line| line.contains("active") || line.contains("running")),
        "已知状态不应再输出文本状态: {lines:?}"
    );
}

#[test]
#[serial]
fn default_footer_is_folded_and_skips_items() {
    use_english();
    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));
    let lines = line_texts_from_atom(&state);

    assert_eq!(lines.len(), 3, "goal + task + counts");
    assert_eq!(lines[0], "● Ship board");
    assert_eq!(lines[1], "  ● Render footer");
    assert_eq!(
        lines[2],
        "  1 goal · 1 task · 1 running · click rows to toggle"
    );
    assert!(
        !lines.iter().any(|line| line.contains("check")),
        "默认折叠不得渲染验收子项: {lines:?}"
    );
}

#[test]
#[serial]
fn clicking_task_row_toggles_its_items() {
    use_english();
    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));

    let folded = line_texts_from_atom(&state);
    assert!(!folded.iter().any(|line| line.contains("check")));

    let target = render_kanban_summary(&state).targets[1]
        .clone()
        .expect("未终态 task 行必须可点击");
    assert_eq!(target, KanbanClickTarget::Task("task-1".into()));
    target.toggle();

    let expanded = line_texts_from_atom(&state);
    assert_eq!(
        expanded[2], "    ○ check",
        "点击 task 行后必须展开其验收子项: {expanded:?}"
    );
    assert_eq!(
        expanded[3],
        "  1 goal · 1 task · 1 running · click rows to toggle"
    );

    target.toggle();
    let refolded = line_texts_from_atom(&state);
    assert!(
        !refolded.iter().any(|line| line.contains("check")),
        "再次点击 task 行必须回到折叠态: {refolded:?}"
    );
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
}

#[test]
#[serial]
fn clicking_goal_row_toggles_its_task_list() {
    use_english();
    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));

    let target = render_kanban_summary(&state).targets[0]
        .clone()
        .expect("非空任务列表的 goal 行必须可点击");
    assert_eq!(target, KanbanClickTarget::Goal("goal-1".into()));
    target.toggle();

    let collapsed = line_texts_from_atom(&state);
    assert_eq!(collapsed.len(), 2, "折叠 goal 后只剩 goal 行与统计行");
    assert!(
        !collapsed.iter().any(|line| line.contains("Render footer")),
        "点击 goal 行必须收起任务列表: {collapsed:?}"
    );
    assert!(
        !collapsed.iter().any(|line| line.contains("not shown")),
        "有意折叠的任务不计入 hidden: {collapsed:?}"
    );

    target.toggle();
    let expanded = line_texts_from_atom(&state);
    assert!(
        expanded.iter().any(|line| line.contains("Render footer")),
        "再次点击 goal 行必须恢复任务列表: {expanded:?}"
    );
    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
}

#[test]
#[serial]
fn folded_items_do_not_consume_budget_or_hidden_count() {
    use_english();
    let items: Vec<KanbanItem> = (0..20)
        .map(|index| {
            item(
                &format!("item-{index}"),
                &format!("step {index}"),
                "pending",
            )
        })
        .collect();
    let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
        "task-1",
        "Long task",
        "running",
        items,
    )]));

    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let folded = line_texts_from_atom(&state);
    assert_eq!(folded.len(), 3, "折叠态只保留 goal + task + counts");
    assert!(!folded.iter().any(|line| line.contains("step")));
    assert!(
        !folded.iter().any(|line| line.contains("not shown")),
        "有意折叠的子项不计入 hidden: {folded:?}"
    );
    assert_eq!(
        folded[2],
        "  1 goal · 1 task · 1 running · click rows to toggle"
    );

    KANBAN_FOOTER_EXPANDED_TASKS.set(ids(&["task-1"]));
    let expanded = line_texts_from_atom(&state);
    assert_eq!(expanded.len(), 8 + 1 + 1, "8 内容行 + prompt + counts");
    assert_eq!(expanded[8], "  … 14 items not shown");
    assert_eq!(
        expanded[9],
        "  1 goal · 1 task · 1 running · click rows to toggle"
    );
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
}

#[test]
fn goal_statuses_use_small_single_width_symbols() {
    for (status, icon) in [
        ("active", "●"),
        ("done", "✓"),
        ("paused", "◐"),
        ("cancelled", "✗"),
    ] {
        let mut snapshot = snapshot(Vec::new());
        snapshot.goals[0].status = status.into();
        let lines = line_texts(&KanbanPanelState::Ready(snapshot));

        assert!(lines[0].starts_with(icon), "{status}: {}", lines[0]);
        assert!(
            !lines[0].contains(status),
            "已知目标状态不应输出文本后缀: {status}: {}",
            lines[0]
        );
    }
}

#[test]
fn task_statuses_use_small_single_width_symbols() {
    for (status, icon) in [
        ("pending", "○"),
        ("ready", "◎"),
        ("running", "●"),
        ("blocked", "▲"),
        ("verifying", "◐"),
        ("failed", "✗"),
        ("done", "✓"),
        ("cancelled", "✗"),
    ] {
        let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
            "task-1",
            "Work",
            status,
            Vec::new(),
        )]));
        let lines = line_texts(&state);

        assert!(
            lines[1].starts_with(&format!("  {icon}")),
            "{status}: {}",
            lines[1]
        );
        assert!(
            !lines[1].contains(status),
            "已知任务状态不应输出文本后缀: {status}: {}",
            lines[1]
        );
    }
}

#[test]
fn item_statuses_use_small_single_width_symbols() {
    for (status, icon) in [
        ("pending", "○"),
        ("in_progress", "●"),
        ("done", "✓"),
        ("skipped", "✗"),
    ] {
        let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
            "task-1",
            "Work",
            "running",
            vec![item("item-1", "check", status)],
        )]));
        let lines = line_texts(&state);

        assert!(
            lines[2].starts_with(&format!("    {icon}")),
            "{status}: {}",
            lines[2]
        );
        assert!(
            !lines[2].contains(status),
            "已知子项状态不应输出文本后缀: {status}: {}",
            lines[2]
        );
    }
}

#[test]
fn unknown_statuses_use_single_width_neutral_icon_without_text() {
    let mut snapshot = snapshot(vec![task_with_items(
        "task-1",
        "Work",
        "mystery",
        vec![item("item-1", "check", "queued")],
    )]);
    snapshot.goals[0].status = "archived".into();
    let lines = line_texts(&KanbanPanelState::Ready(snapshot));

    assert!(lines[0].starts_with(UNKNOWN_ICON), "{}", lines[0]);
    assert!(
        lines[1].starts_with(&format!("  {UNKNOWN_ICON}")),
        "{}",
        lines[1]
    );
    assert!(
        lines[2].starts_with(&format!("    {UNKNOWN_ICON}")),
        "{}",
        lines[2]
    );
    assert!(
        !lines[..3].iter().any(|line| line.contains("archived")
            || line.contains("mystery")
            || line.contains("queued")),
        "未知状态不得附加任何文本回退: {lines:?}"
    );
}

#[test]
fn icon_cells_align_to_one_display_width() {
    for icon in ["●", "✓", "◐", "✗", "○", "◎", "▲"] {
        assert_eq!(
            super::icon_cell(icon).width(),
            ICON_COLUMNS,
            "已知图标必须落在统一宽度: {icon}"
        );
    }
    assert_eq!(
        super::icon_cell(UNKNOWN_ICON).width(),
        ICON_COLUMNS,
        "未知图标必须补到统一宽度"
    );
}

#[test]
fn goals_sort_by_status_stably() {
    let state = KanbanPanelState::Ready(snapshot_with_goals(vec![
        goal("g1", "done goal", "done", Vec::new()),
        goal("g2", "active a", "active", Vec::new()),
        goal("g3", "cancelled goal", "cancelled", Vec::new()),
        goal("g4", "paused goal", "paused", Vec::new()),
        goal("g5", "active b", "active", Vec::new()),
        goal("g6", "unknown goal", "archived", Vec::new()),
    ]));
    let lines = line_texts(&state);

    assert_eq!(lines.len(), 6 + 1, "6 goals + counts");
    assert!(lines[0].ends_with("active a"));
    assert!(lines[1].ends_with("active b"));
    assert!(lines[2].ends_with("paused goal"));
    assert!(lines[3].ends_with("unknown goal"));
    assert!(lines[4].ends_with("done goal"));
    assert!(lines[5].ends_with("cancelled goal"));
}

#[test]
fn tasks_sort_by_status_stably_and_cover_all_statuses() {
    let tasks = vec![
        task_with_items("t1", "done task", "done", Vec::new()),
        task_with_items("t2", "running a", "running", Vec::new()),
        task_with_items("t3", "cancelled task", "cancelled", Vec::new()),
        task_with_items("t4", "pending task", "pending", Vec::new()),
        task_with_items("t5", "verifying task", "verifying", Vec::new()),
        task_with_items("t6", "running b", "running", Vec::new()),
        task_with_items("t7", "failed task", "failed", Vec::new()),
        task_with_items("t8", "blocked task", "blocked", Vec::new()),
        task_with_items("t9", "ready task", "ready", Vec::new()),
        task_with_items("t10", "unknown task", "mystery", Vec::new()),
    ];
    let titles: Vec<&str> = sorted_tasks(&tasks)
        .iter()
        .map(|task| task.title.as_str())
        .collect();

    assert_eq!(
        titles,
        vec![
            "running a",
            "running b",
            "verifying task",
            "blocked task",
            "ready task",
            "pending task",
            "unknown task",
            "failed task",
            "done task",
            "cancelled task",
        ]
    );
}

#[test]
fn rendered_tasks_are_sorted_before_the_budget() {
    let state = KanbanPanelState::Ready(snapshot(vec![
        task_with_items("t1", "Done task", "done", Vec::new()),
        task_with_items("t2", "Pending task", "pending", Vec::new()),
        task_with_items("t3", "Running task", "running", Vec::new()),
        task_with_items("t4", "Failed task", "failed", Vec::new()),
        task_with_items("t5", "Verifying task", "verifying", Vec::new()),
        task_with_items("t6", "Ready task", "ready", Vec::new()),
        task_with_items("t7", "Blocked task", "blocked", Vec::new()),
    ]));
    let lines = line_texts(&state);

    assert_eq!(lines.len(), 8 + 1, "goal + 7 tasks + counts");
    assert!(lines[1].ends_with("Running task"));
    assert!(lines[2].ends_with("Verifying task"));
    assert!(lines[3].ends_with("Blocked task"));
    assert!(lines[4].ends_with("Ready task"));
    assert!(lines[5].ends_with("Pending task"));
    assert!(lines[6].ends_with("Failed task"));
    assert!(lines[7].ends_with("Done task"));
}

#[test]
fn items_sort_by_status_stably() {
    let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
        "task-1",
        "Work",
        "running",
        vec![
            item("i1", "skipped item", "skipped"),
            item("i2", "done item", "done"),
            item("i3", "in progress a", "in_progress"),
            item("i4", "pending item", "pending"),
            item("i5", "in progress b", "in_progress"),
            item("i6", "unknown item", "mystery"),
        ],
    )]));
    let lines = line_texts(&state);

    assert_eq!(lines.len(), 8 + 1, "goal + task + 6 items + counts");
    assert!(lines[2].ends_with("in progress a"));
    assert!(lines[3].ends_with("in progress b"));
    assert!(lines[4].ends_with("pending item"));
    assert!(lines[5].ends_with("unknown item"));
    assert!(lines[6].ends_with("done item"));
    assert!(lines[7].ends_with("skipped item"));
}

#[test]
fn goal_colors_use_theme_tokens() {
    let semantic = semantic();
    for (status, expected) in [
        ("active", semantic.accent),
        ("paused", semantic.status.warning),
        ("done", semantic.text.dim),
        ("cancelled", semantic.text.dim),
        ("mystery", semantic.text.primary),
    ] {
        let mut snapshot = snapshot(Vec::new());
        snapshot.goals[0].status = status.into();
        let lines = render_lines_from_atom(&KanbanPanelState::Ready(snapshot));

        assert_line_color(&lines[0], expected, status);
    }
}

#[test]
fn task_colors_use_theme_tokens() {
    let semantic = semantic();
    for (status, expected) in [
        ("pending", semantic.text.primary),
        ("ready", semantic.text.primary),
        ("running", semantic.accent),
        ("blocked", semantic.status.warning),
        ("verifying", semantic.accent),
        ("failed", semantic.status.error),
        ("done", semantic.text.dim),
        ("cancelled", semantic.text.dim),
        ("mystery", semantic.text.primary),
    ] {
        let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
            "task-1",
            "Work",
            status,
            Vec::new(),
        )]));
        let lines = render_lines_from_atom(&state);

        assert_line_color(&lines[1], expected, status);
    }
}

#[test]
fn item_colors_use_theme_tokens() {
    let semantic = semantic();
    for (status, expected) in [
        ("pending", semantic.text.primary),
        ("in_progress", semantic.accent),
        ("done", semantic.text.dim),
        ("skipped", semantic.text.dim),
        ("mystery", semantic.text.primary),
    ] {
        let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
            "task-1",
            "Work",
            "running",
            vec![item("item-1", "check", status)],
        )]));
        let lines = render_expanded(&state);

        assert_line_color(&lines[2], expected, status);
    }
}

#[test]
fn indentation_uses_two_space_steps_and_unicode_icon_width() {
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));
    let lines = render_expanded(&state);

    assert_eq!(
        lines[0].spans[0].content.width(),
        ICON_COLUMNS + 1,
        "目标行 0 空格缩进"
    );
    assert_eq!(
        lines[1].spans[0].content.width(),
        2 + ICON_COLUMNS + 1,
        "任务行 2 空格缩进"
    );
    assert_eq!(
        lines[2].spans[0].content.width(),
        4 + ICON_COLUMNS + 1,
        "子项行 4 空格缩进"
    );
    assert_eq!(lines[0].spans[1].content.as_ref(), "Ship board");
    assert_eq!(lines[1].spans[1].content.as_ref(), "Render footer");
    assert_eq!(lines[2].spans[1].content.as_ref(), "check");
}

#[test]
fn terminal_tasks_hide_their_items() {
    for status in ["done", "cancelled"] {
        let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
            "task-1",
            "Terminal",
            status,
            vec![item("item-1", "hidden child", "done")],
        )]));
        let lines = line_texts(&state);

        assert_eq!(lines.len(), 3, "goal + terminal task + counts: {status}");
        assert!(
            !lines.iter().any(|line| line.contains("hidden child")),
            "终态任务 {status} 不应渲染子项: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("not shown")),
            "终态任务子项不算截断: {lines:?}"
        );
        let targets = render_kanban_summary_with(&state, &HashSet::new(), &HashSet::new()).targets;
        assert!(
            targets
                .iter()
                .all(|target| !matches!(target, Some(KanbanClickTarget::Task(_)))),
            "终态任务 {status} 不得生成可点击子项热区"
        );
    }
}

#[test]
fn terminal_goals_collapse_their_task_lists() {
    use_english();
    for status in ["done", "cancelled"] {
        let state = KanbanPanelState::Ready(snapshot_with_goals(vec![goal(
            "goal-1",
            "Terminal goal",
            status,
            vec![
                task_with_items("task-1", "Child task", "done", Vec::new()),
                task_with_items("task-2", "Open child", "running", Vec::new()),
            ],
        )]));
        let lines = line_texts(&state);

        assert_eq!(lines.len(), 2, "终态 goal 只剩 goal 行 + 统计: {status}");
        assert!(lines[0].ends_with("Terminal goal"));
        assert!(
            !lines
                .iter()
                .any(|line| line.contains("Child task") || line.contains("Open child")),
            "终态 goal {status} 不得展开任务: {lines:?}"
        );
        assert_eq!(lines[1], "  1 goal · 2 tasks · 1 running");
        let targets = render_kanban_summary_with(&state, &HashSet::new(), &HashSet::new()).targets;
        assert!(
            targets.iter().all(Option::is_none),
            "终态 goal {status} 不得生成可点击热区"
        );
    }
}

#[test]
fn terminal_tasks_beyond_budget_are_not_counted_as_hidden() {
    use_english();
    let items: Vec<KanbanItem> = (0..6)
        .map(|index| {
            item(
                &format!("item-{index}"),
                &format!("step {index}"),
                "pending",
            )
        })
        .collect();
    let mut tasks = vec![task_with_items("task-1", "Active", "running", items)];
    tasks.extend((0..10).map(|index| {
        task_with_items(
            &format!("task-done-{index}"),
            &format!("Done {index}"),
            "done",
            Vec::new(),
        )
    }));
    let lines = line_texts(&KanbanPanelState::Ready(snapshot(tasks)));

    assert_eq!(lines.len(), 8 + 1, "8 内容行 + counts，无截断提示");
    assert!(
        !lines.iter().any(|line| line.contains("not shown")),
        "终态任务收起不算 hidden: {lines:?}"
    );
    assert_eq!(
        lines[8],
        "  1 goal · 11 tasks · 1 running · click rows to toggle"
    );
}

#[test]
fn non_terminal_tasks_keep_their_items() {
    for status in [
        "pending",
        "ready",
        "running",
        "blocked",
        "verifying",
        "failed",
    ] {
        let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
            "task-1",
            "Active",
            status,
            vec![item("item-1", "visible child", "in_progress")],
        )]));
        let lines = line_texts(&state);

        assert_eq!(
            lines[2], "    ● visible child",
            "非终态任务 {status} 必须保留子项: {lines:?}"
        );
    }
}

#[test]
fn completed_rows_do_not_use_strikethrough() {
    let state = KanbanPanelState::Ready(snapshot(vec![
        task_with_items(
            "task-1",
            "Done task",
            "done",
            vec![item("item-1", "done child", "done")],
        ),
        task_with_items(
            "task-2",
            "Running task",
            "running",
            vec![item("item-2", "visible done child", "done")],
        ),
    ]));
    let lines = render_expanded(&state);

    for line in &lines {
        for span in &line.spans {
            assert!(
                !span.style.add_modifier.contains(Modifier::CROSSED_OUT),
                "完成行不得使用删除线: {}",
                span.content
            );
        }
    }
}

#[test]
fn nine_empty_goals_show_eight_and_prompt_one() {
    use_english();
    let goals: Vec<KanbanGoal> = (0..9)
        .map(|index| {
            goal(
                &format!("goal-{index}"),
                &format!("Goal {index}"),
                "active",
                Vec::new(),
            )
        })
        .collect();
    let lines = line_texts(&KanbanPanelState::Ready(snapshot_with_goals(goals)));

    assert_eq!(lines.len(), 8 + 1 + 1, "8 goals + prompt + counts");
    for index in 0..8 {
        assert!(
            lines[index].ends_with(&format!("Goal {index}")),
            "{}",
            lines[index]
        );
    }
    assert!(!lines.iter().any(|line| line.contains("Goal 8")));
    assert_eq!(lines[8], "  … 1 item not shown");
    assert_eq!(lines[9], "  9 goals · 0 tasks · 0 running");
}

#[test]
fn one_task_with_twenty_items_shows_six_and_prompt_fourteen() {
    use_english();
    let items: Vec<KanbanItem> = (0..20)
        .map(|index| {
            item(
                &format!("item-{index}"),
                &format!("step {index}"),
                "pending",
            )
        })
        .collect();
    let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
        "task-1",
        "Long task",
        "running",
        items,
    )]));
    let lines = line_texts(&state);

    assert_eq!(lines.len(), 8 + 1 + 1, "8 内容行 + prompt + counts");
    assert!(lines[0].ends_with("Ship board"));
    assert!(lines[1].ends_with("Long task"));
    for index in 0..6 {
        assert!(
            lines[2 + index].ends_with(&format!("step {index}")),
            "{}",
            lines[2 + index]
        );
    }
    assert!(!lines.iter().any(|line| line.contains("step 6")));
    assert_eq!(lines[8], "  … 14 items not shown");
    assert_eq!(
        lines[9],
        "  1 goal · 1 task · 1 running · click rows to toggle"
    );
}

#[test]
fn partial_task_and_hidden_task_are_counted_without_double_counting() {
    use_english();
    let state = KanbanPanelState::Ready(snapshot(vec![
        task_with_items(
            "task-1",
            "Alpha",
            "running",
            vec![
                item("a-1", "alpha 1", "pending"),
                item("a-2", "alpha 2", "pending"),
                item("a-3", "alpha 3", "pending"),
            ],
        ),
        task_with_items(
            "task-2",
            "Beta",
            "running",
            vec![
                item("b-1", "beta 1", "pending"),
                item("b-2", "beta 2", "pending"),
                item("b-3", "beta 3", "pending"),
            ],
        ),
        task_with_items(
            "task-3",
            "Gamma",
            "running",
            vec![item("c-1", "gamma 1", "pending")],
        ),
    ]));
    let lines = line_texts(&state);

    assert_eq!(lines.len(), 8 + 1 + 1, "8 内容行 + prompt + counts");
    assert!(lines.iter().any(|line| line.ends_with("alpha 3")));
    assert!(lines.iter().any(|line| line.ends_with("beta 2")));
    assert!(!lines.iter().any(|line| line.contains("beta 3")));
    assert!(!lines.iter().any(|line| line.contains("Gamma")));
    assert_eq!(lines[8], "  … 2 items not shown");
    assert_eq!(
        lines[9],
        "  1 goal · 3 tasks · 3 running · click rows to toggle"
    );
}

#[test]
fn terminal_task_items_do_not_consume_budget_or_prompt() {
    use_english();
    for status in ["done", "cancelled"] {
        let items: Vec<KanbanItem> = (0..20)
            .map(|index| item(&format!("item-{index}"), &format!("step {index}"), "done"))
            .collect();
        let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
            "task-1", "Terminal", status, items,
        )]));
        let lines = line_texts(&state);

        assert_eq!(lines.len(), 2 + 1, "goal + task + counts: {status}");
        assert!(!lines.iter().any(|line| line.contains("step")));
        assert!(!lines.iter().any(|line| line.contains("not shown")));
        assert_eq!(
            lines[2],
            "  1 goal · 1 task · 0 running · click rows to toggle"
        );
    }
}

#[test]
fn many_tasks_are_capped_and_prompt_counts_hidden_tasks() {
    use_english();
    let tasks: Vec<KanbanTask> = (0..12)
        .map(|index| {
            task_with_items(
                &format!("task-{index}"),
                &format!("Task {index}"),
                "pending",
                Vec::new(),
            )
        })
        .collect();
    let state = KanbanPanelState::Ready(snapshot(tasks));
    let lines = line_texts(&state);

    assert_eq!(lines.len(), 8 + 1 + 1, "goal + 7 tasks + prompt + counts");
    for index in 0..7 {
        assert!(
            lines[1 + index].ends_with(&format!("Task {index}")),
            "{}",
            lines[1 + index]
        );
    }
    assert!(!lines.iter().any(|line| line.contains("Task 7")));
    assert_eq!(lines[8], "  … 5 items not shown");
    assert_eq!(
        lines[9],
        "  1 goal · 12 tasks · 0 running · click rows to toggle"
    );
}

#[test]
fn locale_pluralization_for_prompt_and_counts() {
    use_english();
    assert_eq!(
        crate::i18n::tr_args(
            "footer-kanban-more",
            &[("count".to_string(), FluentValue::from(1))]
        ),
        "… 1 item not shown"
    );
    assert_eq!(
        crate::i18n::tr_args(
            "footer-kanban-more",
            &[("count".to_string(), FluentValue::from(2))]
        ),
        "… 2 items not shown"
    );
    assert_eq!(
        crate::i18n::tr_args(
            "footer-kanban-counts",
            &[
                ("goals".to_string(), FluentValue::from(1)),
                ("tasks".to_string(), FluentValue::from(1)),
                ("running".to_string(), FluentValue::from(1)),
            ]
        ),
        "1 goal · 1 task · 1 running"
    );
    assert_eq!(
        crate::i18n::tr_args(
            "footer-kanban-counts",
            &[
                ("goals".to_string(), FluentValue::from(2)),
                ("tasks".to_string(), FluentValue::from(3)),
                ("running".to_string(), FluentValue::from(1)),
            ]
        ),
        "2 goals · 3 tasks · 1 running"
    );
    assert_eq!(
        crate::i18n::tr("footer-kanban-click-hint"),
        "click rows to toggle"
    );

    crate::i18n::init(Some("zh-CN"));
    assert_eq!(
        crate::i18n::tr_args(
            "footer-kanban-more",
            &[("count".to_string(), FluentValue::from(1))]
        ),
        "… 还有 1 项未显示"
    );
    assert_eq!(
        crate::i18n::tr("footer-kanban-click-hint"),
        "点击行展开/收起"
    );
    crate::i18n::init(Some("en"));
}

#[test]
fn empty_board_has_explicit_empty_state() {
    let state = KanbanPanelState::Ready(KanbanSnapshot {
        revision: 0,
        goals: Vec::new(),
    });
    let text = text_of(&state);

    assert!(
        text.contains("No goals") || text.contains("没有目标"),
        "空看板必须给出明确空态: {text}"
    );
    assert!(
        text.contains("Kanban") || text.contains("coordinator"),
        "空态应提示在 coordinator 模式下创建目标: {text}"
    );
}

#[test]
fn error_state_renders_message() {
    let state = KanbanPanelState::Error {
        message: "parse failed".into(),
        path: Some("/w/.peri/kanban/goal-1.md:3".into()),
    };
    let text = text_of(&state);

    assert!(text.contains("parse failed"), "错误态必须显示原因: {text}");
    assert!(
        text.contains("unavailable") || text.contains("不可用"),
        "错误态必须明确看板不可用: {text}"
    );
}

#[test]
#[serial]
fn kanban_click_targets_are_absolute_to_footer_lines() {
    use_english();
    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));
    let mut footer_lines = vec![Line::from("spinner")];
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);

    assert_eq!(
        targets[0].line_index, 2,
        "已有 footer 行 + 看板空行之后才是 goal 行"
    );
    assert_eq!(targets[1].line_index, 3, "task 行紧随 goal 行");
    assert_eq!(
        super::super::footer::push_kanban_lines(&mut Vec::new(), &state)[0].line_index,
        1,
        "无前置行时 goal 行位于看板空行之后"
    );
}

#[test]
#[serial]
fn stale_footer_hits_are_ignored_after_footer_disappears() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let stale = super::super::hits::KanbanFooterHitLayer {
        visible: false,
        hits: vec![super::super::hits::KanbanFooterHit {
            row_start: 8,
            row_end: 9,
            x_start: 0,
            x_end: 40,
            target: KanbanClickTarget::Task("task-1".into()),
        }],
    };

    assert_eq!(
        super::super::hits::kanban_footer_click_target(&stale, 5, 8),
        None,
        "footer 不可见时旧坐标必须未命中（handler 会放行事件）"
    );
    if let Some(target) = super::super::hits::kanban_footer_click_target(&stale, 5, 8) {
        target.toggle();
    }
    assert!(
        KANBAN_FOOTER_EXPANDED_TASKS.state().read().is_empty(),
        "footer 消失后的陈旧热区不得改变展开集合"
    );

    let visible = super::super::hits::KanbanFooterHitLayer {
        visible: true,
        hits: stale.hits.clone(),
    };
    assert_eq!(
        super::super::hits::kanban_footer_click_target(&visible, 5, 8),
        Some(KanbanClickTarget::Task("task-1".into())),
        "同一热区在 footer 可见时必须命中，差异只能来自生命周期标记"
    );
}

#[test]
#[serial]
fn footer_only_viewport_hits_share_render_scroll_offset() {
    use_english();
    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let goals: Vec<KanbanGoal> = (0..9)
        .map(|index| {
            goal(
                &format!("goal-{index}"),
                &format!("Goal {index}"),
                "active",
                vec![task_with_items(
                    &format!("task-{index}"),
                    "Task",
                    "running",
                    Vec::new(),
                )],
            )
        })
        .collect();
    let state = KanbanPanelState::Ready(snapshot_with_goals(goals));
    let mut footer_lines = Vec::new();
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);
    let width = 39;
    let (total_rows, footer_map) = super::super::selection::build_wrap_map(&footer_lines, width);
    assert!(total_rows > 4 + 2, "测试前提：footer 必须高于视口");

    let offset = crate::kit::message_area::viewport_policy::paragraph_scroll_offset(0, 2, 0);
    assert_eq!(offset, 2, "footer-only 渲染必须跟随 scroll_y");
    assert_eq!(
        crate::kit::message_area::viewport_policy::paragraph_scroll_offset(5, 2, 1),
        1,
        "有 core 时仍使用首行剩余偏移"
    );
    assert_eq!(
        crate::kit::message_area::viewport_policy::paragraph_scroll_offset(5, 7, 0),
        2,
        "视口完全在 footer 内时偏移为 scroll_y - core_total"
    );

    let hits = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(Rect::new(0, 10, 40, 4)),
            core_total_visual_rows: 0,
            scroll_y: 2,
            viewport_height: 4,
            vis_width: width,
            paragraph_scroll_offset: offset,
        },
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 5, 9),
        None,
        "被视口上缘裁掉的 goal 不产生热区"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 5, 11),
        Some(KanbanClickTarget::Goal("goal-1".into())),
        "热区必须与渲染 offset=2 对齐"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 5, 15),
        None,
        "视口下缘之外的 goal 不产生热区"
    );
}

#[test]
fn disabled_and_loading_states_are_distinct() {
    let disabled = text_of(&KanbanPanelState::Disabled);
    let loading = text_of(&KanbanPanelState::Loading);

    assert!(
        disabled.contains("disabled") || disabled.contains("未启用"),
        "禁用态必须明确: {disabled}"
    );
    assert!(
        loading.contains("Loading") || loading.contains("加载"),
        "加载态必须明确: {loading}"
    );
    assert_ne!(disabled, loading);
}

#[test]
#[serial]
fn footer_click_hits_goal_and_task_rows_and_rejects_blank_or_outside() {
    use_english();
    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));
    let mut footer_lines = Vec::new();
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);
    let (_, footer_map) = super::super::selection::build_wrap_map(&footer_lines, 39);
    let area = Rect::new(10, 5, 40, 20);
    let hits = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: 2,
            scroll_y: 0,
            viewport_height: 20,
            vis_width: 39,
            paragraph_scroll_offset: 0,
        },
    );

    assert_eq!(hits.len(), 2, "goal 行与 task 行各一个热区");
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 15, 8),
        Some(KanbanClickTarget::Goal("goal-1".into()))
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 15, 9),
        Some(KanbanClickTarget::Task("task-1".into()))
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 15, 7),
        None,
        "看板上方空行不可点击"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 15, 10),
        None,
        "统计行不可点击"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 9, 8),
        None,
        "内容左边界外不可点击"
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&hits, 50, 8),
        None,
        "内容右边界外不可点击"
    );

    let scrolled = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: 2,
            scroll_y: 3,
            viewport_height: 20,
            vis_width: 39,
            paragraph_scroll_offset: 0,
        },
    );
    assert_eq!(
        super::super::hits::kanban_footer_hit_at(&scrolled, 15, 5),
        Some(KanbanClickTarget::Goal("goal-1".into())),
        "滚动后热区必须随屏幕行移动"
    );

    let offscreen = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(area),
            core_total_visual_rows: 2,
            scroll_y: 30,
            viewport_height: 20,
            vis_width: 39,
            paragraph_scroll_offset: 0,
        },
    );
    assert!(offscreen.is_empty(), "footer 滚出视口后不得残留热区");
}

#[test]
#[serial]
fn footer_click_hit_covers_all_wrapped_rows_of_a_task() {
    use_english();
    KANBAN_FOOTER_COLLAPSED_GOALS.set(HashSet::new());
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
        "task-1",
        "Task title that wraps onto several rows",
        "running",
        vec![item("item-1", "check", "pending")],
    )]));
    let mut footer_lines = Vec::new();
    let targets = super::super::footer::push_kanban_lines(&mut footer_lines, &state);
    let width = 14;
    let (_, footer_map) = super::super::selection::build_wrap_map(&footer_lines, width);
    let task_visual_rows = footer_map[2].visual_end - footer_map[2].visual_start;
    assert!(task_visual_rows > 1, "测试前提：task 行必须折行");

    let hits = super::super::hits::compute_kanban_footer_hits(
        &targets,
        &footer_map,
        super::super::hits::KanbanFooterViewport {
            empty: false,
            area: Some(Rect::new(0, 0, width, 20)),
            core_total_visual_rows: 0,
            scroll_y: 0,
            viewport_height: 20,
            vis_width: width,
            paragraph_scroll_offset: 0,
        },
    );
    let task_hit = hits
        .iter()
        .find(|hit| matches!(&hit.target, KanbanClickTarget::Task(id) if id == "task-1"))
        .expect("task 行必须有热区");
    assert_eq!(
        usize::from(task_hit.row_end - task_hit.row_start),
        task_visual_rows,
        "折行后的每个视觉行都必须落在同一 task 热区"
    );
    for row in task_hit.row_start..task_hit.row_end {
        assert_eq!(
            super::super::hits::kanban_footer_hit_at(&hits, 1, row),
            Some(KanbanClickTarget::Task("task-1".into()))
        );
    }
}
