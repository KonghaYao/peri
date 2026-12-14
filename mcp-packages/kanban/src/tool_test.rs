//! `Kanban` 工具：action 覆盖、状态机门槛与依赖规则。

use peri_agent::tools::BaseTool;
use serde_json::json;

use super::tool_test_support::{
    add_task, complete_all_items, create_goal, err, mark_running, mark_verifying, ok, task_detail,
    Fixture,
};

#[test]
fn test_kanban_tool_metadata_and_direct() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    assert_eq!(tool.name(), "Kanban");
    assert!(tool.is_direct());
    assert!(tool.description().contains("shared by all agents"));
    assert!(tool.description().contains("relative file paths"));
    assert!(tool.description().contains("Never write secrets"));
    let parameters = tool.parameters();
    let actions = parameters["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    for action in [
        "create_goal",
        "add_task",
        "add_item",
        "update_goal",
        "update_task",
        "update_item",
        "get_goal",
        "list_goals",
        "query",
    ] {
        assert!(
            actions.iter().any(|value| value.as_str() == Some(action)),
            "{action}"
        );
    }
}

#[tokio::test]
async fn test_kanban_tool_full_state_machine() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;

    let goal_id = create_goal(tool, "Ship kanban", "P1").await;
    let path = tool.store().goal_path(&goal_id).unwrap();
    assert!(path.starts_with(tool.store().kanban_dir()));
    assert!(path.exists(), "create_goal must write the goal file");

    let task_id = add_task(
        tool,
        &goal_id,
        "Implement store",
        Some(vec!["parser rejects unknown fields", "atomic replace"]),
        None,
        Some("coder"),
    )
    .await;

    let ready = ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    assert_eq!(ready["task"]["status"], "ready");

    let error = err(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "running"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("executor_task_id"));

    let running = mark_running(tool, &goal_id, &task_id).await;
    assert_eq!(running["task"]["status"], "running");
    assert_eq!(running["task"]["attempts"], 1);

    let error = err(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "verifying"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("verifier_task_id"));

    let verifying = mark_verifying(tool, &goal_id, &task_id).await;
    assert_eq!(verifying["task"]["status"], "verifying");

    let detail = task_detail(tool, &goal_id, &task_id).await;
    let items = detail["task"]["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2);
    ok(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": items[0]["id"],
            "status": "done",
        }),
    )
    .await;
    ok(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": items[1]["id"],
            "status": "skipped",
        }),
    )
    .await;

    let error = err(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": items[0]["id"],
            "status": "in_progress",
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("Allowed"));

    let done = ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "done",
            "result": "verified",
        }),
    )
    .await;
    assert_eq!(done["task"]["status"], "done");
    assert_eq!(done["task"]["item_counts"]["done"], 1);
    assert_eq!(done["task"]["item_counts"]["skipped"], 1);

    let goal_done = ok(
        tool,
        json!({"action": "update_goal", "goal_id": goal_id, "status": "done"}),
    )
    .await;
    assert_eq!(goal_done["goal"]["status"], "done");

    let error = err(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": items[0]["id"],
            "status": "pending",
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("frozen"));
}

#[tokio::test]
async fn test_kanban_tool_ready_requires_acceptance_and_dependencies() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Dependencies", "P2").await;
    let task_a = add_task(tool, &goal_id, "A", None, None, None).await;

    let error = err(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_a, "status": "ready"}),
    )
    .await;
    assert_eq!(error.code(), "missing_acceptance");

    let item = ok(
        tool,
        json!({"action": "add_item", "goal_id": goal_id, "task_id": task_a, "text": "A item"}),
    )
    .await;
    assert_eq!(item["item"]["status"], "pending");
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_a, "status": "ready"}),
    )
    .await;

    let task_b = add_task(
        tool,
        &goal_id,
        "B",
        Some(vec!["B item"]),
        Some(vec![task_a.as_str()]),
        None,
    )
    .await;
    let error = err(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_b, "status": "ready"}),
    )
    .await;
    assert_eq!(error.code(), "dependency_unmet");
    assert!(error.to_string().contains(&task_a));

    mark_running(tool, &goal_id, &task_a).await;
    mark_verifying(tool, &goal_id, &task_a).await;
    complete_all_items(tool, &goal_id, &task_a).await;
    let done = ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_a, "status": "done"}),
    )
    .await;
    let candidates = done["ready_candidates"].as_array().unwrap();
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate["task_id"] == task_b),
        "completed dependency must surface the dependent as ready candidate"
    );

    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_b, "status": "ready"}),
    )
    .await;
    mark_running(tool, &goal_id, &task_b).await;
    let error = err(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_b,
            "depends_on": [],
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("frozen"));

    let query = ok(
        tool,
        json!({"action": "query", "goal_id": goal_id, "ready_only": true}),
    )
    .await;
    assert_eq!(query["total"], 0, "B is running, not ready");
}

#[tokio::test]
async fn test_kanban_tool_pause_blocked_reason_and_goal_cancel() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Pause and cancel", "P2").await;
    let task_one = add_task(tool, &goal_id, "One", Some(vec!["one item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_one, "status": "ready"}),
    )
    .await;

    let paused = ok(
        tool,
        json!({"action": "update_goal", "goal_id": goal_id, "status": "paused"}),
    )
    .await;
    assert_eq!(paused["goal"]["status"], "paused");

    let error = err(
        tool,
        json!({"action": "update_goal", "goal_id": goal_id, "status": "done"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("paused"));

    let error = err(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_one,
            "status": "running",
            "executor_task_id": "bg-paused",
            "child_thread_id": "child-paused",
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("paused"));

    let task_two = add_task(tool, &goal_id, "Two", Some(vec!["two item"]), None, None).await;
    let error = err(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_two, "status": "ready"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("paused"));

    ok(
        tool,
        json!({"action": "update_goal", "goal_id": goal_id, "status": "active"}),
    )
    .await;

    let error = err(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_one, "status": "blocked"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("reason"));

    ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_one,
            "status": "blocked",
            "reason": "waiting on upstream",
        }),
    )
    .await;
    let detail = task_detail(tool, &goal_id, &task_one).await;
    assert_eq!(detail["task"]["reason"], "waiting on upstream");

    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_one, "status": "ready"}),
    )
    .await;
    let detail = task_detail(tool, &goal_id, &task_one).await;
    assert!(
        detail["task"].get("reason").is_none(),
        "reason must clear when advancing"
    );

    let cancelled = ok(
        tool,
        json!({
            "action": "update_goal",
            "goal_id": goal_id,
            "status": "cancelled",
            "reason": "user stopped",
        }),
    )
    .await;
    assert_eq!(cancelled["goal"]["status"], "cancelled");
    assert_eq!(
        cancelled["cancelled_tasks"].as_array().unwrap().len(),
        2,
        "both open tasks are cancelled in the same write"
    );

    let detail = task_detail(tool, &goal_id, &task_two).await;
    assert_eq!(detail["task"]["status"], "cancelled");
    assert_eq!(detail["task"]["reason"], "user stopped");

    let error = err(
        tool,
        json!({"action": "add_task", "goal_id": goal_id, "title": "After cancel"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
}

#[tokio::test]
async fn test_kanban_tool_dependency_cycle_and_dangling_are_rejected() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Cycle", "P2").await;
    let task_a = add_task(tool, &goal_id, "A", Some(vec!["a"]), None, None).await;
    let task_b = add_task(tool, &goal_id, "B", Some(vec!["b"]), None, None).await;

    ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_a,
            "depends_on": [task_b],
        }),
    )
    .await;

    let error = err(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_b,
            "depends_on": [task_a],
        }),
    )
    .await;
    assert_eq!(error.code(), "dependency_cycle");
    assert!(error.to_string().contains("dependency cycle"));

    let loaded = tool.store().load_goal(&goal_id).unwrap();
    let loaded_b = loaded.task(&task_b).unwrap();
    assert!(
        loaded_b.depends_on.is_empty(),
        "failed write must not persist the cycle"
    );

    let missing = crate::types::new_task_id();
    let error = err(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_a,
            "depends_on": [missing],
        }),
    )
    .await;
    assert_eq!(error.code(), "dependency_unmet");
}

#[tokio::test]
async fn test_kanban_tool_running_revalidates_dependencies_changed_while_ready() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Ready revalidation", "P2").await;
    let blocker = add_task(tool, &goal_id, "Blocker", Some(vec!["b"]), None, None).await;
    let ready = add_task(tool, &goal_id, "Ready", Some(vec!["a"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": ready, "status": "ready"}),
    )
    .await;

    let error = err(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": ready,
            "status": "running",
            "depends_on": [blocker],
            "executor_task_id": "bg-ready",
            "child_thread_id": "child-ready",
        }),
    )
    .await;
    assert_eq!(error.code(), "dependency_unmet");

    let reset = ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": ready,
            "depends_on": [blocker],
        }),
    )
    .await;
    assert_eq!(
        reset["auto_pending"], true,
        "unmet new dependencies must explicitly reset ready -> pending"
    );
    assert_eq!(reset["task"]["status"], "pending");
}

#[tokio::test]
async fn test_kanban_tool_goal_done_requires_terminal_tasks() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Goal completion", "P2").await;

    let error = err(
        tool,
        json!({"action": "update_goal", "goal_id": goal_id, "status": "done"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("no tasks"));

    let task_id = add_task(tool, &goal_id, "Open task", Some(vec!["item"]), None, None).await;
    let error = err(
        tool,
        json!({"action": "update_goal", "goal_id": goal_id, "status": "done"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains(&task_id));

    ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "cancelled",
            "reason": "not needed",
        }),
    )
    .await;
    let done = ok(
        tool,
        json!({"action": "update_goal", "goal_id": goal_id, "status": "done"}),
    )
    .await;
    assert_eq!(done["goal"]["status"], "done");
}

#[tokio::test]
async fn test_kanban_tool_retry_increments_attempts_and_requires_ready() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Retry", "P2").await;
    let task_id = add_task(tool, &goal_id, "Retry task", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    let running = mark_running(tool, &goal_id, &task_id).await;
    assert_eq!(running["task"]["attempts"], 1);

    let failed = ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "failed",
            "reason": "executor error",
        }),
    )
    .await;
    assert_eq!(failed["task"]["status"], "failed");

    let error = err(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "running",
            "executor_task_id": "bg-retry",
            "child_thread_id": "child-retry",
        }),
    )
    .await;
    assert_eq!(
        error.code(),
        "invalid_transition",
        "failed -> running is forbidden"
    );

    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    let retried = ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "running",
            "executor_task_id": "bg-retry",
            "child_thread_id": "child-retry",
        }),
    )
    .await;
    assert_eq!(retried["task"]["attempts"], 2);
    assert!(
        retried["task"].get("reason").is_none(),
        "retry clears the previous failure reason"
    );
}

#[tokio::test]
async fn test_kanban_tool_replayed_running_receipt_keeps_verifying() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Replay", "P1").await;
    let task_id = add_task(
        tool,
        &goal_id,
        "Replay task",
        Some(vec!["item"]),
        None,
        None,
    )
    .await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    let running = mark_running(tool, &goal_id, &task_id).await;
    let executor = running["task"]["executor_task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let child = running["task"]["child_thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    mark_verifying(tool, &goal_id, &task_id).await;

    // 重放已消费的 running 回执属于同一次执行：不能抹掉 verifier 回执或重开执行。
    let replayed = ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "running",
            "executor_task_id": executor.clone(),
            "child_thread_id": child.clone(),
        }),
    )
    .await;
    assert_eq!(replayed["task"]["status"], "verifying");
    assert_eq!(replayed["task"]["attempts"], 1);
    assert_eq!(replayed["task"]["executor_task_id"], executor);
    assert_eq!(replayed["task"]["child_thread_id"], child);
    assert_eq!(
        replayed["task"]["verifier_task_id"],
        format!("verify-{task_id}")
    );

    let detail = task_detail(tool, &goal_id, &task_id).await;
    assert_eq!(detail["task"]["status"], "verifying");
    assert_eq!(detail["task"]["attempts"], 1);
    assert_eq!(detail["task"]["executor_task_id"], executor);
    assert_eq!(detail["task"]["child_thread_id"], child);
    assert_eq!(
        detail["task"]["verifier_task_id"],
        format!("verify-{task_id}")
    );
}

#[tokio::test]
async fn test_kanban_tool_fresh_dispatch_ids_restart_from_verifying() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Retry from verifying", "P1").await;
    let task_id = add_task(tool, &goal_id, "Retry task", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    mark_running(tool, &goal_id, &task_id).await;
    mark_verifying(tool, &goal_id, &task_id).await;

    // 新的 executor/child 表示真实重试：切回 running 并清掉上一轮的 verifier 回执。
    let retried = ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "running",
            "executor_task_id": "bg-retry-2",
            "child_thread_id": "child-retry-2",
        }),
    )
    .await;
    assert_eq!(retried["task"]["status"], "running");
    assert_eq!(retried["task"]["attempts"], 2);
    assert_eq!(retried["task"]["executor_task_id"], "bg-retry-2");
    assert_eq!(retried["task"]["child_thread_id"], "child-retry-2");
    assert!(
        retried["task"].get("verifier_task_id").is_none(),
        "fresh dispatch clears the previous verifier receipt"
    );

    let detail = task_detail(tool, &goal_id, &task_id).await;
    assert_eq!(detail["task"]["status"], "running");
    assert!(detail["task"].get("verifier_task_id").is_none());
}
