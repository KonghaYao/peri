//! `Kanban` 工具：会话归属、并发锁与提交边界。

use peri_agent::tools::{BaseTool, ToolContext};
use serde_json::{json, Value};

use super::tool_test_support::{
    add_task, call, create_goal, err, mark_running, mark_verifying, ok, task_detail, Fixture,
};
use crate::tool::KanbanTool;
use crate::types::GoalStatus;

#[tokio::test]
async fn test_kanban_tool_records_owner_session() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let mut ctx = ToolContext::new(&[], ".");
    ctx.session_id = Some("session-01a25".to_string());
    let text = tool
        .invoke(json!({"action": "create_goal", "title": "Owned goal"}), ctx)
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&text).unwrap();
    let goal_id = response["goal"]["id"].as_str().unwrap();
    let goal = tool.store().load_goal(goal_id).unwrap();
    assert_eq!(goal.owner_session.as_deref(), Some("session-01a25"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_kanban_tool_instances_share_operation_lock_across_threads() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_path_buf();
    let tool_a = std::sync::Arc::new(KanbanTool::new(&root));
    let tool_b = std::sync::Arc::new(KanbanTool::new(&root));
    assert!(
        std::sync::Arc::ptr_eq(&tool_a.operation_lock(), &tool_b.operation_lock()),
        "每 turn 新建的 tool 必须共享同一 workspace 锁"
    );

    let goal_id = create_goal(&tool_a, "Concurrent board", "P1").await;
    let mut handles = Vec::new();
    for (worker, tool) in [(0, tool_a.clone()), (1, tool_b.clone())] {
        let goal_id = goal_id.clone();
        handles.push(tokio::spawn(async move {
            for sequence in 0..20 {
                ok(
                    &tool,
                    json!({
                        "action": "add_task",
                        "goal_id": goal_id,
                        "title": format!("task-{worker}-{sequence}"),
                    }),
                )
                .await;
            }
        }));
    }
    for handle in handles {
        handle.await.unwrap();
    }

    let goal = tool_a.store().load_goal(&goal_id).unwrap();
    assert_eq!(goal.tasks.len(), 40, "并发 add_task 不得丢失更新");
    let unique: std::collections::HashSet<_> =
        goal.tasks.iter().map(|task| task.id.clone()).collect();
    assert_eq!(unique.len(), 40, "并发写入不得产生重复 task id");
}

#[tokio::test]
async fn concurrent_processes_keep_both_sets_of_tasks() {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    const GOAL: &str = "PERI_TEST_KANBAN_WRITER_GOAL";
    const READY: &str = "writer-ready";
    const COUNT: usize = 8;

    async fn write_tasks(tool: &KanbanTool, goal: &str, writer: &str) {
        for sequence in 0..COUNT {
            add_task(
                tool,
                goal,
                &format!("{writer}-{sequence}"),
                None,
                None,
                None,
            )
            .await;
        }
    }

    if let Ok(goal_id) = std::env::var(GOAL) {
        let tool = KanbanTool::new(std::env::current_dir().unwrap());
        // 独立进程没有共享内存锁，父进程持有的文件锁仍须挡住本次写入。
        let busy = tool
            .store()
            .begin_write_with_wait(&AtomicBool::new(false), Duration::ZERO)
            .unwrap_err();
        assert_eq!(busy.code(), "io_error");
        assert!(busy.message().contains("lock is busy"));
        std::fs::write(READY, []).unwrap();
        write_tasks(&tool, &goal_id, "child").await;
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let tool = KanbanTool::new(root.path());
    let goal_id = create_goal(&tool, "Shared board", "P1").await;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(tool.store().kanban_dir().join(".write.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tool_invocation_test::concurrent_processes_keep_both_sets_of_tasks",
        ])
        .current_dir(root.path())
        .env("HOME", root.path())
        .env(GOAL, &goal_id)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let ready = root.path().join(READY);
    peri_time::timeout(Duration::from_secs(10), async {
        while !ready.exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "writer exited before lock check"
            );
            peri_time::sleep(Duration::from_millis(5)).await;
        }
        drop(lock);
        write_tasks(&tool, &goal_id, "parent").await;
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .expect("cross-process kanban writers did not finish");

    let goal = tool.store().load_goal(&goal_id).unwrap();
    assert_eq!(goal.tasks.len(), 2 * COUNT);
    for writer in ["parent", "child"] {
        for sequence in 0..COUNT {
            let title = format!("{writer}-{sequence}");
            assert!(goal.tasks.iter().any(|task| task.title == title), "{title}");
        }
    }
}

#[tokio::test]
async fn competing_dispatch_receipts_cannot_replace_the_first_running_binding() {
    let directory = tempfile::tempdir().unwrap();
    let tool = &KanbanTool::new(directory.path());
    let other = KanbanTool::new(directory.path());
    let goal_id = create_goal(tool, "Shared", "P1").await;
    let task_id = add_task(tool, &goal_id, "One owner", Some(vec!["check"]), None, None).await;
    let update = json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id});
    let mut ready = update.clone();
    ready["status"] = json!("ready");
    ok(tool, ready).await;
    let dispatch = |name: &str| {
        let mut args = update.clone();
        args["status"] = json!("running");
        args["executor_task_id"] = json!(format!("bg-{name}"));
        args["child_thread_id"] = json!(format!("thread-{name}"));
        args["notes"] = json!(name);
        args
    };
    let (first, second) = tokio::join!(call(tool, dispatch("a")), call(&other, dispatch("b")));
    let (winner, conflict) = match (first, second) {
        (Ok(winner), Err(error)) | (Err(error), Ok(winner)) => (winner, error),
        pair => panic!("expected one accepted dispatch and one conflict: {pair:?}"),
    };
    assert_eq!(conflict.code(), "invalid_transition");
    assert!(conflict.message().contains("executor_task_id"));
    let detail = task_detail(tool, &goal_id, &task_id).await;
    let name = detail["task"]["notes"].as_str().unwrap();
    let accepted = dispatch(name);
    assert_eq!(
        winner["task"]["child_thread_id"],
        accepted["child_thread_id"]
    );
    assert_eq!(
        winner["task"]["executor_task_id"],
        accepted["executor_task_id"]
    );
    assert_eq!(winner["task"]["attempts"], 1);
    assert_eq!(
        ok(&other, accepted).await,
        winner,
        "重放回执不重写时间或次数"
    );

    for (field, value) in [("child_thread_id", "other"), ("executor_task_id", " ")] {
        let mut request = update.clone();
        request[field] = json!(value);
        request["notes"] = json!("must not be written");
        let failure = err(&other, request).await;
        assert_eq!(failure.code(), "invalid_transition");
        assert!(failure.message().contains(field));
    }
    assert_eq!(task_detail(tool, &goal_id, &task_id).await, detail);
}

#[tokio::test]
async fn verification_receipt_is_stable_until_the_next_attempt() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Review", "P1").await;
    let task_id = add_task(tool, &goal_id, "Review", Some(vec!["check"]), None, None).await;
    let mut update = json!({
        "action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"
    });
    ok(tool, update.clone()).await;
    mark_running(tool, &goal_id, &task_id).await;
    update["status"] = json!("verifying");
    update["verifier_task_id"] = json!("verify-1");
    let mut forged = update.clone();
    forged["executor_task_id"] = json!("other");
    assert_eq!(err(tool, forged).await.code(), "invalid_transition");
    let first = ok(tool, update.clone()).await;
    assert_eq!(ok(tool, update.clone()).await, first);
    update["verifier_task_id"] = json!("verify-2");
    let conflict = err(tool, update.clone()).await;
    assert_eq!(conflict.code(), "invalid_transition");
    assert!(conflict.message().contains("verifier_task_id"));

    let retry = ok(
        tool,
        json!({
            "action":"update_task", "goal_id":goal_id, "task_id":task_id, "status":"running",
            "executor_task_id":"bg-2", "child_thread_id":"child-2",
        }),
    )
    .await;
    assert_eq!(retry["task"]["attempts"], 2);
    assert!(retry["task"].get("verifier_task_id").is_none());
    let verified = ok(tool, update).await;
    assert_eq!(verified["task"]["verifier_task_id"], "verify-2");
}

#[tokio::test]
async fn test_kanban_tool_failed_reopens_passed_items_for_reverification() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Reverify", "P2").await;
    let task_id = add_task(tool, &goal_id, "Task", Some(vec!["must pass"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    mark_running(tool, &goal_id, &task_id).await;
    mark_verifying(tool, &goal_id, &task_id).await;
    let detail = task_detail(tool, &goal_id, &task_id).await;
    let item_id = detail["task"]["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": item_id,
            "status": "done",
        }),
    )
    .await;

    ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "failed",
            "reason": "executor failed",
        }),
    )
    .await;
    let detail = task_detail(tool, &goal_id, &task_id).await;
    assert_eq!(detail["task"]["items"][0]["status"], "pending");

    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    mark_running(tool, &goal_id, &task_id).await;
    mark_verifying(tool, &goal_id, &task_id).await;
    let error = err(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "done"}),
    )
    .await;
    assert_eq!(error.code(), "missing_acceptance");

    ok(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": item_id,
            "status": "done",
        }),
    )
    .await;
    let done = ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "done"}),
    )
    .await;
    assert_eq!(done["task"]["status"], "done");
}

#[tokio::test]
async fn test_kanban_tool_item_text_change_reopens_without_explicit_status() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Text change", "P2").await;
    let task_id = add_task(
        tool,
        &goal_id,
        "Task",
        Some(vec!["first item", "second item"]),
        None,
        None,
    )
    .await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    mark_running(tool, &goal_id, &task_id).await;
    let detail = task_detail(tool, &goal_id, &task_id).await;
    let first = detail["task"]["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let second = detail["task"]["items"][1]["id"]
        .as_str()
        .unwrap()
        .to_string();

    ok(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": first,
            "status": "done",
        }),
    )
    .await;
    let reopened = ok(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": first,
            "text": "first item renamed",
        }),
    )
    .await;
    assert_eq!(reopened["item"]["status"], "pending");
    assert_eq!(reopened["item"]["text"], "first item renamed");

    ok(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": second,
            "status": "done",
        }),
    )
    .await;
    let unchanged = ok(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": second,
            "text": "  second item  ",
        }),
    )
    .await;
    assert_eq!(unchanged["item"]["status"], "done");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_kanban_tool_cancelled_before_commit_does_not_write() {
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let tool = std::sync::Arc::new(KanbanTool::new(directory.path()));
    let goal_id = create_goal(&tool, "Cancel", "P2").await;

    let operation_lock = tool.operation_lock();
    let held = operation_lock.lock();
    let handle = tokio::spawn({
        let tool = std::sync::Arc::clone(&tool);
        let goal_id = goal_id.clone();
        async move {
            ok(
                &tool,
                json!({"action": "update_goal", "goal_id": goal_id, "status": "paused"}),
            )
            .await
        }
    });
    // 让 spawn_blocking 工作线程进入 action；它会在 operation lock 上等待。
    std::thread::sleep(Duration::from_millis(100));
    handle.abort();
    drop(held);
    assert!(handle.await.unwrap_err().is_cancelled());
    // 等 worker 释放 operation lock，确保它已跑到提交前检查。
    drop(operation_lock.lock());

    let goal = tool.store().load_goal(&goal_id).unwrap();
    assert_eq!(goal.status, GoalStatus::Active, "取消后不得提交写入");
}

#[tokio::test]
async fn task_and_item_writes_report_saved_time_and_failure_resets_all_items() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Retry", "P2").await;
    let added = ok(
        tool,
        json!({
            "action": "add_task", "goal_id": goal_id, "title": "Task",
        }),
    )
    .await;
    let id = added["task"]["id"].as_str().unwrap();
    let detail = task_detail(tool, &goal_id, id).await;
    assert!(added["updated"].is_string());
    assert_eq!(added["updated"], detail["goal"]["updated"]);

    for status in ["pending", "in_progress", "done", "skipped"] {
        let item = ok(
            tool,
            json!({
                "action": "add_item", "goal_id": goal_id, "task_id": id, "text": status,
            }),
        )
        .await;
        assert_eq!(
            item["updated"],
            task_detail(tool, &goal_id, id).await["goal"]["updated"]
        );
        let edited = ok(
            tool,
            json!({
                "action": "update_item", "goal_id": goal_id, "task_id": id,
                "item_id": item["item"]["id"], "status": status,
            }),
        )
        .await;
        assert_eq!(
            edited["updated"],
            task_detail(tool, &goal_id, id).await["goal"]["updated"]
        );
    }
    ok(
        tool,
        json!({
            "action": "update_task", "goal_id": goal_id, "task_id": id, "status": "ready",
        }),
    )
    .await;
    mark_running(tool, &goal_id, id).await;
    let failed = ok(
        tool,
        json!({
            "action": "update_task", "goal_id": goal_id, "task_id": id,
            "status": "failed", "reason": "retry",
        }),
    )
    .await;
    let detail = task_detail(tool, &goal_id, id).await;
    assert_eq!(failed["updated"], detail["goal"]["updated"]);
    let items = detail["task"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert!(items.iter().all(|item| item["status"] == "pending"));
}
