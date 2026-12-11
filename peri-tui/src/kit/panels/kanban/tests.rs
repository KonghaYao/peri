//! Kanban 面板状态与渲染：加载 / 空 / 错 / 禁用 / 完整三层树。

use super::kanban_panel::{KanbanLineKind, render_lines};
use crate::i18n;
use crate::kit::kanban_snapshot::KanbanPanelState;
use peri_acp_types::kanban::{KanbanGoal, KanbanItem, KanbanSnapshot, KanbanTask};

fn text_of(state: &KanbanPanelState) -> String {
    render_lines(state)
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn goal(id: &str, title: &str) -> KanbanGoal {
    KanbanGoal {
        id: id.to_string(),
        title: title.to_string(),
        status: "active".to_string(),
        priority: "P1".to_string(),
        updated: "2026-12-10T02:30:00Z".to_string(),
        description: Some("description must stay out of the tree".to_string()),
        tasks: vec![
            KanbanTask {
                id: "task-running".to_string(),
                title: "Running task".to_string(),
                status: "running".to_string(),
                priority: "P0".to_string(),
                assignee: Some("coder".to_string()),
                depends_on: vec!["task-foundation".to_string()],
                attempts: 2,
                blocked_by: vec!["task-foundation".to_string()],
                stale_dispatch: true,
                items: vec![
                    KanbanItem {
                        id: "item-1".to_string(),
                        text: "check done".to_string(),
                        status: "done".to_string(),
                    },
                    KanbanItem {
                        id: "item-2".to_string(),
                        text: "check running".to_string(),
                        status: "in_progress".to_string(),
                    },
                    KanbanItem {
                        id: "item-3".to_string(),
                        text: "check skipped".to_string(),
                        status: "skipped".to_string(),
                    },
                    KanbanItem {
                        id: "item-4".to_string(),
                        text: "check pending".to_string(),
                        status: "pending".to_string(),
                    },
                ],
            },
            KanbanTask {
                id: "task-waiting".to_string(),
                title: "Waiting task".to_string(),
                status: "pending".to_string(),
                priority: "P2".to_string(),
                assignee: None,
                depends_on: Vec::new(),
                attempts: 0,
                blocked_by: Vec::new(),
                stale_dispatch: false,
                items: Vec::new(),
            },
        ],
    }
}

#[test]
fn kanban_panel_loading_state_renders_placeholder() {
    i18n::init(Some("en"));
    let lines = render_lines(&KanbanPanelState::Loading);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].kind, KanbanLineKind::Meta);
    assert!(lines[0].text.contains("Loading"));
}

#[test]
fn kanban_panel_empty_state_renders_empty_hint() {
    i18n::init(Some("en"));
    let text = text_of(&KanbanPanelState::Ready(KanbanSnapshot {
        revision: 0,
        goals: Vec::new(),
    }));
    assert!(text.contains("No goals"), "{text}");
}

#[test]
fn kanban_panel_error_state_shows_message_and_path_without_task_body() {
    i18n::init(Some("en"));
    let state = KanbanPanelState::Error {
        message: "[kanban:parse_error] bad".to_string(),
        path: Some("/workspace/.peri/kanban/goal-1.md:12".to_string()),
    };
    let lines = render_lines(&state);
    assert_eq!(lines[0].kind, KanbanLineKind::Warning);
    let text = text_of(&state);
    assert!(text.contains("[kanban:parse_error] bad"), "{text}");
    assert!(
        text.contains("/workspace/.peri/kanban/goal-1.md:12"),
        "{text}"
    );
    assert!(!text.contains("acceptance text"), "{text}");
    assert!(
        !text.contains("Press r"),
        "manual retry hint must be removed: {text}"
    );
}

#[test]
fn kanban_panel_disabled_state_renders_flag_hint() {
    i18n::init(Some("en"));
    let lines = render_lines(&KanbanPanelState::Disabled);
    assert_eq!(lines[0].kind, KanbanLineKind::Warning);
    assert!(lines[0].text.to_ascii_lowercase().contains("disabled"));
}

#[test]
fn kanban_panel_ready_state_renders_goal_task_and_items() {
    i18n::init(Some("en"));
    let state = KanbanPanelState::Ready(KanbanSnapshot {
        revision: 9,
        goals: vec![goal("goal-1", "Ship board")],
    });
    let lines = render_lines(&state);
    let texts: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();

    assert_eq!(lines[0].kind, KanbanLineKind::Goal);
    assert!(texts[0].contains("Ship board"), "{:?}", texts[0]);
    assert!(texts[0].contains("active"), "{:?}", texts[0]);
    assert!(texts[0].contains("P1"), "{:?}", texts[0]);
    assert!(texts[0].contains("2026-12-10T02:30:00Z"), "{:?}", texts[0]);

    let task = lines
        .iter()
        .position(|line| line.kind == KanbanLineKind::Task)
        .expect("task line");
    assert!(texts[task].starts_with("  "), "task must be indented");
    assert!(texts[task].contains("Running task"), "{:?}", texts[task]);
    let meta = lines[task + 1].text.as_str();
    assert!(meta.contains("task-running"), "{meta}");
    assert!(meta.contains("coder"), "{meta}");
    assert!(meta.contains("task-foundation"), "{meta}");
    assert!(meta.contains('2'), "{meta}");

    let joined = texts.join("\n");
    assert!(joined.contains("blocked"), "{joined}");
    assert!(joined.contains("stale"), "{joined}");
    for expected in [
        "[x] check done",
        "[~] check running",
        "[-] check skipped",
        "[ ] check pending",
    ] {
        assert!(joined.contains(expected), "missing {expected}: {joined}");
    }
    assert!(
        lines
            .iter()
            .filter(|line| line.kind == KanbanLineKind::Item)
            .all(|line| line.text.starts_with("      ")),
        "items must be indented below the task"
    );
    assert!(
        !joined.contains("description must stay out of the tree"),
        "goal description is not part of the tree projection"
    );
    assert!(
        !joined.contains("Press r"),
        "manual refresh hint must be removed: {joined}"
    );
}
