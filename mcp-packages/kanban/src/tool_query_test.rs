//! `Kanban` 工具：视图、查询、输入校验与取消语义。

use serde_json::json;

use super::tool_test_support::{
    add_task, create_goal, err, mark_running, ok, task_detail, Fixture,
};

#[tokio::test]
async fn test_kanban_tool_views_query_and_list() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_p0 = create_goal(tool, "P0 goal", "P0").await;
    let goal_p1 = create_goal(tool, "P1 goal", "P1").await;
    let task_p0 = add_task(
        tool,
        &goal_p0,
        "Coder task",
        Some(vec!["done item"]),
        None,
        Some("coder"),
    )
    .await;
    add_task(
        tool,
        &goal_p1,
        "Verifier task",
        Some(vec!["verify item"]),
        None,
        Some("verifier"),
    )
    .await;

    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_p0, "task_id": task_p0, "status": "ready"}),
    )
    .await;

    let list = ok(tool, json!({"action": "list_goals", "status": "active"})).await;
    assert_eq!(list["total"], 2);
    assert_eq!(list["goals"][0]["id"], goal_p0, "P0 sorts first");

    let query = ok(tool, json!({"action": "query", "assignee": "coder"})).await;
    assert_eq!(query["total"], 1);
    assert_eq!(query["tasks"][0]["id"], task_p0);
    assert_eq!(query["tasks"][0]["goal_id"], goal_p0);

    let ready_query = ok(tool, json!({"action": "query", "ready_only": true})).await;
    assert_eq!(ready_query["total"], 1);
    assert_eq!(ready_query["tasks"][0]["id"], task_p0);

    let summary = ok(
        tool,
        json!({"action": "get_goal", "goal_id": goal_p0, "view": "summary"}),
    )
    .await;
    assert_eq!(summary["goal"]["task_counts"]["total"], 1);
    assert!(summary["tasks"][0].get("items").is_none());

    let full = ok(
        tool,
        json!({"action": "get_goal", "goal_id": goal_p0, "view": "full"}),
    )
    .await;
    assert_eq!(full["tasks"][0]["items"].as_array().unwrap().len(), 1);

    let detail = task_detail(tool, &goal_p0, &task_p0).await;
    assert_eq!(detail["task"]["id"], task_p0);
    assert_eq!(detail["task"]["items"][0]["text"], "done item");

    let error = err(
        tool,
        json!({"action": "get_goal", "goal_id": goal_p0, "view": "task"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
}

#[tokio::test]
async fn test_kanban_tool_invalid_inputs_are_structured() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;

    let error = err(tool, json!({"action": "unknown"})).await;
    assert_eq!(error.code(), "invalid_argument");

    let error = err(tool, json!({"action": "list_goals", "bogus": true})).await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("bogus"));

    let error = err(tool, json!({"action": "create_goal"})).await;
    assert_eq!(error.code(), "invalid_argument");

    let error = err(
        tool,
        json!({"action": "create_goal", "title": "Bad priority", "priority": "P9"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");

    let unknown_goal = crate::types::new_goal_id();
    let error = err(tool, json!({"action": "get_goal", "goal_id": unknown_goal})).await;
    assert_eq!(error.code(), "not_found");

    let error = err(tool, json!({"action": "get_goal", "goal_id": "../escape"})).await;
    assert_eq!(error.code(), "invalid_argument");

    let goal_id = create_goal(tool, "Valid", "P2").await;
    let error = err(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": "not-a-task", "status": "ready"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");

    let task_id = add_task(tool, &goal_id, "Task", Some(vec!["item"]), None, None).await;
    let error = err(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": "../escape",
            "status": "done",
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");

    let error = err(
        tool,
        json!({"action": "add_task", "goal_id": goal_id, "title": "Typo", "bogus": 1}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("bogus"));
}

#[tokio::test]
async fn test_kanban_tool_rejects_text_over_character_limits() {
    use crate::types::{MAX_ITEM_TEXT_CHARS, MAX_TITLE_CHARS};

    let fixture = Fixture::new();
    let tool = &fixture.tool;

    // 边界值通过：标题 40 字符、验收项 60 字符。
    let boundary_title = "标".repeat(MAX_TITLE_CHARS);
    let boundary_item = "验".repeat(MAX_ITEM_TEXT_CHARS);
    let goal_id = create_goal(tool, &boundary_title, "P2").await;
    let task_id = add_task(
        tool,
        &goal_id,
        &boundary_title,
        Some(vec![boundary_item.as_str()]),
        None,
        None,
    )
    .await;
    let detail = task_detail(tool, &goal_id, &task_id).await;
    assert_eq!(detail["task"]["title"], boundary_title);
    assert_eq!(detail["task"]["items"][0]["text"], boundary_item);
    let item_id = detail["task"]["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let long_title = "标".repeat(MAX_TITLE_CHARS + 1);
    let error = err(
        tool,
        json!({"action": "create_goal", "title": long_title.clone()}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    let message = error.to_string();
    assert!(
        message.contains(&format!("{} characters", MAX_TITLE_CHARS + 1)),
        "错误必须包含当前长度: {message}"
    );
    assert!(
        message.contains(&format!("limit {MAX_TITLE_CHARS}")),
        "错误必须包含上限: {message}"
    );
    assert!(
        message.contains("shorten"),
        "错误必须给出精简提示: {message}"
    );

    let error = err(
        tool,
        json!({"action": "update_goal", "goal_id": goal_id, "title": long_title.clone()}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(
        error.to_string().contains("goal title is too long"),
        "{error}"
    );

    let error = err(
        tool,
        json!({"action": "add_task", "goal_id": goal_id, "title": long_title}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(
        error.to_string().contains("task title is too long"),
        "{error}"
    );

    let error = err(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "title": "题".repeat(MAX_TITLE_CHARS + 1),
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(
        error.to_string().contains("task title is too long"),
        "{error}"
    );

    let long_item = "验".repeat(MAX_ITEM_TEXT_CHARS + 1);
    let error = err(
        tool,
        json!({
            "action": "add_task",
            "goal_id": goal_id,
            "title": "Task",
            "acceptance": [long_item.clone()],
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    let message = error.to_string();
    assert!(
        message.contains("acceptance item text is too long"),
        "{message}"
    );
    assert!(
        message.contains(&format!("{} characters", MAX_ITEM_TEXT_CHARS + 1))
            && message.contains(&format!("limit {MAX_ITEM_TEXT_CHARS}")),
        "{message}"
    );

    let error = err(
        tool,
        json!({
            "action": "add_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "text": long_item.clone(),
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(
        error
            .to_string()
            .contains("acceptance item text is too long"),
        "{error}"
    );

    let error = err(
        tool,
        json!({
            "action": "update_item",
            "goal_id": goal_id,
            "task_id": task_id,
            "item_id": item_id,
            "text": long_item,
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(
        error
            .to_string()
            .contains("acceptance item text is too long"),
        "{error}"
    );
}

#[tokio::test]
async fn test_kanban_tool_goal_cancel_rejects_running_tasks() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Running cancel", "P2").await;
    let task_id = add_task(tool, &goal_id, "Running", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    mark_running(tool, &goal_id, &task_id).await;

    let error = err(
        tool,
        json!({
            "action": "update_goal",
            "goal_id": goal_id,
            "status": "cancelled",
            "reason": "stop",
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_transition");
    assert!(error.to_string().contains("running/verifying"));

    ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "blocked",
            "reason": "executor paused",
        }),
    )
    .await;
    let cancelled = ok(
        tool,
        json!({
            "action": "update_goal",
            "goal_id": goal_id,
            "status": "cancelled",
            "reason": "stop",
        }),
    )
    .await;
    assert_eq!(cancelled["goal"]["status"], "cancelled");
    let detail = task_detail(tool, &goal_id, &task_id).await;
    assert_eq!(detail["task"]["status"], "cancelled");
}

#[tokio::test]
async fn test_kanban_tool_dispatch_flags_are_derived_not_written() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let goal_id = create_goal(tool, "Dispatch", "P2").await;
    let task_id = add_task(tool, &goal_id, "Task", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "goal_id": goal_id, "task_id": task_id, "status": "ready"}),
    )
    .await;
    let running = mark_running(tool, &goal_id, &task_id).await;
    assert_eq!(running["task"]["stale_dispatch"], false);
    assert_eq!(running["task"]["unverified_dispatch"], true);

    let mut goal = tool.store().load_goal(&goal_id).unwrap();
    let task = goal.task_mut(&task_id).unwrap();
    task.executor_task_id = None;
    tool.store().save_goal(&goal).unwrap();

    let detail = task_detail(tool, &goal_id, &task_id).await;
    assert_eq!(detail["task"]["stale_dispatch"], true);
    assert_eq!(detail["task"]["unverified_dispatch"], false);
    assert!(detail["stale_dispatches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == &task_id));
}
