//! 严格 Markdown parser/writer 的往返与错误路径测试。

use std::path::Path;

use crate::kanban::parser::{parse_goal, parse_goal_at, render_goal};
use crate::kanban::types::{
    new_goal_id, new_item_id, new_task_id, Goal, GoalStatus, Item, ItemStatus, Priority, Task,
    TaskStatus,
};

const TS: &str = "2026-12-10T02:30:00Z";

fn goal_header(id: &str) -> String {
    format!(
        "# Goal: Test goal\n\n- version: 1\n- id: {id}\n- status: active\n- priority: P2\n- created: {TS}\n- updated: {TS}\n"
    )
}

fn task_block(id: &str, status: &str) -> String {
    format!(
        "\n## Task: Test task\n\n- id: {id}\n- status: {status}\n- priority: P2\n- depends_on:\n- attempts: 0\n"
    )
}

fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
        .expect("needle exists")
}

fn sample_goal() -> Goal {
    let task_a = new_task_id();
    let task_b = new_task_id();
    let item_a = new_item_id();
    let item_b = new_item_id();
    let item_c = new_item_id();
    Goal {
        version: 1,
        title: "Ship kanban".to_string(),
        id: new_goal_id(),
        status: GoalStatus::Active,
        priority: Priority::P1,
        created: TS.to_string(),
        updated: TS.to_string(),
        owner_session: Some("01a25-session".to_string()),
        description: Some("workspace task board".to_string()),
        tasks: vec![
            Task {
                id: task_a.clone(),
                title: "Implement store".to_string(),
                status: TaskStatus::Done,
                priority: Priority::P1,
                assignee: Some("coder".to_string()),
                depends_on: Vec::new(),
                attempts: 2,
                executor_task_id: Some("bg-01a2".to_string()),
                child_thread_id: Some("01a2-child".to_string()),
                verifier_task_id: Some("bg-verify".to_string()),
                result: Some("store landed".to_string()),
                reason: None,
                description: Some("atomic write".to_string()),
                notes: Some(
                    "phase 1\n\n### detail kept\ninternal blank lines preserved".to_string(),
                ),
                items: vec![
                    Item {
                        id: item_a,
                        text: "parser rejects unknown fields".to_string(),
                        status: ItemStatus::Done,
                    },
                    Item {
                        id: item_b,
                        text: "atomic replace".to_string(),
                        status: ItemStatus::Skipped,
                    },
                ],
            },
            Task {
                id: task_b,
                title: "Follow-up".to_string(),
                status: TaskStatus::Cancelled,
                priority: Priority::P2,
                assignee: None,
                depends_on: vec![task_a],
                attempts: 0,
                executor_task_id: None,
                child_thread_id: None,
                verifier_task_id: None,
                result: None,
                reason: Some("goal changed".to_string()),
                description: None,
                notes: None,
                items: vec![Item {
                    id: item_c,
                    text: "not needed".to_string(),
                    status: ItemStatus::Pending,
                }],
            },
        ],
    }
}

#[test]
fn test_parser_round_trip_full_document() {
    let goal = sample_goal();
    let rendered = render_goal(&goal).expect("render");
    assert!(rendered.starts_with("# Goal: Ship kanban\n"));
    assert!(rendered.contains("### Acceptance"));
    assert!(rendered.contains("### Notes"));
    assert!(rendered.contains("- depends_on: "));

    let reparsed = parse_goal(&rendered).expect("reparse");
    assert_eq!(reparsed, goal);
    assert_eq!(render_goal(&reparsed).unwrap(), rendered);
}

#[test]
fn test_parser_accepts_crlf_and_matches_lf() {
    let goal = sample_goal();
    let rendered = render_goal(&goal).unwrap();
    let crlf = rendered.replace('\n', "\r\n");
    assert_eq!(parse_goal(&crlf).unwrap(), parse_goal(&rendered).unwrap());
}

#[test]
fn test_parser_defaults_priority_attempts_and_empty_fields() {
    let task_id = new_task_id();
    let item_id = new_item_id();
    let text = format!(
        "{}\n## Task: Defaults\n\n- id: {task_id}\n- status: pending\n- depends_on:\n- result:\n- reason:\n\n### Acceptance\n\n- [ ] {item_id} item\n",
        goal_header(&new_goal_id())
    );
    let goal = parse_goal(&text).unwrap();
    let task = &goal.tasks[0];
    assert_eq!(task.priority, Priority::P2);
    assert_eq!(task.attempts, 0);
    assert!(task.depends_on.is_empty());
    assert_eq!(task.result, None);
    assert_eq!(task.reason, None);
    assert_eq!(task.items[0].status, ItemStatus::Pending);
}

#[test]
fn test_parser_rejects_unknown_goal_field_with_location() {
    let mut text = goal_header(&new_goal_id());
    let insert_at = text
        .find("- priority:")
        .expect("priority line")
        .saturating_add("- priority: P2\n".len());
    text.insert_str(insert_at, "- surprise: value\n");
    let path = Path::new("board.md");
    let error = parse_goal_at(path, &text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.path(), Some(path));
    assert_eq!(error.line(), Some(line_of(&text, "surprise")));
    assert!(error.to_string().contains("unknown goal field 'surprise'"));
}

#[test]
fn test_parser_rejects_unknown_task_field() {
    let mut text = goal_header(&new_goal_id());
    text.push_str(&task_block(&new_task_id(), "pending"));
    text.push_str("- surprise: value\n");
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.line(), Some(line_of(&text, "surprise")));
    assert!(error.to_string().contains("unknown task field 'surprise'"));
}

#[test]
fn test_parser_rejects_unknown_h2_and_h3() {
    let mut text = goal_header(&new_goal_id());
    text.push_str(&task_block(&new_task_id(), "pending"));
    text.push_str("\n### Bogus\n");
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("unknown task section"));

    let mut text = goal_header(&new_goal_id());
    text.push_str(&task_block(&new_task_id(), "pending"));
    text.push_str("\n## Unknown: section\n");
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("unknown H2 heading"));
}

#[test]
fn test_parser_rejects_duplicate_task_id() {
    let duplicate = new_task_id();
    let mut text = goal_header(&new_goal_id());
    text.push_str(&task_block(&duplicate, "pending"));
    text.push_str(&task_block(&duplicate, "pending"));
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("duplicate id"));
    let expected_line = text
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(&duplicate))
        .map(|(index, _)| index + 1)
        .last()
        .unwrap();
    assert_eq!(error.line(), Some(expected_line));
}

#[test]
fn test_parser_rejects_duplicate_item_id_across_tasks() {
    let item = new_item_id();
    let mut text = goal_header(&new_goal_id());
    text.push_str(&task_block(&new_task_id(), "pending"));
    text.push_str(&format!("\n### Acceptance\n\n- [ ] {item} first\n"));
    text.push_str(&task_block(&new_task_id(), "pending"));
    text.push_str(&format!("\n### Acceptance\n\n- [ ] {item} second\n"));
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("duplicate id"));
}

#[test]
fn test_parser_rejects_dangling_dependency() {
    let task_id = new_task_id();
    let missing = new_task_id();
    let mut text = goal_header(&new_goal_id());
    text.push_str(&format!(
        "\n## Task: Dependent\n\n- id: {task_id}\n- status: pending\n- depends_on: {missing}\n- attempts: 0\n"
    ));
    let path = Path::new("board.md");
    let error = parse_goal_at(path, &text).unwrap_err();
    assert_eq!(error.code(), "dependency_unmet");
    assert_eq!(error.path(), Some(path));
    assert_eq!(error.line(), Some(line_of(&text, "depends_on")));
    assert!(error.to_string().contains(&missing));
}

#[test]
fn test_parser_rejects_dependency_cycle_with_location() {
    let a = new_task_id();
    let b = new_task_id();
    let mut text = goal_header(&new_goal_id());
    text.push_str(&format!(
        "\n## Task: A\n\n- id: {a}\n- status: pending\n- depends_on: {b}\n- attempts: 0\n"
    ));
    text.push_str(&format!(
        "\n## Task: B\n\n- id: {b}\n- status: pending\n- depends_on: {a}\n- attempts: 0\n"
    ));
    let path = Path::new("board.md");
    let error = parse_goal_at(path, &text).unwrap_err();
    assert_eq!(error.code(), "dependency_cycle");
    assert_eq!(error.path(), Some(path));
    assert!(error.line().is_some(), "cycle errors keep a task line");
    assert!(error.to_string().contains("dependency cycle"));
}

#[test]
fn test_parser_rejects_bad_version_checkbox_and_header() {
    let text = goal_header(&new_goal_id()).replace("- version: 1", "- version: 2");
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("goal version must be 1"));

    let mut text = goal_header(&new_goal_id());
    text.push_str(&task_block(&new_task_id(), "pending"));
    text.push_str(&format!(
        "\n### Acceptance\n\n- [X] {} item\n",
        new_item_id()
    ));
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("checkbox"));

    let error = parse_goal("Not a goal\n").unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.line(), Some(1));
}

#[test]
fn test_parser_rejects_item_without_text() {
    let mut text = goal_header(&new_goal_id());
    text.push_str(&task_block(&new_task_id(), "pending"));
    text.push_str(&format!("\n### Acceptance\n\n- [ ] {}\n", new_item_id()));
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("requires '<item-id> <text>'"));
}

#[test]
fn test_writer_omits_empty_notes_and_rejects_h2() {
    let mut goal = sample_goal();
    goal.tasks[0].notes = None;
    let rendered = render_goal(&goal).unwrap();
    assert!(!rendered.contains("### Notes"));

    goal.tasks[0].notes = Some("before\n## illegal heading\nafter".to_string());
    let error = render_goal(&goal).unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("H2"));
}

#[test]
fn test_writer_rejects_h2_notes_even_with_leading_space() {
    let mut goal = sample_goal();
    goal.tasks[0].notes = Some("  ## indented heading".to_string());
    let error = render_goal(&goal).unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
}

#[test]
fn test_parser_empty_notes_section_is_none() {
    let task_id = new_task_id();
    let text = format!(
        "{}\n## Task: Empty notes\n\n- id: {task_id}\n- status: pending\n- depends_on:\n- attempts: 0\n\n### Notes\n\n\n",
        goal_header(&new_goal_id())
    );
    let goal = parse_goal(&text).unwrap();
    assert_eq!(goal.tasks[0].notes, None);
}

#[test]
fn test_parser_rejects_h2_inside_notes() {
    let task_id = new_task_id();
    let text = format!(
        "{}\n## Task: Notes\n\n- id: {task_id}\n- status: pending\n- depends_on:\n- attempts: 0\n\n### Notes\n\nfree text\n  ## indented heading\n",
        goal_header(&new_goal_id())
    );
    let error = parse_goal(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.line(), Some(line_of(&text, "indented heading")));
    assert!(error.to_string().contains("H2"));
}

#[test]
fn test_parser_notes_free_text_keeps_unknown_h3_and_h1() {
    let task_id = new_task_id();
    let text = format!(
        "{}\n## Task: Notes\n\n- id: {task_id}\n- status: pending\n- depends_on:\n- attempts: 0\n\n### Notes\n\n### not a section\n# not a heading boundary\nfree text\n",
        goal_header(&new_goal_id())
    );
    let goal = parse_goal(&text).unwrap();
    let notes = goal.tasks[0].notes.as_deref().unwrap();
    assert!(notes.contains("### not a section"));
    assert!(notes.contains("# not a heading boundary"));
    assert!(notes.contains("free text"));
}
