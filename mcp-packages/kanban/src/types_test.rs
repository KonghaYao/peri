//! Kanban 状态机、id、结构校验与排序的单元测试。

use std::collections::HashSet;

use crate::types::{
    completed_task_ids, find_dependency_cycle, new_item_id, new_task_id, normalize_notes,
    sort_tasks, validate_board, validate_task_id, validate_task_structure, Item, ItemStatus,
    KanbanErrorKind, Priority, Task, TaskStatus,
};

fn timestamp() -> String {
    "2026-12-10T02:30:00Z".to_string()
}

fn task_with_created(
    id: String,
    status: TaskStatus,
    depends_on: Vec<String>,
    created: &str,
) -> Task {
    Task {
        id,
        title: "task".to_string(),
        status,
        priority: Priority::P2,
        created: created.to_string(),
        updated: timestamp(),
        owner_session: None,
        assignee: None,
        depends_on,
        attempts: 0,
        executor_task_id: None,
        child_thread_id: None,
        verifier_task_id: None,
        result: None,
        reason: None,
        description: None,
        notes: None,
        items: Vec::new(),
    }
}

fn task(id: String, status: TaskStatus, depends_on: Vec<String>) -> Task {
    task_with_created(id, status, depends_on, &timestamp())
}

fn item(id: String, text: &str, status: ItemStatus) -> Item {
    Item {
        id,
        text: text.to_string(),
        status,
    }
}

#[test]
fn test_task_transition_matrix_matches_design() {
    use TaskStatus::{Blocked, Cancelled, Done, Failed, Pending, Ready, Running, Verifying};
    assert!(Pending.can_transition_to(Ready));
    assert!(Pending.can_transition_to(Cancelled));
    assert!(!Pending.can_transition_to(Running));

    assert!(Ready.can_transition_to(Running));
    assert!(Ready.can_transition_to(Pending));
    assert!(Ready.can_transition_to(Blocked));
    assert!(Ready.can_transition_to(Cancelled));

    assert!(Running.can_transition_to(Verifying));
    assert!(Running.can_transition_to(Blocked));
    assert!(Running.can_transition_to(Failed));
    assert!(Running.can_transition_to(Cancelled));
    assert!(!Running.can_transition_to(Done));

    assert!(Blocked.can_transition_to(Ready));
    assert!(Blocked.can_transition_to(Failed));
    assert!(Blocked.can_transition_to(Cancelled));

    assert!(Verifying.can_transition_to(Done));
    assert!(Verifying.can_transition_to(Failed));
    assert!(Verifying.can_transition_to(Running));

    assert!(Failed.can_transition_to(Ready));
    assert!(Failed.can_transition_to(Cancelled));

    assert!(!Done.can_transition_to(Failed));
    assert!(!Cancelled.can_transition_to(Ready));
    assert!(Done.is_terminal());
    assert!(Cancelled.is_terminal());
}

#[test]
fn test_item_transition_matrix_matches_design() {
    use ItemStatus::{Done, InProgress, Pending, Skipped};
    assert!(Pending.can_transition_to(InProgress));
    assert!(Pending.can_transition_to(Done));
    assert!(Pending.can_transition_to(Skipped));
    assert!(InProgress.can_transition_to(Done));
    assert!(InProgress.can_transition_to(Skipped));
    assert!(InProgress.can_transition_to(Pending));
    assert!(Done.can_transition_to(Pending));
    assert!(Skipped.can_transition_to(Pending));
    assert!(!Done.can_transition_to(Skipped));
}

#[test]
fn test_dependencies_mutable_only_before_execution_and_verification() {
    assert!(TaskStatus::Pending.dependencies_mutable());
    assert!(TaskStatus::Ready.dependencies_mutable());
    assert!(TaskStatus::Blocked.dependencies_mutable());
    assert!(TaskStatus::Failed.dependencies_mutable());
    assert!(!TaskStatus::Running.dependencies_mutable());
    assert!(!TaskStatus::Verifying.dependencies_mutable());
    assert!(!TaskStatus::Done.dependencies_mutable());
    assert!(!TaskStatus::Cancelled.dependencies_mutable());
}

#[test]
fn test_priority_parse_and_default() {
    assert_eq!(Priority::default(), Priority::P2);
    assert_eq!("P0".parse::<Priority>().unwrap(), Priority::P0);
    assert_eq!("P3".parse::<Priority>().unwrap(), Priority::P3);
    assert!("p1".parse::<Priority>().is_err());
    assert!("P4".parse::<Priority>().is_err());
}

#[test]
fn test_ids_are_prefixed_uuid_v7() {
    let task_id = new_task_id();
    let item_id = new_item_id();
    assert!(task_id.starts_with("task-"));
    assert!(item_id.starts_with("item-"));
    assert_eq!(
        uuid::Uuid::parse_str(task_id.trim_start_matches("task-"))
            .unwrap()
            .get_version_num(),
        7
    );
}

#[test]
fn test_ids_reject_wrong_prefix_paths_and_versions() {
    let v4 = format!("task-{}", uuid::Uuid::new_v4());
    let legacy_goal = format!("goal-{}", uuid::Uuid::now_v7());
    assert!(validate_task_id(&v4).is_err());
    assert!(validate_task_id(&legacy_goal).is_err());
    assert!(validate_task_id("task-../../etc/passwd").is_err());
    assert!(validate_task_id("task-").is_err());
    assert!(validate_task_id(&new_task_id()).is_ok());
}

#[test]
fn test_acceptance_complete() {
    let mut candidate = task(new_task_id(), TaskStatus::Verifying, Vec::new());
    assert!(!candidate.acceptance_complete(), "no items is incomplete");
    candidate.items = vec![
        item(new_item_id(), "a", ItemStatus::Done),
        item(new_item_id(), "b", ItemStatus::Skipped),
    ];
    assert!(candidate.acceptance_complete());
    candidate.items[0].status = ItemStatus::Pending;
    assert!(!candidate.acceptance_complete());
    candidate.items[0].status = ItemStatus::Skipped;
    assert!(
        !candidate.acceptance_complete(),
        "at least one done required"
    );
}

#[test]
fn test_dependency_cycle_detection_reports_path() {
    let a = new_task_id();
    let b = new_task_id();
    let c = new_task_id();
    let board = vec![
        task(a.clone(), TaskStatus::Pending, vec![b.clone()]),
        task(b.clone(), TaskStatus::Pending, vec![c.clone()]),
        task(c.clone(), TaskStatus::Pending, vec![a.clone()]),
    ];
    let cycle = find_dependency_cycle(&board).expect("cycle");
    assert_eq!(cycle.first(), cycle.last());
    assert_eq!(cycle.len(), 4, "a -> b -> c -> a");
    assert!(cycle.contains(&a) && cycle.contains(&b) && cycle.contains(&c));
}

#[test]
fn test_board_validation_allows_done_while_other_tasks_open() {
    let done = task(new_task_id(), TaskStatus::Done, Vec::new());
    let pending = task(new_task_id(), TaskStatus::Pending, Vec::new());
    validate_board(&[done, pending]).expect("done 不要求其他 task terminal");
}

#[test]
fn test_board_validation_requires_global_dependencies_and_rejects_cycles() {
    let dependency = new_task_id();
    let dependent = new_task_id();
    let board = vec![
        task(dependency.clone(), TaskStatus::Done, Vec::new()),
        task(
            dependent.clone(),
            TaskStatus::Pending,
            vec![dependency.clone()],
        ),
    ];
    validate_board(&board).expect("跨任意 task 依赖允许");

    let unknown = task(new_task_id(), TaskStatus::Pending, vec![new_task_id()]);
    let error = validate_board(&[unknown]).unwrap_err();
    assert_eq!(error.kind(), KanbanErrorKind::DependencyUnmet);
    assert!(error.to_string().contains("depends on unknown task"));

    let self_dep = new_task_id();
    let error =
        validate_board(&[task(self_dep.clone(), TaskStatus::Pending, vec![self_dep])]).unwrap_err();
    assert_eq!(error.kind(), KanbanErrorKind::DependencyCycle);

    let duplicate = dependency.clone();
    let error = validate_board(&[
        task(dependency.clone(), TaskStatus::Done, Vec::new()),
        task(
            dependent.clone(),
            TaskStatus::Pending,
            vec![dependency, duplicate],
        ),
    ])
    .unwrap_err();
    assert_eq!(error.kind(), KanbanErrorKind::InvalidArgument);

    let a = new_task_id();
    let b = new_task_id();
    let error = validate_board(&[
        task(a.clone(), TaskStatus::Pending, vec![b.clone()]),
        task(b.clone(), TaskStatus::Pending, vec![a]),
    ])
    .unwrap_err();
    assert_eq!(error.kind(), KanbanErrorKind::DependencyCycle);
}

#[test]
fn test_item_ids_are_unique_per_task_not_per_board() {
    let shared_item = new_item_id();
    let first = new_task_id();
    let second = new_task_id();
    let mut task_a = task(first.clone(), TaskStatus::Pending, Vec::new());
    task_a.items = vec![item(shared_item.clone(), "a", ItemStatus::Pending)];
    let mut task_b = task(second.clone(), TaskStatus::Pending, Vec::new());
    task_b.items = vec![item(shared_item.clone(), "b", ItemStatus::Pending)];
    validate_board(&[task_a, task_b]).expect("两个 task 可以有相同 item id");

    let mut duplicate_task = task(new_task_id(), TaskStatus::Pending, Vec::new());
    duplicate_task.items = vec![
        item(shared_item.clone(), "a", ItemStatus::Pending),
        item(shared_item, "b", ItemStatus::Pending),
    ];
    let error = validate_task_structure(&duplicate_task).unwrap_err();
    assert_eq!(error.kind(), KanbanErrorKind::InvalidArgument);
    assert!(error.to_string().contains("duplicate item id"));
}

#[test]
fn test_task_structure_requires_timestamps_and_allows_owner_session() {
    let mut candidate = task(new_task_id(), TaskStatus::Pending, Vec::new());
    candidate.owner_session = Some("01a25".to_string());
    validate_task_structure(&candidate).expect("owner_session 可选");

    candidate.created = "not-a-time".to_string();
    let error = validate_task_structure(&candidate).unwrap_err();
    assert_eq!(error.kind(), KanbanErrorKind::InvalidArgument);
}

#[test]
fn test_blocked_by_only_accepts_done_and_cancelled_never_satisfies() {
    let done_id = new_task_id();
    let cancelled_id = new_task_id();
    let pending_id = new_task_id();
    let dependent_id = new_task_id();
    let board = vec![
        task(done_id.clone(), TaskStatus::Done, Vec::new()),
        task(cancelled_id.clone(), TaskStatus::Cancelled, Vec::new()),
        task(pending_id.clone(), TaskStatus::Pending, Vec::new()),
        task(
            dependent_id.clone(),
            TaskStatus::Pending,
            vec![pending_id.clone(), done_id.clone(), cancelled_id.clone()],
        ),
    ];
    let done_ids: HashSet<&str> = completed_task_ids(&board);
    assert_eq!(
        board[3].blocked_by(&board),
        vec![pending_id, cancelled_id.clone()],
        "blocked_by 只认 done；cancelled 永不满足"
    );
    assert_eq!(board[3].blocked_by_in(&done_ids).len(), 2);
}

#[test]
fn test_tasks_sort_by_priority_then_created_then_id() {
    let mut board = vec![
        task_with_created(
            "task-c".into(),
            TaskStatus::Pending,
            vec![],
            "2026-01-02T00:00:00Z",
        ),
        task_with_created(
            "task-b".into(),
            TaskStatus::Pending,
            vec![],
            "2026-01-01T00:00:00Z",
        ),
        task_with_created(
            "task-a".into(),
            TaskStatus::Pending,
            vec![],
            "2026-01-01T00:00:00Z",
        ),
    ];
    board[0].priority = Priority::P2;
    board[1].priority = Priority::P2;
    board[2].priority = Priority::P0;
    sort_tasks(&mut board);
    let ids: Vec<&str> = board.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids, ["task-a", "task-b", "task-c"]);
}

#[test]
fn test_normalize_notes_trims_boundaries_but_keeps_inner_blank_lines() {
    let notes = "\n\n## not a heading? no: ###\nline one\n\nline two\n\n";
    let normalized = normalize_notes(notes).unwrap();
    assert_eq!(
        normalized,
        "## not a heading? no: ###\nline one\n\nline two"
    );
    assert_eq!(normalize_notes("\n \n"), None);
}

#[test]
fn test_kanban_error_display_contains_code_path_and_line() {
    let error = crate::types::KanbanError::parse(
        Some(std::path::Path::new("board.md")),
        7,
        "unknown field",
    );
    assert_eq!(error.kind(), KanbanErrorKind::ParseError);
    let rendered = error.to_string();
    assert!(rendered.contains("parse_error"));
    assert!(rendered.contains("board.md:7"));
    assert!(rendered.contains("unknown field"));
}

#[test]
fn long_dependency_chain_preserves_the_first_back_edge_path() {
    let count = 12_000;
    let mut board: Vec<Task> = (0..count)
        .map(|i| {
            let deps = (i + 1 < count).then(|| (i + 1).to_string());
            task(
                i.to_string(),
                TaskStatus::Pending,
                deps.into_iter().collect(),
            )
        })
        .collect();
    assert_eq!(find_dependency_cycle(&board), None);
    board[count - 1].depends_on.push((count - 3).to_string());
    assert_eq!(
        find_dependency_cycle(&board).unwrap(),
        [count - 3, count - 2, count - 1, count - 3].map(|i| i.to_string())
    );
}

#[test]
fn batch_dependencies_keep_unmet_ids_in_declared_order() {
    let board = vec![
        task("a".into(), TaskStatus::Cancelled, vec![]),
        task("b".into(), TaskStatus::Done, vec![]),
        task("c".into(), TaskStatus::Pending, vec![]),
    ];
    let dependent = task(
        "d".into(),
        TaskStatus::Pending,
        ["c", "b", "missing", "a"].map(String::from).to_vec(),
    );
    assert_eq!(
        dependent.blocked_by_in(&completed_task_ids(&board)),
        ["c", "missing", "a"]
    );
}
