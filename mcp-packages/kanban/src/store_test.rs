//! Kanban store：目录语义、原子写失败保留原文件、读取不修复与旧 goal 文件忽略。

use std::fs;

use crate::parser::render_task;
use crate::snapshot::snapshot_from_tasks;
use crate::store::{task_file_stem, write_atomic_with_temp, KanbanStore};
use crate::types::{
    new_item_id, new_task_id, validate_task_id, Item, ItemStatus, Priority, Task, TaskStatus,
};

const TS: &str = "2026-12-10T02:30:00Z";

fn task_with(id: String, title: &str, priority: Priority, created: &str) -> Task {
    Task {
        id,
        title: title.to_string(),
        status: TaskStatus::Pending,
        priority,
        created: created.to_string(),
        updated: TS.to_string(),
        owner_session: None,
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
    }
}

fn sample_task() -> Task {
    task_with(new_task_id(), "Store task", Priority::P1, TS)
}

fn legacy_goal_bytes() -> String {
    format!(
        "# Goal: legacy\n\n- version: 1\n- id: goal-{}\n- status: active\n- priority: P2\n- created: {TS}\n- updated: {TS}\n",
        uuid::Uuid::now_v7()
    )
}

#[test]
fn test_kanban_store_missing_directory_is_empty_board() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    assert!(store.load_board().unwrap().is_empty());

    let missing = new_task_id();
    let error = store.load_task(&missing).unwrap_err();
    assert_eq!(error.code(), "not_found");
    assert!(error.path().is_some());
}

#[test]
fn test_kanban_store_save_load_round_trip_and_path() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();

    store.save_task(std::slice::from_ref(&task), &task).unwrap();
    let path = store.task_path(&task.id).unwrap();
    assert_eq!(
        path,
        directory
            .path()
            .join(".peri")
            .join("kanban")
            .join(format!("{}.md", task.id))
    );
    assert!(path.exists());
    assert_eq!(store.load_task(&task.id).unwrap(), task);
    assert_eq!(store.load_board().unwrap(), vec![task]);
}

#[test]
fn test_kanban_store_load_board_sorts_priority_created_id() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let a = task_with(new_task_id(), "A", Priority::P2, "2026-01-02T00:00:00Z");
    let b = task_with(new_task_id(), "B", Priority::P2, "2026-01-01T00:00:00Z");
    let c = task_with(new_task_id(), "C", Priority::P0, "2026-01-03T00:00:00Z");
    for task in [&a, &b, &c] {
        store.save_task(std::slice::from_ref(task), task).unwrap();
    }
    let loaded = store.load_board().unwrap();
    let ids: Vec<&str> = loaded.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(ids, [c.id.as_str(), b.id.as_str(), a.id.as_str()]);

    // 同 priority 且 created 相同时按 id 升序。
    let d = task_with(new_task_id(), "D", Priority::P3, "2026-01-01T00:00:00Z");
    let e = task_with(new_task_id(), "E", Priority::P3, "2026-01-01T00:00:00Z");
    for task in [&d, &e] {
        store.save_task(std::slice::from_ref(task), task).unwrap();
    }
    let mut tie_ids = [d.id.clone(), e.id.clone()];
    tie_ids.sort();
    let loaded = store.load_board().unwrap();
    let ids: Vec<&str> = loaded.iter().map(|task| task.id.as_str()).collect();
    let tail = &ids[ids.len() - 2..];
    assert_eq!(tail, [tie_ids[0].as_str(), tie_ids[1].as_str()]);
}

#[test]
fn test_kanban_store_read_does_not_repair_file() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task_id = new_task_id();
    let path = store.task_path(&task_id).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let broken = "# Task: broken\n\n- id: task-0193\n";
    fs::write(&path, broken).unwrap();

    let error = store.load_task(&task_id).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        broken,
        "读取失败不得改写原文件"
    );
}

#[test]
fn test_kanban_store_atomic_write_failure_preserves_original() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("task.md");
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
fn test_kanban_store_task_id_must_match_file_name() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();
    let other_id = new_task_id();
    let path = store.task_path(&other_id).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, render_task(&task).unwrap()).unwrap();

    let error = store.load_board().unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert!(error.to_string().contains("does not match file name"));
}

#[test]
fn test_kanban_store_ignores_non_task_files() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();
    store.save_task(std::slice::from_ref(&task), &task).unwrap();

    let kanban_dir = store.kanban_dir();
    fs::write(kanban_dir.join("notes.txt"), "not a task").unwrap();
    fs::write(kanban_dir.join("handoff.md"), "not a task").unwrap();
    fs::write(kanban_dir.join(format!(".{}.md.tmp.1", task.id)), "temp").unwrap();

    let board = store.load_board().unwrap();
    assert_eq!(board.len(), 1);
    assert_eq!(board[0].id, task.id);
}

#[test]
fn test_legacy_goal_files_are_ignored_without_error() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();
    store.save_task(std::slice::from_ref(&task), &task).unwrap();

    let kanban_dir = store.kanban_dir();
    // 内容故意损坏（非 UTF-8）：load_board 连 read_to_string 都不应调用。
    fs::write(
        kanban_dir.join(format!("goal-{}.md", uuid::Uuid::now_v7())),
        [0xff_u8, 0xfe],
    )
    .unwrap();
    fs::write(
        kanban_dir.join(format!("goal-{}.md", uuid::Uuid::now_v7())),
        legacy_goal_bytes(),
    )
    .unwrap();

    let board = store.load_board().unwrap();
    assert_eq!(board, vec![task]);
}

#[test]
fn test_board_with_only_legacy_goal_files_is_empty() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let kanban_dir = store.kanban_dir();
    fs::create_dir_all(&kanban_dir).unwrap();
    fs::write(
        kanban_dir.join(format!("goal-{}.md", uuid::Uuid::now_v7())),
        legacy_goal_bytes(),
    )
    .unwrap();

    let board = store.load_board().unwrap();
    assert!(board.is_empty());
    let snapshot = snapshot_from_tasks(&board);
    assert!(snapshot.tasks.is_empty());
    assert_eq!(snapshot.revision, 0);
}

#[test]
fn test_legacy_goal_file_is_not_deleted_or_modified() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();
    store.save_task(std::slice::from_ref(&task), &task).unwrap();

    let legacy_path = store
        .kanban_dir()
        .join(format!("goal-{}.md", uuid::Uuid::now_v7()));
    let legacy = legacy_goal_bytes();
    fs::write(&legacy_path, &legacy).unwrap();

    let board = store.load_board().unwrap();
    assert_eq!(board.len(), 1);

    let mut second = sample_task();
    second.title = "Second".to_string();
    let mut next_board = vec![task, second.clone()];
    next_board.sort_by(|left, right| left.id.cmp(&right.id));
    store.save_task(&next_board, &second).unwrap();

    assert!(legacy_path.exists(), "旧 goal 文件不得被删除");
    assert_eq!(
        fs::read_to_string(&legacy_path).unwrap(),
        legacy,
        "旧 goal 文件字节不得改变"
    );
}

#[test]
fn test_legacy_goal_files_do_not_change_revision() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();
    store.save_task(std::slice::from_ref(&task), &task).unwrap();

    let before = snapshot_from_tasks(&store.load_board().unwrap()).revision;
    fs::write(
        store
            .kanban_dir()
            .join(format!("goal-{}.md", uuid::Uuid::now_v7())),
        legacy_goal_bytes(),
    )
    .unwrap();
    let after = snapshot_from_tasks(&store.load_board().unwrap()).revision;
    assert_eq!(before, after);
    assert_ne!(before, 0);

    // task 内容变化必须改变 revision。
    let mut changed = task.clone();
    changed.title = "Changed title".to_string();
    store
        .save_task(std::slice::from_ref(&changed), &changed)
        .unwrap();
    let changed_revision = snapshot_from_tasks(&store.load_board().unwrap()).revision;
    assert_ne!(changed_revision, before);
}

#[test]
fn test_goal_id_is_rejected_before_file_access() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let kanban_dir = store.kanban_dir();
    fs::create_dir_all(&kanban_dir).unwrap();
    let goal_id = format!("goal-{}", uuid::Uuid::now_v7());
    let legacy_path = kanban_dir.join(format!("{goal_id}.md"));
    let legacy = legacy_goal_bytes();
    fs::write(&legacy_path, &legacy).unwrap();

    let error = store.task_path(&goal_id).unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    let error = store.load_task(&goal_id).unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    assert_eq!(fs::read_to_string(&legacy_path).unwrap(), legacy);
}

#[test]
fn test_task_file_with_goal_header_is_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task_id = new_task_id();
    let path = store.task_path(&task_id).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, legacy_goal_bytes()).unwrap();

    let error = store.load_board().unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.path(), Some(path.as_path()));
}

#[test]
fn test_invalid_task_file_name_is_a_parse_error() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let kanban_dir = store.kanban_dir();
    fs::create_dir_all(&kanban_dir).unwrap();
    let path = kanban_dir.join("task-not-a-uuid.md");
    fs::write(&path, "# Task: bad name\n").unwrap();

    let error = store.load_board().unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.path(), Some(path.as_path()));
    assert_eq!(error.line(), Some(1));
    assert!(error.to_string().contains("invalid task file name"));
}

#[test]
fn test_kanban_store_rejects_invalid_task_ids() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let legacy_goal = format!("goal-{}", uuid::Uuid::now_v7());
    for invalid in [
        "../evil",
        "task-../../etc/passwd",
        "task-0193",
        "task-",
        legacy_goal.as_str(),
    ] {
        let error = store.task_path(invalid).unwrap_err();
        assert_eq!(error.code(), "invalid_argument", "id: {invalid}");
        assert!(validate_task_id(invalid).is_err());
    }
}

#[test]
fn test_kanban_store_operation_lock_is_shared_per_workspace_root() {
    let directory = tempfile::tempdir().unwrap();
    let first = KanbanStore::new(directory.path());
    let second = KanbanStore::new(directory.path());
    assert!(
        std::sync::Arc::ptr_eq(&first.operation_lock(), &second.operation_lock()),
        "同一 workspace root 的新 store 必须命中同一把进程级锁"
    );
}

#[test]
fn operation_lock_lives_only_as_long_as_its_users() {
    use std::sync::Arc;

    let directory = tempfile::tempdir().unwrap();
    let handle = KanbanStore::new(directory.path()).operation_lock();
    let weak = Arc::downgrade(&handle);
    let other = KanbanStore::new(directory.path().join("."));
    assert!(Arc::ptr_eq(&handle, &other.operation_lock()));
    drop(handle);
    assert!(weak.upgrade().is_some());
    drop(other);
    assert!(weak.upgrade().is_none());
}

#[test]
fn test_kanban_store_commit_check_cancels_before_rename() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();
    store.save_task(std::slice::from_ref(&task), &task).unwrap();
    let mut changed = task.clone();
    changed.title = "changed".to_string();

    // 前两次检查（save 入口、临时文件创建前）通过，第三次检查（rename 前）取消。
    let checks = AtomicUsize::new(0);
    let error = store
        .save_task_with_check(std::slice::from_ref(&changed), &changed, &|| {
            checks.fetch_add(1, Ordering::SeqCst) < 2
        })
        .unwrap_err();
    assert_eq!(error.code(), "io_error");
    assert!(error.to_string().contains("cancelled before commit"));
    assert_eq!(checks.load(Ordering::SeqCst), 3);
    assert_eq!(store.load_task(&task.id).unwrap().title, "Store task");
    let leftovers: Vec<_> = fs::read_dir(store.kanban_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "取消后必须清理临时文件: {leftovers:?}"
    );
}

#[test]
fn test_kanban_store_commit_check_allows_write() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();
    store.save_task(std::slice::from_ref(&task), &task).unwrap();
    let mut changed = task.clone();
    changed.title = "committed".to_string();

    store
        .save_task_with_check(std::slice::from_ref(&changed), &changed, &|| true)
        .unwrap();
    assert_eq!(store.load_task(&task.id).unwrap().title, "committed");
}

#[test]
fn test_save_task_rejects_task_not_in_board_or_invalid_board() {
    let directory = tempfile::tempdir().unwrap();
    let store = KanbanStore::new(directory.path());
    let task = sample_task();
    let outsider = sample_task();
    let error = store
        .save_task(std::slice::from_ref(&task), &outsider)
        .unwrap_err();
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("not part of the board"));

    let mut dangling = sample_task();
    dangling.depends_on = vec![new_task_id()];
    let error = store
        .save_task(std::slice::from_ref(&dangling), &dangling)
        .unwrap_err();
    assert_eq!(error.code(), "dependency_unmet");

    let mut a = sample_task();
    let mut b = sample_task();
    a.depends_on = vec![b.id.clone()];
    b.depends_on = vec![a.id.clone()];
    let board = vec![a.clone(), b];
    let error = store.save_task(&board, &a).unwrap_err();
    assert_eq!(error.code(), "dependency_cycle");
}

#[cfg(unix)]
#[test]
fn test_kanban_store_rejects_non_utf8_task_file_name() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    let mut name = OsString::from_vec(b"task-\xff".to_vec());
    name.push(".md");
    let path = PathBuf::from(name);

    let error = task_file_stem(&path).unwrap_err();
    assert_eq!(error.code(), "parse_error");
    assert_eq!(error.path(), Some(path.as_path()));
    assert!(error.to_string().contains("UTF-8"));
}
