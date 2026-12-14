//! 严格 Markdown parser/writer 的往返与错误路径测试。

use std::path::Path;

use crate::parser::{parse_task, parse_task_at, render_task};
use crate::types::{new_item_id, new_task_id, Item, ItemStatus, Priority, Task, TaskStatus};

const TS: &str = "2026-12-10T02:30:00Z";

fn task_header(id: &str, status: &str) -> String {
    format!(
        "# Task: Test task\n\n- id: {id}\n- status: {status}\n- priority: P2\n- created: {TS}\n- updated: {TS}\n- depends_on:\n- attempts: 0\n"
    )
}

fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
        .expect("needle exists")
}

fn sample_task() -> Task {
    Task {
        id: new_task_id(),
        title: "Ship kanban".to_string(),
        status: TaskStatus::Done,
        priority: Priority::P1,
        created: TS.to_string(),
        updated: "2026-12-11T03:30:00Z".to_string(),
        owner_session: Some("01a25-session".to_string()),
        assignee: Some("coder".to_string()),
        depends_on: Vec::new(),
        attempts: 2,
        executor_task_id: Some("bg-01a2".to_string()),
        child_thread_id: Some("01a2-child".to_string()),
        verifier_task_id: Some("bg-verify".to_string()),
        result: Some("store landed".to_string()),
        reason: None,
        description: Some("atomic write".to_string()),
        notes: Some("phase 1\n\n### detail kept\ninternal blank lines preserved".to_string()),
        items: vec![
            Item {
                id: new_item_id(),
                text: "parser rejects unknown fields".to_string(),
                status: ItemStatus::Done,
            },
            Item {
                id: new_item_id(),
                text: "atomic replace".to_string(),
                status: ItemStatus::Skipped,
            },
        ],
    }
}

#[test]
fn test_parser_round_trip_full_document() {
    let task = sample_task();
    let rendered = render_task(&task).expect("render");
    assert!(rendered.starts_with("# Task: Ship kanban\n"));
    assert!(!rendered.contains("- version:"));
    assert!(rendered.contains("### Acceptance"));
    assert!(rendered.contains("### Notes"));
    assert!(rendered.contains("- created: "));
    assert!(rendered.contains("- updated: "));
    assert!(rendered.contains("- owner_session: 01a25-session"));
    assert!(rendered.contains("- depends_on:"));

    let reparsed = parse_task(&rendered).expect("reparse");
    assert_eq!(reparsed, task);
    assert_eq!(render_task(&reparsed).unwrap(), rendered);
}

#[test]
fn test_parser_accepts_crlf_and_matches_lf() {
    let task = sample_task();
    let rendered = render_task(&task).unwrap();
    let crlf = rendered.replace('\n', "\r\n");
    assert_eq!(parse_task(&crlf).unwrap(), parse_task(&rendered).unwrap());
}

#[test]
fn test_parser_defaults_priority_attempts_and_empty_fields() {
    let task_id = new_task_id();
    let item_id = new_item_id();
    let text = format!(
        "# Task: Defaults\n\n- id: {task_id}\n- status: pending\n- created: {TS}\n- updated: {TS}\n- depends_on:\n- result:\n- reason:\n\n### Acceptance\n\n- [ ] {item_id} item\n"
    );
    let task = parse_task(&text).unwrap();
    assert_eq!(task.priority, Priority::P2);
    assert_eq!(task.attempts, 0);
    assert!(task.depends_on.is_empty());
    assert_eq!(task.result, None);
    assert_eq!(task.reason, None);
    assert_eq!(task.owner_session, None);
    assert_eq!(task.items[0].status, ItemStatus::Pending);
}

#[test]
fn test_parser_requires_id_status_created_updated() {
    let id = new_task_id();
    for (missing, text) in [
        (
            "id",
            format!("# Task: Missing\n\n- status: pending\n- created: {TS}\n- updated: {TS}\n"),
        ),
        (
            "status",
            format!("# Task: Missing\n\n- id: {id}\n- created: {TS}\n- updated: {TS}\n"),
        ),
        (
            "created",
            format!("# Task: Missing\n\n- id: {id}\n- status: pending\n- updated: {TS}\n"),
        ),
        (
            "updated",
            format!("# Task: Missing\n\n- id: {id}\n- status: pending\n- created: {TS}\n"),
        ),
    ] {
        let error = parse_task(&text).unwrap_err();
        assert_eq!(error.code(), "parse_error");
        assert!(
            error
                .to_string()
                .contains(&format!("missing required field '{missing}'")),
            "{missing}: {error}"
        );
    }
}

#[test]
fn test_parser_rejects_unknown_task_field_with_location() {
    let mut text = task_header(&new_task_id(), "pending");
    text.push_str("- surprise: value\n");
    let path = Path::new("board.md");
    let error = parse_task_at(path, &text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.path(), Some(path));
    assert_eq!(error.line(), Some(line_of(&text, "surprise")));
    assert!(error.to_string().contains("unknown task field 'surprise'"));
}

#[test]
fn test_parser_rejects_legacy_goal_document() {
    let legacy = format!(
        "# Goal: Test goal\n\n- version: 1\n- id: goal-{}\n- status: active\n- priority: P2\n- created: {TS}\n- updated: {TS}\n",
        uuid::Uuid::now_v7()
    );
    let path = Path::new("task-legacy.md");
    let error = parse_task_at(path, &legacy).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.path(), Some(path));
    assert_eq!(error.line(), Some(1));
    assert!(error.to_string().contains("# Task: <title>"));

    let legacy_version = task_header(&new_task_id(), "pending") + "- version: 1\n";
    let error = parse_task(&legacy_version).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("unknown task field 'version'"));
}

#[test]
fn test_parser_rejects_duplicate_field() {
    let mut text = task_header(&new_task_id(), "pending");
    text.push_str("- priority: P1\n");
    let error = parse_task(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.line(), Some(line_of(&text, "- priority: P1")));
    assert!(error
        .to_string()
        .contains("duplicate task field 'priority'"));
}

#[test]
fn test_parser_rejects_unknown_h2_and_h3() {
    let mut text = task_header(&new_task_id(), "pending");
    text.push_str("\n### Bogus\n");
    let error = parse_task(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("unknown task section"));

    let mut text = task_header(&new_task_id(), "pending");
    text.push_str("\n## Unknown: section\n");
    let error = parse_task(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("H2 heading is not allowed"));
}

#[test]
fn test_parser_rejects_duplicate_item_id_within_task() {
    let item = new_item_id();
    let mut text = task_header(&new_task_id(), "pending");
    text.push_str(&format!(
        "\n### Acceptance\n\n- [ ] {item} first\n- [ ] {item} second\n"
    ));
    let error = parse_task(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("duplicate item id"));
    assert_eq!(error.line(), Some(line_of(&text, "second")));
}

#[test]
fn test_parser_rejects_self_and_duplicate_dependency_with_location() {
    let task_id = new_task_id();
    let mut text = task_header(&task_id, "pending");
    text = text.replace("- depends_on:", &format!("- depends_on: {task_id}"));
    let path = Path::new("board.md");
    let error = parse_task_at(path, &text).unwrap_err();
    assert_eq!(error.code(), "dependency_cycle");
    assert_eq!(error.path(), Some(path));
    assert_eq!(error.line(), Some(line_of(&text, "depends_on")));

    let other = new_task_id();
    let mut text = task_header(&task_id, "pending");
    text = text.replace("- depends_on:", &format!("- depends_on: {other}, {other}"));
    let error = parse_task_at(path, &text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.line(), Some(line_of(&text, "depends_on")));
    assert!(error.to_string().contains("more than once"));
}

#[test]
fn test_parser_allows_cross_file_dependency_for_board_validation() {
    let task_id = new_task_id();
    let other = new_task_id();
    let mut text = task_header(&task_id, "pending");
    text = text.replace("- depends_on:", &format!("- depends_on: {other}"));
    let task = parse_task(&text).expect("悬空依赖由整板校验报告，不在单文件 parser 拒绝");
    assert_eq!(task.depends_on, vec![other]);
}

#[test]
fn test_parser_rejects_bad_checkbox_header_and_missing_item_text() {
    let mut text = task_header(&new_task_id(), "pending");
    text.push_str(&format!(
        "\n### Acceptance\n\n- [X] {} item\n",
        new_item_id()
    ));
    let error = parse_task(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("checkbox"));

    let error = parse_task("Not a task\n").unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.line(), Some(1));

    let mut text = task_header(&new_task_id(), "pending");
    text.push_str(&format!("\n### Acceptance\n\n- [ ] {}\n", new_item_id()));
    let error = parse_task(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("requires '<item-id> <text>'"));
}

#[test]
fn test_parser_rejects_duplicate_acceptance_and_notes_runs_to_eof() {
    let mut text = task_header(&new_task_id(), "pending");
    text.push_str("\n### Acceptance\n\n### Acceptance\n");
    let error = parse_task(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("duplicate '### Acceptance'"));

    let mut text = task_header(&new_task_id(), "pending");
    text.push_str("\n### Notes\n\nfirst\n\n### Notes\n\nsecond\n");
    let task = parse_task(&text).unwrap();
    let notes = task.notes.unwrap();
    assert!(notes.starts_with("first"));
    assert!(notes.contains("### Notes"));
    assert!(notes.ends_with("second"));
}

#[test]
fn test_writer_omits_empty_notes_and_rejects_h2() {
    let mut task = sample_task();
    task.notes = None;
    let rendered = render_task(&task).unwrap();
    assert!(!rendered.contains("### Notes"));

    task.notes = Some("before\n## illegal heading\nafter".to_string());
    let error = render_task(&task).unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("H2"));
}

#[test]
fn test_writer_rejects_h2_notes_even_with_leading_space() {
    let mut task = sample_task();
    task.notes = Some("  ## indented heading".to_string());
    let error = render_task(&task).unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
}

#[test]
fn test_parser_empty_notes_section_is_none() {
    let task_id = new_task_id();
    let text = format!(
        "# Task: Empty notes\n\n- id: {task_id}\n- status: pending\n- created: {TS}\n- updated: {TS}\n- depends_on:\n- attempts: 0\n\n### Notes\n\n\n"
    );
    let task = parse_task(&text).unwrap();
    assert_eq!(task.notes, None);
}

#[test]
fn test_parser_rejects_h2_inside_notes() {
    let task_id = new_task_id();
    let text = format!(
        "# Task: Notes\n\n- id: {task_id}\n- status: pending\n- created: {TS}\n- updated: {TS}\n- depends_on:\n- attempts: 0\n\n### Notes\n\nfree text\n  ## indented heading\n"
    );
    let error = parse_task(&text).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.line(), Some(line_of(&text, "indented heading")));
    assert!(error.to_string().contains("H2"));
}

#[test]
fn test_parser_notes_free_text_runs_to_eof_and_keeps_h1_h3() {
    let task_id = new_task_id();
    let text = format!(
        "# Task: Notes\n\n- id: {task_id}\n- status: pending\n- created: {TS}\n- updated: {TS}\n- depends_on:\n- attempts: 0\n\n### Notes\n\n### not a section\n# not a heading boundary\n### Acceptance\nfree text\n"
    );
    let task = parse_task(&text).unwrap();
    let notes = task.notes.as_deref().unwrap();
    assert!(notes.contains("### not a section"));
    assert!(notes.contains("# not a heading boundary"));
    assert!(notes.contains("### Acceptance"), "Notes 一直延续到文件末尾");
    assert!(task.items.is_empty());
}
