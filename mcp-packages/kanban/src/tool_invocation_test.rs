//! `Kanban` 工具：会话归属、并发锁与提交边界。

use peri_agent::tools::{BaseTool, ToolContext};
use serde_json::{json, Value};

use super::tool_test_support::{
    add_task, create_goal, err, mark_running, mark_verifying, ok, task_detail, Fixture,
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
