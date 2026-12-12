//! Kanban 状态机、id 与结构校验的单元测试。

use crate::types::{
    find_dependency_cycle, new_goal_id, new_item_id, new_task_id, normalize_notes, Goal,
    GoalStatus, Item, ItemStatus, KanbanErrorKind, Priority, Task, TaskStatus,
};

fn timestamp() -> String {
    "2026-12-10T02:30:00Z".to_string()
}

fn task(id: String, status: TaskStatus, depends_on: Vec<String>) -> Task {
    Task {
        id,
        title: "task".to_string(),
        status,
        priority: Priority::P2,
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

fn goal(tasks: Vec<Task>) -> Goal {
    Goal {
        version: 1,
        title: "goal".to_string(),
        id: new_goal_id(),
        status: GoalStatus::Active,
        priority: Priority::P2,
        created: timestamp(),
        updated: timestamp(),
        owner_session: None,
        description: None,
        tasks,
    }
}

#[test]
fn test_goal_transition_matrix_matches_design() {
    use GoalStatus::{Active, Cancelled, Done, Paused};
    assert!(Active.can_transition_to(Paused));
    assert!(Active.can_transition_to(Done));
    assert!(Active.can_transition_to(Cancelled));
    assert!(Active.can_transition_to(Active));

    assert!(Paused.can_transition_to(Active));
    assert!(Paused.can_transition_to(Cancelled));
    assert!(!Paused.can_transition_to(Done));

    assert!(!Done.can_transition_to(Active));
    assert!(!Done.can_transition_to(Paused));
    assert!(!Cancelled.can_transition_to(Active));
    assert!(Done.is_terminal());
    assert!(Cancelled.is_terminal());
    assert!(!Paused.is_terminal());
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
fn test_priority_parse_and_default() {
    assert_eq!(Priority::default(), Priority::P2);
    assert_eq!("P0".parse::<Priority>().unwrap(), Priority::P0);
    assert_eq!("P3".parse::<Priority>().unwrap(), Priority::P3);
    assert!("p1".parse::<Priority>().is_err());
    assert!("P4".parse::<Priority>().is_err());
}

#[test]
fn test_ids_are_prefixed_uuid_v7() {
    let goal_id = new_goal_id();
    let task_id = new_task_id();
    let item_id = new_item_id();
    assert!(goal_id.starts_with("goal-"));
    assert!(task_id.starts_with("task-"));
    assert!(item_id.starts_with("item-"));
    assert_eq!(
        uuid::Uuid::parse_str(goal_id.trim_start_matches("goal-"))
            .unwrap()
            .get_version_num(),
        7
    );
}

#[test]
fn test_ids_reject_wrong_prefix_paths_and_versions() {
    let v4 = format!("goal-{}", uuid::Uuid::new_v4());
    assert!(crate::types::validate_goal_id(&v4).is_err());
    assert!(crate::types::validate_task_id(&new_goal_id()).is_err());
    assert!(crate::types::validate_goal_id("goal-../../etc/passwd").is_err());
    assert!(crate::types::validate_goal_id("goal-").is_err());
    assert!(crate::types::validate_goal_id(&new_goal_id()).is_ok());
}

#[test]
fn test_acceptance_complete() {
    let mut candidate = task(new_task_id(), TaskStatus::Verifying, Vec::new());
    assert!(!candidate.acceptance_complete(), "no items is incomplete");
    candidate.items = vec![
        Item {
            id: new_item_id(),
            text: "a".into(),
            status: ItemStatus::Done,
        },
        Item {
            id: new_item_id(),
            text: "b".into(),
            status: ItemStatus::Skipped,
        },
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
    let goal = goal(vec![
        task(a.clone(), TaskStatus::Pending, vec![b.clone()]),
        task(b.clone(), TaskStatus::Pending, vec![c.clone()]),
        task(c.clone(), TaskStatus::Pending, vec![a.clone()]),
    ]);
    let cycle = find_dependency_cycle(&goal).expect("cycle");
    assert_eq!(cycle.first(), cycle.last());
    assert_eq!(cycle.len(), 4, "a -> b -> c -> a");
    assert!(cycle.contains(&a) && cycle.contains(&b) && cycle.contains(&c));
}

#[test]
fn test_goal_completion_blockers() {
    let pending = new_task_id();
    let done = new_task_id();
    let mut goal = goal(vec![
        task(pending.clone(), TaskStatus::Pending, Vec::new()),
        task(done, TaskStatus::Done, Vec::new()),
    ]);
    let blockers = goal.completion_blockers();
    assert_eq!(blockers.len(), 1);
    assert!(blockers[0].contains(&pending));

    goal.tasks.clear();
    assert!(
        !goal.completion_blockers().is_empty(),
        "empty goal is blocked"
    );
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
    let mut board = goal(
        (0..count)
            .map(|i| {
                let deps = (i + 1 < count).then(|| (i + 1).to_string());
                task(
                    i.to_string(),
                    TaskStatus::Pending,
                    deps.into_iter().collect(),
                )
            })
            .collect(),
    );
    assert_eq!(find_dependency_cycle(&board), None);
    board.tasks[count - 1]
        .depends_on
        .push((count - 3).to_string());
    assert_eq!(
        find_dependency_cycle(&board).unwrap(),
        [count - 3, count - 2, count - 1, count - 3].map(|i| i.to_string())
    );
}

#[test]
fn batch_dependencies_keep_unmet_ids_in_declared_order() {
    let board = goal(vec![
        task("a".into(), TaskStatus::Cancelled, vec![]),
        task("b".into(), TaskStatus::Done, vec![]),
        task("c".into(), TaskStatus::Pending, vec![]),
    ]);
    let dependent = task(
        "d".into(),
        TaskStatus::Pending,
        ["c", "b", "missing", "a"].map(String::from).to_vec(),
    );
    assert_eq!(
        dependent.blocked_by_in(&board.completed_task_ids()),
        ["c", "missing", "a"]
    );
}
