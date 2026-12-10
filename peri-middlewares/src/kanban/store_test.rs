//! Kanban store：目录语义、原子写失败保留原文件、读取不修复。

use std::fs;

use crate::kanban::parser::render_goal;
use crate::kanban::store::{write_atomic_with_temp, KanbanStore};
use crate::kanban::types::{
    new_goal_id, new_item_id, new_task_id, Goal, GoalStatus, Item, ItemStatus, Priority, Task,
    TaskStatus,
};

const TS: &str = "2026-12-10T02:30:00Z";

fn sample_goal() -> Goal {
    Goal {
        version: 1,
        title: "Store goal".to_string(),
        id: new_goal_id(),
        status: GoalStatus::Active,
        priority: Priority::P1,
        created: TS.to_string(),
        updated: TS.to_string(),
        owner_session: None,
        description: None,
        tasks: vec![Task {
            id: new_task_id(),
            title: "Task".to_string(),
            status: TaskStatus::Pending,
            priority: Priority::P2,
            assignee: None,
            depends_on: Vec::new(),
            attempts: 0,
            executor_task_id: None,
            child_thread_id: None,
            verifier_task_id: None,
            result: None,
            reason: None,
            description: None,
            notes: None,
            items: vec![Item {
                id: new_item_id(),
                text: "acceptance".to_string(),
                status: ItemStatus::Pending,
            }],
        }],
    }
}

#[test]
fn test_kanban_store_missing_directory_is_empty_board() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    assert!(store.load_all_goals().unwrap().is_empty());

    let missing = new_goal_id();
    let error = store.load_goal(&missing).unwrap_err();
    assert_eq!(error.code(), "not_found");
    assert!(error.path().is_some());
}

#[test]
fn test_kanban_store_save_load_round_trip_and_path() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let goal = sample_goal();

    store.save_goal(&goal).unwrap();
    let path = store.goal_path(&goal.id).unwrap();
    assert_eq!(
        path,
        directory
            .path()
            .join(".peri")
            .join("kanban")
            .join(format!("{}.md", goal.id))
    );
    assert!(path.exists());
    assert_eq!(store.load_goal(&goal.id).unwrap(), goal);
    assert_eq!(store.load_all_goals().unwrap(), vec![goal]);
}

#[test]
fn test_kanban_store_read_does_not_repair_file() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let goal_id = new_goal_id();
    let path = store.goal_path(&goal_id).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "# Goal: broken\n\n- version: 1\n").unwrap();

    let error = store.load_goal(&goal_id).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "# Goal: broken\n\n- version: 1\n",
        "读取失败不得改写原文件"
    );
}

#[test]
fn test_kanban_store_atomic_write_failure_preserves_original() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("goal.md");
    fs::write(&target, "original content").unwrap();

    // 预先占住临时路径为目录：create_new 失败，写入未触碰目标文件。
    let occupied_temp = directory.path().join("occupied-temp");
    fs::create_dir(&occupied_temp).unwrap();

    let error = write_atomic_with_temp(&target, "new content", &occupied_temp).unwrap_err();
    assert_eq!(error.code(), "io_error");
    assert_eq!(fs::read_to_string(&target).unwrap(), "original content");
    assert!(occupied_temp.is_dir(), "预先存在的临时路径不应被清理");
}

#[test]
fn test_kanban_store_goal_id_must_match_file_name() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let goal = sample_goal();
    let other_id = new_goal_id();
    let path = store.goal_path(&other_id).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, render_goal(&goal).unwrap()).unwrap();

    let error = store.load_all_goals().unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("does not match file name"));
}

#[test]
fn test_kanban_store_ignores_non_goal_files() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let goal = sample_goal();
    store.save_goal(&goal).unwrap();

    let kanban_dir = store.kanban_dir();
    fs::write(kanban_dir.join("notes.txt"), "not a goal").unwrap();
    fs::write(kanban_dir.join(format!(".{}.md.tmp.1", goal.id)), "temp").unwrap();

    let goals = store.load_all_goals().unwrap();
    assert_eq!(goals.len(), 1);
    assert_eq!(goals[0].id, goal.id);
}

#[test]
fn test_kanban_store_rejects_invalid_goal_ids() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    for invalid in ["../evil", "goal-../../etc/passwd", "task-0193", "goal-"] {
        let error = store.goal_path(invalid).unwrap_err();
        assert_eq!(error.code(), "invalid_argument", "id: {invalid}");
    }
}
