//! `Kanban` 工具：action 覆盖、schema、状态机门槛与依赖规则。

use std::fs;

use peri_agent::tools::BaseTool;
use serde_json::{json, Value};

use super::tool_test_support::{
    add_task, complete_all_items, create_task_with, err, mark_running, mark_verifying, ok,
    task_detail, task_summary, Fixture,
};
use crate::types::{new_task_id, MAX_ITEM_TEXT_CHARS, MAX_TITLE_CHARS};

fn required_for_action(parameters: &Value, action: &str) -> Vec<String> {
    let mut required = vec!["action".to_string()];
    if parameters["required"]
        .as_array()
        .is_some_and(|list| list.iter().any(|item| item == "action"))
    {
    } else {
        panic!("顶层 required 必须包含 action");
    }
    for rule in parameters["allOf"].as_array().expect("allOf") {
        if rule["if"]["properties"]["action"]["const"] == action {
            for field in rule["then"]["required"].as_array().expect("then.required") {
                required.push(field.as_str().unwrap().to_string());
            }
        }
    }
    required
}

#[test]
fn test_kanban_tool_metadata_and_direct() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    assert_eq!(tool.name(), "Kanban");
    assert!(tool.is_direct());
    assert!(tool.description().contains("shared by all agents"));
    assert!(tool.description().contains("relative file paths"));
    assert!(tool.description().contains("Never write secrets"));
    assert!(
        tool.description()
            .contains("failed task can replace a cancelled dependency"),
        "工具描述必须说明 failed 可替换依赖"
    );
    assert!(
        !tool.description().to_lowercase().contains("goal"),
        "工具描述不得残留 goal 概念"
    );

    let parameters = tool.parameters();
    let actions = parameters["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    let names: Vec<&str> = actions
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "create_task",
            "add_item",
            "update_task",
            "update_item",
            "get_task",
            "query"
        ]
    );
    assert!(parameters["properties"].get("goal_id").is_none());
    assert_eq!(
        parameters["properties"]["view"]["enum"],
        json!(["summary", "full"])
    );
    assert!(!parameters.to_string().to_lowercase().contains("goal"));
}

#[test]
fn test_tool_schema_conditional_required_matches_design() {
    let fixture = Fixture::new();
    let parameters = fixture.tool.parameters();
    assert_eq!(
        required_for_action(&parameters, "create_task"),
        ["action", "title"]
    );
    assert_eq!(
        required_for_action(&parameters, "add_item"),
        ["action", "task_id", "text"]
    );
    assert_eq!(
        required_for_action(&parameters, "update_task"),
        ["action", "task_id"]
    );
    assert_eq!(
        required_for_action(&parameters, "update_item"),
        ["action", "task_id", "item_id"]
    );
    assert_eq!(
        required_for_action(&parameters, "get_task"),
        ["action", "task_id"]
    );
    assert_eq!(required_for_action(&parameters, "query"), ["action"]);
}

#[tokio::test]
async fn test_each_action_missing_required_arguments_is_rejected() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    for (action, input) in [
        ("create_task", json!({"action": "create_task"})),
        (
            "add_item missing task_id",
            json!({"action": "add_item", "text": "x"}),
        ),
        (
            "add_item missing text",
            json!({"action": "add_item", "task_id": new_task_id()}),
        ),
        ("update_task", json!({"action": "update_task"})),
        (
            "update_item missing task_id",
            json!({"action": "update_item", "item_id": new_task_id()}),
        ),
        (
            "update_item missing item_id",
            json!({"action": "update_item", "task_id": new_task_id()}),
        ),
        ("get_task", json!({"action": "get_task"})),
    ] {
        let error = err(tool, input).await;
        assert_eq!(error.code(), "invalid_argument", "{action}: {error}");
    }
}

#[tokio::test]
async fn test_removed_goal_actions_and_goal_id_are_rejected() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    for action in [
        "create_goal",
        "add_task",
        "update_goal",
        "get_goal",
        "list_goals",
    ] {
        let error = err(tool, json!({"action": action})).await;
        assert_eq!(error.code(), "invalid_argument", "{action}: {error}");
        assert!(error.to_string().contains("expected create_task"));
    }
    let error = err(tool, json!({"action": "bogus"})).await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(
        !error.to_string().to_lowercase().contains("goal"),
        "未知 action 错误文案不得残留 goal: {error}"
    );
    let error = err(
        tool,
        json!({"action": "create_task", "title": "x", "goal_id": new_task_id()}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("goal_id"));

    let legacy_goal_id = format!("goal-{}", uuid::Uuid::now_v7());
    let error = err(
        tool,
        json!({"action": "get_task", "task_id": legacy_goal_id}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
}

#[tokio::test]
async fn test_kanban_tool_full_state_machine() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;

    let created = create_task_with(
        tool,
        "Implement store",
        Some(vec!["parser rejects unknown fields", "atomic replace"]),
        None,
        Some("coder"),
    )
    .await;
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let path = tool.store().task_path(&task_id).unwrap();
    assert!(path.starts_with(tool.store().kanban_dir()));
    assert!(path.exists(), "create_task must write the task file");
    assert_eq!(created["task"]["status"], "pending");
    assert!(created["path"]
        .as_str()
        .unwrap()
        .ends_with(&format!("{task_id}.md")));

    let ready = ok(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "ready"}),
    )
    .await;
    assert_eq!(ready["task"]["status"], "ready");

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "running"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("executor_task_id"));

    let running = mark_running(tool, &task_id).await;
    assert_eq!(running["task"]["status"], "running");
    assert_eq!(running["task"]["attempts"], 1);

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "verifying"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("verifier_task_id"));

    let verifying = mark_verifying(tool, &task_id).await;
    assert_eq!(verifying["task"]["status"], "verifying");

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "done"}),
    )
    .await;
    assert_eq!(error.code(), "missing_acceptance");

    let detail = task_detail(tool, &task_id).await;
    let items = detail["task"]["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 2);
    ok(
        tool,
        json!({
            "action": "update_item",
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
            "task_id": task_id,
            "status": "done",
            "result": "verified",
        }),
    )
    .await;
    assert_eq!(done["task"]["status"], "done");
    assert_eq!(done["task"]["item_counts"]["done"], 1);
    assert_eq!(done["task"]["item_counts"]["skipped"], 1);
    assert_eq!(done["task"]["result"], "verified");

    let error = err(
        tool,
        json!({
            "action": "update_item",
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
    let task_a = add_task(tool, "A", None, None, None).await;

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_a, "status": "ready"}),
    )
    .await;
    assert_eq!(error.code(), "missing_acceptance");

    let item = ok(
        tool,
        json!({"action": "add_item", "task_id": task_a, "text": "A item"}),
    )
    .await;
    assert_eq!(item["item"]["status"], "pending");
    ok(
        tool,
        json!({"action": "update_task", "task_id": task_a, "status": "ready"}),
    )
    .await;

    let task_b = add_task(
        tool,
        "B",
        Some(vec!["B item"]),
        Some(vec![task_a.as_str()]),
        None,
    )
    .await;
    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_b, "status": "ready"}),
    )
    .await;
    assert_eq!(error.code(), "dependency_unmet");
    assert!(error.to_string().contains(&task_a));

    mark_running(tool, &task_a).await;
    mark_verifying(tool, &task_a).await;
    complete_all_items(tool, &task_a).await;
    let done = ok(
        tool,
        json!({"action": "update_task", "task_id": task_a, "status": "done"}),
    )
    .await;
    let candidates = done["ready_candidates"].as_array().unwrap();
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate["task_id"] == task_b),
        "completed dependency must surface the dependent as ready candidate"
    );
    assert!(candidates
        .iter()
        .all(|candidate| candidate.get("goal_id").is_none()));

    ok(
        tool,
        json!({"action": "update_task", "task_id": task_b, "status": "ready"}),
    )
    .await;
    mark_running(tool, &task_b).await;
    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_b, "depends_on": []}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("frozen"));

    let query = ok(tool, json!({"action": "query", "ready_only": true})).await;
    assert_eq!(query["total"], 0, "B is running, not ready");
}

#[tokio::test]
async fn test_kanban_tool_blocked_reason_and_task_cancel() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let task_one = add_task(tool, "One", Some(vec!["one item"]), None, None).await;
    let task_two = add_task(tool, "Two", Some(vec!["two item"]), None, None).await;

    ok(
        tool,
        json!({"action": "update_task", "task_id": task_one, "status": "ready"}),
    )
    .await;

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_one, "status": "blocked"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("reason"));

    ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": task_one,
            "status": "blocked",
            "reason": "waiting on upstream",
        }),
    )
    .await;
    let detail = task_detail(tool, &task_one).await;
    assert_eq!(detail["task"]["reason"], "waiting on upstream");

    ok(
        tool,
        json!({"action": "update_task", "task_id": task_one, "status": "ready"}),
    )
    .await;
    let detail = task_detail(tool, &task_one).await;
    assert!(
        detail["task"].get("reason").is_none(),
        "reason must clear when advancing"
    );

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_one, "status": "cancelled"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");

    let cancelled = ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": task_one,
            "status": "cancelled",
            "reason": "user stopped",
        }),
    )
    .await;
    assert_eq!(cancelled["task"]["status"], "cancelled");
    assert_eq!(cancelled["task"]["reason"], "user stopped");

    let other = task_detail(tool, &task_two).await;
    assert_eq!(
        other["task"]["status"], "pending",
        "取消一个 task 不触碰其他 task，没有级联取消"
    );
}

#[tokio::test]
async fn failed_task_can_replace_cancelled_dependency_and_become_ready() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let cancelled_dep = add_task(tool, "Cancelled dep", Some(vec!["dep item"]), None, None).await;
    let replacement = add_task(tool, "Done dep", Some(vec!["done item"]), None, None).await;

    // replacement 完成。
    ok(
        tool,
        json!({"action": "update_task", "task_id": replacement, "status": "ready"}),
    )
    .await;
    mark_running(tool, &replacement).await;
    mark_verifying(tool, &replacement).await;
    complete_all_items(tool, &replacement).await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": replacement, "status": "done"}),
    )
    .await;

    // cancelled_dep 取消。
    ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": cancelled_dep,
            "status": "cancelled",
            "reason": "no longer needed",
        }),
    )
    .await;

    // task 先 ready，再把依赖换成已取消的 task 并进入 blocked -> failed。
    let task = add_task(tool, "Failed task", Some(vec!["check"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": task, "status": "ready"}),
    )
    .await;
    ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": task,
            "status": "blocked",
            "reason": "waiting on dependency",
            "depends_on": [cancelled_dep],
        }),
    )
    .await;
    ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": task,
            "status": "failed",
            "reason": "executor failed",
        }),
    )
    .await;

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task, "status": "ready"}),
    )
    .await;
    assert_eq!(
        error.code(),
        "dependency_unmet",
        "cancelled 依赖永远不会满足 done"
    );

    // failed 状态允许替换依赖。
    let replaced = ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": task,
            "depends_on": [replacement],
        }),
    )
    .await;
    assert_eq!(replaced["task"]["depends_on"][0], replacement);
    assert_eq!(replaced["task"]["status"], "failed");

    let ready = ok(
        tool,
        json!({"action": "update_task", "task_id": task, "status": "ready"}),
    )
    .await;
    assert_eq!(ready["task"]["status"], "ready");
    assert!(ready["task"]["blocked_by"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_kanban_tool_dependency_cycle_and_dangling_are_rejected() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let task_a = add_task(tool, "A", Some(vec!["a"]), None, None).await;
    let task_b = add_task(tool, "B", Some(vec!["b"]), None, None).await;

    ok(
        tool,
        json!({"action": "update_task", "task_id": task_a, "depends_on": [task_b]}),
    )
    .await;

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_b, "depends_on": [task_a]}),
    )
    .await;
    assert_eq!(error.code(), "dependency_cycle");
    assert!(error.to_string().contains("dependency cycle"));

    let loaded_b = tool.store().load_task(&task_b).unwrap();
    assert!(
        loaded_b.depends_on.is_empty(),
        "failed write must not persist the cycle"
    );

    let missing = new_task_id();
    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_a, "depends_on": [missing]}),
    )
    .await;
    assert_eq!(error.code(), "dependency_unmet");

    let error = err(
        tool,
        json!({"action": "create_task", "title": "Unknown dep", "depends_on": [new_task_id()]}),
    )
    .await;
    assert_eq!(error.code(), "dependency_unmet");
}

#[tokio::test]
async fn test_kanban_tool_running_revalidates_dependencies_changed_while_ready() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let blocker = add_task(tool, "Blocker", Some(vec!["b"]), None, None).await;
    let ready = add_task(tool, "Ready", Some(vec!["a"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": ready, "status": "ready"}),
    )
    .await;

    let error = err(
        tool,
        json!({
            "action": "update_task",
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
async fn test_kanban_tool_retry_increments_attempts_and_requires_ready() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let task_id = add_task(tool, "Retry task", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "ready"}),
    )
    .await;
    let running = mark_running(tool, &task_id).await;
    assert_eq!(running["task"]["attempts"], 1);

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "failed"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");

    let failed = ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": task_id,
            "status": "failed",
            "reason": "executor error",
        }),
    )
    .await;
    assert_eq!(failed["task"]["status"], "failed");

    let detail = task_detail(tool, &task_id).await;
    assert_eq!(detail["task"]["items"][0]["status"], "pending");

    let error = err(
        tool,
        json!({
            "action": "update_task",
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
        json!({"action": "update_task", "task_id": task_id, "status": "ready"}),
    )
    .await;
    let retried = ok(
        tool,
        json!({
            "action": "update_task",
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
    let task_id = add_task(tool, "Replay task", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "ready"}),
    )
    .await;
    let running = mark_running(tool, &task_id).await;
    let executor = running["task"]["executor_task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let child = running["task"]["child_thread_id"]
        .as_str()
        .unwrap()
        .to_string();
    mark_verifying(tool, &task_id).await;

    let replayed = ok(
        tool,
        json!({
            "action": "update_task",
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

    let detail = task_detail(tool, &task_id).await;
    assert_eq!(detail["task"]["status"], "verifying");
    assert_eq!(detail["task"]["attempts"], 1);
}

#[tokio::test]
async fn test_kanban_tool_fresh_dispatch_ids_restart_from_verifying() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let task_id = add_task(tool, "Retry task", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "ready"}),
    )
    .await;
    mark_running(tool, &task_id).await;
    mark_verifying(tool, &task_id).await;

    let retried = ok(
        tool,
        json!({
            "action": "update_task",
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
}

#[tokio::test]
async fn test_kanban_tool_text_limits_and_notes_rules() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let boundary_title = "标".repeat(MAX_TITLE_CHARS);
    let boundary_item = "验".repeat(MAX_ITEM_TEXT_CHARS);
    let created = create_task_with(
        tool,
        &boundary_title,
        Some(vec![boundary_item.as_str()]),
        None,
        None,
    )
    .await;
    let task_id = created["task"]["id"].as_str().unwrap().to_string();
    let detail = task_detail(tool, &task_id).await;
    assert_eq!(detail["task"]["title"], boundary_title);
    assert_eq!(detail["task"]["items"][0]["text"], boundary_item);

    let long_title = "标".repeat(MAX_TITLE_CHARS + 1);
    let error = err(
        tool,
        json!({"action": "create_task", "title": long_title.clone()}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    let message = error.to_string();
    assert!(message.contains("task title is too long"), "{message}");
    assert!(
        message.contains(&format!("limit {MAX_TITLE_CHARS}")),
        "{message}"
    );

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_id, "title": long_title}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("task title is too long"));

    let long_item = "验".repeat(MAX_ITEM_TEXT_CHARS + 1);
    let error = err(
        tool,
        json!({"action": "add_item", "task_id": task_id, "text": long_item}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error
        .to_string()
        .contains("acceptance item text is too long"));

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_id, "notes": "x\n## illegal"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("H2"));
}

#[tokio::test]
async fn test_bad_task_file_blocks_all_reads_and_writes() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let valid = add_task(tool, "Valid", Some(vec!["item"]), None, None).await;

    let bad_path = tool
        .store()
        .kanban_dir()
        .join(format!("{}.md", new_task_id()));
    fs::write(&bad_path, "# Task: broken\n\n- id: not-a-task\n").unwrap();

    let error = err(tool, json!({"action": "query"})).await;
    assert_eq!(error.code(), "parse_error");
    let error = err(tool, json!({"action": "get_task", "task_id": valid})).await;
    assert_eq!(error.code(), "parse_error");
    let error = err(
        tool,
        json!({"action": "update_task", "task_id": valid, "title": "Blocked"}),
    )
    .await;
    assert_eq!(error.code(), "parse_error");
    let error = err(
        tool,
        json!({"action": "create_task", "title": "Blocked write"}),
    )
    .await;
    assert_eq!(error.code(), "parse_error");

    let files: Vec<_> = fs::read_dir(tool.store().kanban_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("task-") && name.ends_with(".md"))
        .collect();
    assert_eq!(files.len(), 2, "坏文件同时阻断读写，不产生第三次写入");
    assert!(bad_path.exists(), "坏文件只能手动修复，工具不删改");
}

#[tokio::test]
async fn test_summary_and_full_views_and_owner_session() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let mut ctx = peri_agent::tools::ToolContext::new(&[], ".");
    ctx.session_id = Some("session-01a25".to_string());
    let text = tool
        .invoke(
            json!({"action": "create_task", "title": "Owned task", "notes": "brief"}),
            ctx,
        )
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&text).unwrap();
    let task_id = response["task"]["id"].as_str().unwrap();
    assert_eq!(response["task"]["owner_session"], "session-01a25");
    assert!(response["task"].get("notes").is_none());

    let summary = task_summary(tool, task_id).await;
    assert_eq!(summary["task"]["id"], task_id);
    assert_eq!(summary["task"]["owner_session"], "session-01a25");
    assert!(summary["task"].get("items").is_none());
    assert!(summary["task"].get("notes").is_none());
    assert_eq!(summary["task"]["item_counts"]["total"], 0);

    let full = task_detail(tool, task_id).await;
    assert_eq!(full["task"]["notes"], "brief");
    assert_eq!(full["task"]["items"], json!([]));
}
