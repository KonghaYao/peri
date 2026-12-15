//! Coordinator footer 看板摘要渲染测试：状态、排序、颜色、层级与自然展开。

use std::collections::HashSet;

use fluent_bundle::FluentValue;
use peri_acp_types::kanban::{KanbanItem, KanbanSnapshot, KanbanTask};
use peri_theme::atoms::THEME_ATOM;
use peri_theme::semantic::SemanticTokens;
use ratatui_kit::ratatui::style::{Color, Modifier};
use ratatui_kit::ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::{
    ICON_COLUMNS, KanbanClickTarget, UNKNOWN_ICON, render_kanban_summary,
    render_kanban_summary_with, sorted_tasks,
};
use crate::kit::atoms::KANBAN_FOOTER_EXPANDED_TASKS;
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
        updated: "2026-12-10T02:30:00Z".into(),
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

fn snapshot(tasks: Vec<KanbanTask>) -> KanbanSnapshot {
    KanbanSnapshot { revision: 1, tasks }
}

fn line_texts_with(state: &KanbanPanelState, expanded_tasks: &HashSet<String>) -> Vec<String> {
    texts_of(render_kanban_summary_with(state, expanded_tasks).lines)
}

fn ids(items: &[&str]) -> HashSet<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

fn all_task_ids(state: &KanbanPanelState) -> HashSet<String> {
    match state {
        KanbanPanelState::Ready(snapshot) => {
            snapshot.tasks.iter().map(|task| task.id.clone()).collect()
        }
        _ => HashSet::new(),
    }
}

/// 历史断言多为“子项展开”形态；用显式 id 集合复现，不依赖全局 atom。
fn line_texts(state: &KanbanPanelState) -> Vec<String> {
    line_texts_with(state, &all_task_ids(state))
}

fn line_texts_from_atom(state: &KanbanPanelState) -> Vec<String> {
    texts_of(render_kanban_summary(state).lines)
}

fn render_lines_from_atom(state: &KanbanPanelState) -> Vec<Line<'static>> {
    render_kanban_summary(state).lines
}

fn render_expanded(state: &KanbanPanelState) -> Vec<Line<'static>> {
    render_kanban_summary_with(state, &all_task_ids(state)).lines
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
fn ready_snapshot_renders_task_status_and_counts() {
    use_english();
    let state = KanbanPanelState::Ready(snapshot(vec![
        task("task-1", "Render footer", "running"),
        task("task-2", "Verify footer", "done"),
    ]));
    let lines = line_texts(&state);

    assert_eq!(lines.len(), 4, "running + item + done(无子项) + counts");
    assert!(lines[0].starts_with("●") && lines[0].ends_with("Render footer"));
    assert!(lines[1].starts_with("  ○") && lines[1].ends_with("check"));
    assert!(lines[2].starts_with("✓") && lines[2].ends_with("Verify footer"));
    assert_eq!(lines[3], "  2 tasks · 1 running · click rows to toggle");
    assert!(
        !lines[..3].iter().any(|line| line.contains("running")),
        "已知状态不应再输出文本状态: {lines:?}"
    );
}

#[test]
#[serial]
fn default_footer_is_folded_and_skips_items() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));
    let lines = line_texts_from_atom(&state);

    assert_eq!(lines.len(), 2, "task + counts");
    assert_eq!(lines[0], "● Render footer");
    assert_eq!(lines[1], "  1 task · 1 running · click rows to toggle");
    assert!(
        !lines.iter().any(|line| line.contains("check")),
        "默认折叠不得渲染验收子项: {lines:?}"
    );
}

#[test]
#[serial]
fn clicking_task_row_toggles_its_items() {
    use_english();
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));

    let folded = line_texts_from_atom(&state);
    assert!(!folded.iter().any(|line| line.contains("check")));

    let target = render_kanban_summary(&state).targets[0]
        .clone()
        .expect("未终态 task 行必须可点击");
    assert_eq!(target, KanbanClickTarget::Task("task-1".into()));
    target.toggle();

    let expanded = line_texts_from_atom(&state);
    assert_eq!(
        expanded[1], "  ○ check",
        "点击 task 行后必须展开其验收子项: {expanded:?}"
    );
    assert_eq!(expanded[2], "  1 task · 1 running · click rows to toggle");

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
fn folded_items_stay_hidden_until_expanded_then_render_without_truncation() {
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

    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
    let folded = line_texts_from_atom(&state);
    assert_eq!(folded.len(), 2, "折叠态只保留 task + counts");
    assert!(!folded.iter().any(|line| line.contains("step")));
    assert!(!folded.iter().any(|line| line.contains("not shown")));
    assert_eq!(folded[1], "  1 task · 1 running · click rows to toggle");

    KANBAN_FOOTER_EXPANDED_TASKS.set(ids(&["task-1"]));
    let expanded = line_texts_from_atom(&state);
    assert_eq!(expanded.len(), 1 + 20 + 1, "task + 全部 20 项 + counts");
    for index in 0..20 {
        assert!(
            expanded[1 + index].ends_with(&format!("step {index}")),
            "{}",
            expanded[1 + index]
        );
    }
    assert_eq!(expanded[21], "  1 task · 1 running · click rows to toggle");
    assert!(
        !expanded.iter().any(|line| line.contains("not shown")),
        "自然展开不得出现截断提示: {expanded:?}"
    );
    KANBAN_FOOTER_EXPANDED_TASKS.set(HashSet::new());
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
            lines[0].starts_with(&format!("{icon} ")),
            "{status}: {}",
            lines[0]
        );
        assert!(
            !lines[0].contains(status),
            "已知任务状态不应输出文本后缀: {status}: {}",
            lines[0]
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
            lines[1].starts_with(&format!("  {icon}")),
            "{status}: {}",
            lines[1]
        );
        assert!(
            !lines[1].contains(status),
            "已知子项状态不应输出文本后缀: {status}: {}",
            lines[1]
        );
    }
}

#[test]
fn unknown_statuses_use_single_width_neutral_icon_without_text() {
    let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
        "task-1",
        "Work",
        "mystery",
        vec![item("item-1", "check", "queued")],
    )]));
    let lines = line_texts(&state);

    assert!(lines[0].starts_with(UNKNOWN_ICON), "{}", lines[0]);
    assert!(
        lines[1].starts_with(&format!("  {UNKNOWN_ICON}")),
        "{}",
        lines[1]
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("mystery") || line.contains("queued")),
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
fn rendered_tasks_are_sorted() {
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

    assert_eq!(lines.len(), 7 + 1, "7 tasks + counts");
    assert!(lines[0].ends_with("Running task"));
    assert!(lines[1].ends_with("Verifying task"));
    assert!(lines[2].ends_with("Blocked task"));
    assert!(lines[3].ends_with("Ready task"));
    assert!(lines[4].ends_with("Pending task"));
    assert!(lines[5].ends_with("Failed task"));
    assert!(lines[6].ends_with("Done task"));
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

    assert_eq!(lines.len(), 1 + 6 + 1, "task + 6 items + counts");
    assert!(lines[1].ends_with("in progress a"));
    assert!(lines[2].ends_with("in progress b"));
    assert!(lines[3].ends_with("pending item"));
    assert!(lines[4].ends_with("unknown item"));
    assert!(lines[5].ends_with("done item"));
    assert!(lines[6].ends_with("skipped item"));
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

        assert_line_color(&lines[0], expected, status);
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

        assert_line_color(&lines[1], expected, status);
    }
}

#[test]
fn indentation_uses_two_space_steps_and_unicode_icon_width() {
    let state = KanbanPanelState::Ready(snapshot(vec![task("task-1", "Render footer", "running")]));
    let lines = render_expanded(&state);

    assert_eq!(
        lines[0].spans[0].content.width(),
        ICON_COLUMNS + 1,
        "task 行 0 空格缩进"
    );
    assert_eq!(
        lines[1].spans[0].content.width(),
        2 + ICON_COLUMNS + 1,
        "子项行 2 空格缩进"
    );
    assert_eq!(lines[0].spans[1].content.as_ref(), "Render footer");
    assert_eq!(lines[1].spans[1].content.as_ref(), "check");
}

#[test]
fn done_with_skipped_checks_warns_before_title_without_expanding() {
    let mut checks = vec![item("proof", "proof written", "done")];
    checks.extend((1..12).map(|n| item(&format!("check-{n}"), "private details", "skipped")));
    let title = "A very long title for a proof review";
    let state = KanbanPanelState::Ready(snapshot(vec![
        task_with_items("partial", title, "done", checks),
        task_with_items("full", "All checked", "done", vec![item("a", "A", "done")]),
    ]));
    for (lang, label) in [("en", "11/12 skipped"), ("zh-CN", "跳过 11/12 项")] {
        crate::i18n::init(Some(lang));
        let summary = render_kanban_summary_with(&state, &all_task_ids(&state));
        assert_eq!(summary.lines.len(), 3);
        assert_eq!(summary.targets, vec![None; 3]);
        let warning = &summary.lines[0].spans[1];
        assert_eq!(warning.style.fg, Some(semantic().status.warning));
        assert!(warning.content.width() + ICON_COLUMNS < 20);
        let texts = texts_of(summary.lines);
        assert_eq!(texts[0], format!("✓ [{label}] {title}"));
        assert_eq!(texts[1], "✓ All checked");
    }
    use_english();
}

#[test]
fn missing_dispatch_is_visible_on_folded_active_tasks_without_changing_targets() {
    use_english();
    for status in ["running", "verifying"] {
        let mut active = task("proof", "Proof", status);
        active.stale_dispatch = true;
        let state = KanbanPanelState::Ready(snapshot(vec![active]));
        let summary = render_kanban_summary_with(&state, &HashSet::new());
        assert_eq!(
            summary.targets[0],
            Some(KanbanClickTarget::Task("proof".into()))
        );
        let texts = texts_of(summary.lines);
        assert_eq!(texts.len(), 2);
        assert!(texts[0].ends_with("[missing or conflicting receipt] Proof"));
    }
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

        assert_eq!(lines.len(), 2, "terminal task + counts: {status}");
        assert!(
            !lines.iter().any(|line| line.contains("hidden child")),
            "终态任务 {status} 不应渲染子项: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("not shown")),
            "终态任务子项不渲染，也不产生截断提示: {lines:?}"
        );
        let targets = render_kanban_summary_with(&state, &HashSet::new()).targets;
        assert!(
            targets.iter().all(Option::is_none),
            "终态任务 {status} 不得生成可点击子项热区"
        );
    }
}

#[test]
fn terminal_tasks_render_only_titles_among_many_tasks() {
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

    assert_eq!(
        lines.len(),
        1 + 6 + 10 + 1,
        "active + 6 items + 10 done tasks + counts"
    );
    for index in 0..6 {
        assert!(lines[1 + index].ends_with(&format!("step {index}")));
    }
    for index in 0..10 {
        assert!(
            lines
                .iter()
                .any(|line| line.ends_with(&format!("Done {index}"))),
            "缺少 Done {index}: {lines:?}"
        );
    }
    assert!(
        !lines.iter().any(|line| line.contains("not shown")),
        "全部任务与已展开项均应显示: {lines:?}"
    );
    assert_eq!(lines[17], "  11 tasks · 1 running · click rows to toggle");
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
            lines[1], "  ● visible child",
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
fn nine_open_tasks_all_render_without_prompt() {
    use_english();
    let tasks: Vec<KanbanTask> = (0..9)
        .map(|index| {
            task_with_items(
                &format!("task-{index}"),
                &format!("Task {index}"),
                "pending",
                Vec::new(),
            )
        })
        .collect();
    let lines = line_texts(&KanbanPanelState::Ready(snapshot(tasks)));

    assert_eq!(lines.len(), 9 + 1, "9 tasks + counts");
    for index in 0..9 {
        assert!(
            lines[index].ends_with(&format!("Task {index}")),
            "{}",
            lines[index]
        );
    }
    assert!(!lines.iter().any(|line| line.contains("not shown")));
    assert_eq!(lines[9], "  9 tasks · 0 running");
}

#[test]
fn expanded_task_items_render_without_truncation() {
    use_english();
    for count in [20usize, 100] {
        let items: Vec<KanbanItem> = (0..count)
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

        assert_eq!(lines.len(), 1 + count + 1, "{count} 项全部渲染 + counts");
        assert!(lines[0].ends_with("Long task"));
        for index in 0..count {
            assert!(
                lines[1 + index].ends_with(&format!("step {index}")),
                "{}",
                lines[1 + index]
            );
        }
        assert_eq!(
            lines[1 + count],
            "  1 task · 1 running · click rows to toggle"
        );
        assert!(!lines.iter().any(|line| line.contains("not shown")));
        assert!(!lines.iter().any(|line| line.contains("未显示")));
    }
}

#[test]
fn multiple_running_tasks_render_all_items_without_truncation() {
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

    assert_eq!(lines.len(), 3 + 7 + 1, "3 tasks + 7 items + counts");
    for text in [
        "Alpha", "alpha 1", "alpha 3", "Beta", "beta 3", "Gamma", "gamma 1",
    ] {
        assert!(
            lines.iter().any(|line| line.ends_with(text)),
            "缺少 {text}: {lines:?}"
        );
    }
    assert_eq!(lines[10], "  3 tasks · 3 running · click rows to toggle");
    assert!(!lines.iter().any(|line| line.contains("not shown")));
}

#[test]
fn terminal_task_items_are_not_rendered_or_counted() {
    use_english();
    for status in ["done", "cancelled"] {
        let items: Vec<KanbanItem> = (0..20)
            .map(|index| item(&format!("item-{index}"), &format!("step {index}"), "done"))
            .collect();
        let state = KanbanPanelState::Ready(snapshot(vec![task_with_items(
            "task-1", "Terminal", status, items,
        )]));
        let lines = line_texts(&state);

        assert_eq!(lines.len(), 1 + 1, "task + counts: {status}");
        assert!(!lines.iter().any(|line| line.contains("step")));
        assert!(!lines.iter().any(|line| line.contains("not shown")));
        assert_eq!(lines[1], "  1 task · 0 running");
    }
}

#[test]
fn many_tasks_render_all_titles_without_truncation_prompt() {
    use_english();
    for count in [12usize, 50] {
        let tasks: Vec<KanbanTask> = (0..count)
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

        assert_eq!(lines.len(), count + 1, "{count} tasks + counts");
        for index in 0..count {
            assert!(
                lines[index].ends_with(&format!("Task {index}")),
                "{}",
                lines[index]
            );
        }
        assert!(!lines.iter().any(|line| line.contains("not shown")));
        assert!(!lines.iter().any(|line| line.contains("未显示")));
        assert_eq!(lines[count], format!("  {count} tasks · 0 running"));
    }
}

#[test]
fn locale_counts_and_click_hint() {
    use_english();
    assert_eq!(
        crate::i18n::tr_args(
            "footer-kanban-counts",
            &[
                ("tasks".to_string(), FluentValue::from(1)),
                ("running".to_string(), FluentValue::from(1)),
            ]
        ),
        "1 task · 1 running"
    );
    assert_eq!(
        crate::i18n::tr_args(
            "footer-kanban-counts",
            &[
                ("tasks".to_string(), FluentValue::from(3)),
                ("running".to_string(), FluentValue::from(1)),
            ]
        ),
        "3 tasks · 1 running"
    );
    assert_eq!(
        crate::i18n::tr("footer-kanban-click-hint"),
        "click rows to toggle"
    );

    crate::i18n::init(Some("zh-CN"));
    assert_eq!(
        crate::i18n::tr_args(
            "footer-kanban-counts",
            &[
                ("tasks".to_string(), FluentValue::from(1)),
                ("running".to_string(), FluentValue::from(1)),
            ]
        ),
        "1 个任务 · 1 个进行中"
    );
    assert_eq!(
        crate::i18n::tr("footer-kanban-click-hint"),
        "点击行展开/收起"
    );
    crate::i18n::init(Some("en"));
}

#[test]
fn empty_board_has_explicit_empty_state() {
    use_english();
    let state = KanbanPanelState::Ready(KanbanSnapshot {
        revision: 0,
        tasks: Vec::new(),
    });
    let text = text_of(&state);

    assert!(
        text.contains("No tasks") || text.contains("没有任务"),
        "空看板必须给出明确空态: {text}"
    );
    assert!(
        text.contains("Kanban") || text.contains("coordinator"),
        "空态应提示在 coordinator 模式下创建任务: {text}"
    );
}

#[test]
fn error_state_renders_message() {
    let state = KanbanPanelState::Error {
        message: "parse failed".into(),
        path: Some("/w/.peri/kanban/task-1.md:3".into()),
    };
    let text = text_of(&state);

    assert!(text.contains("parse failed"), "错误态必须显示原因: {text}");
    assert!(
        text.contains("unavailable") || text.contains("不可用"),
        "错误态必须明确看板不可用: {text}"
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
