//! `Kanban` 工具：视图、查询、输入校验与派生字段。

use serde_json::json;

use super::tool_test_support::{
    add_task, complete_all_items, create_task_with, err, mark_running, mark_verifying, ok,
    task_detail, task_summary, Fixture,
};

#[tokio::test]
async fn test_kanban_tool_views_query_and_board_order() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let verifier = create_task_with(
        tool,
        "Verifier task",
        Some(vec!["verify item"]),
        None,
        Some("verifier"),
    )
    .await["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let coder = create_task_with(
        tool,
        "Coder task",
        Some(vec!["done item"]),
        None,
        Some("coder"),
    )
    .await;
    let coder_id = coder["task"]["id"].as_str().unwrap().to_string();
    let candidate = create_task_with(
        tool,
        "Candidate task",
        Some(vec!["candidate item"]),
        None,
        Some("other"),
    )
    .await;
    let candidate_id = candidate["task"]["id"].as_str().unwrap().to_string();
    // 同一秒内创建时用 priority 决定顺序：把 coder 设为 P0。
    ok(
        tool,
        json!({"action": "update_task", "task_id": coder_id, "priority": "P0"}),
    )
    .await;

    let query = ok(tool, json!({"action": "query"})).await;
    assert_eq!(query["total"], 3);
    assert!(
        query["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|task| task.get("goal_id").is_none()),
        "TaskView 不得携带 goal_id"
    );
    let first = query["tasks"][0]["id"].as_str().unwrap();
    assert_eq!(
        first, coder_id,
        "P0 task 必须排在前面（同一 P0 内按 created/id）"
    );

    let by_assignee = ok(tool, json!({"action": "query", "assignee": "coder"})).await;
    assert_eq!(by_assignee["total"], 1);
    assert_eq!(by_assignee["tasks"][0]["id"], coder_id);

    let by_verifier = ok(tool, json!({"action": "query", "assignee": "verifier"})).await;
    assert_eq!(by_verifier["total"], 1);
    assert_eq!(by_verifier["tasks"][0]["id"], verifier);

    ok(
        tool,
        json!({"action": "update_task", "task_id": coder_id, "status": "ready"}),
    )
    .await;
    let ready_query = ok(tool, json!({"action": "query", "ready_only": true})).await;
    assert_eq!(ready_query["total"], 1);
    assert_eq!(ready_query["tasks"][0]["id"], coder_id);

    // candidates 不受 status/assignee/ready_only 过滤影响。
    let filtered = ok(tool, json!({"action": "query", "assignee": "nobody"})).await;
    assert_eq!(filtered["total"], 0);
    assert!(filtered["ready_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|candidate| candidate["task_id"] == candidate_id));

    let summary = task_summary(tool, &coder_id).await;
    assert_eq!(summary["task"]["id"], coder_id);
    assert_eq!(summary["task"]["created"], coder["task"]["created"]);
    assert!(summary["task"]["updated"].is_string());
    assert!(summary["task"].get("items").is_none());

    let full = task_detail(tool, &coder_id).await;
    assert_eq!(full["task"]["updated"], summary["task"]["updated"]);
    assert_eq!(full["task"]["items"][0]["text"], "done item");

    let error = err(
        tool,
        json!({"action": "get_task", "task_id": coder_id, "view": "task"}),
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

    let error = err(tool, json!({"action": "query", "bogus": true})).await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("bogus"));

    let error = err(tool, json!({"action": "create_task"})).await;
    assert_eq!(error.code(), "invalid_argument");

    let error = err(
        tool,
        json!({"action": "create_task", "title": "Bad priority", "priority": "P9"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");

    let unknown_task = crate::types::new_task_id();
    let error = err(tool, json!({"action": "get_task", "task_id": unknown_task})).await;
    assert_eq!(error.code(), "not_found");

    let error = err(tool, json!({"action": "get_task", "task_id": "../escape"})).await;
    assert_eq!(error.code(), "invalid_argument");

    let task_id = add_task(tool, "Task", Some(vec!["item"]), None, None).await;
    let error = err(
        tool,
        json!({"action": "update_task", "task_id": "not-a-task", "status": "ready"}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");

    let error = err(
        tool,
        json!({
            "action": "update_item",
            "task_id": task_id,
            "item_id": "../escape",
            "status": "done",
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");

    let error = err(
        tool,
        json!({"action": "update_task", "task_id": task_id, "bogus": 1}),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error.to_string().contains("bogus"));
}

#[tokio::test]
async fn test_kanban_tool_update_item_text_limit() {
    use crate::types::MAX_ITEM_TEXT_CHARS;

    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let task_id = add_task(tool, "Task", Some(vec!["item"]), None, None).await;
    let detail = task_detail(tool, &task_id).await;
    let item_id = detail["task"]["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let long_item = "验".repeat(MAX_ITEM_TEXT_CHARS + 1);
    let error = err(
        tool,
        json!({
            "action": "update_item",
            "task_id": task_id,
            "item_id": item_id,
            "text": long_item,
        }),
    )
    .await;
    assert_eq!(error.code(), "invalid_argument");
    assert!(error
        .to_string()
        .contains("acceptance item text is too long"));
}

#[tokio::test]
async fn ready_candidates_follow_board_order_after_updates() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let low = create_task_with(tool, "Low", Some(vec!["low item"]), None, None).await;
    let low_id = low["task"]["id"].as_str().unwrap().to_string();
    let high = create_task_with(tool, "High", Some(vec!["high item"]), None, None).await;
    let high_id = high["task"]["id"].as_str().unwrap().to_string();

    let promoted = ok(
        tool,
        json!({"action": "update_task", "task_id": high_id, "priority": "P0"}),
    )
    .await;
    assert_eq!(promoted["ready_candidates"][0]["task_id"], high_id);
    assert_eq!(promoted["ready_candidates"][1]["task_id"], low_id);

    let demoted = ok(
        tool,
        json!({"action": "update_task", "task_id": high_id, "priority": "P3"}),
    )
    .await;
    assert_eq!(demoted["ready_candidates"][0]["task_id"], low_id);
    assert_eq!(demoted["ready_candidates"][1]["task_id"], high_id);

    let query = ok(tool, json!({"action": "query"})).await;
    assert_eq!(query["ready_candidates"][0]["task_id"], low_id);
    assert_eq!(query["ready_candidates"][1]["task_id"], high_id);
}

#[tokio::test]
async fn test_kanban_tool_dispatch_flags_are_derived_not_written() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let task_id = add_task(tool, "Task", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "ready"}),
    )
    .await;
    let running = mark_running(tool, &task_id).await;
    assert_eq!(running["task"]["stale_dispatch"], false);
    assert_eq!(running["task"]["unverified_dispatch"], true);

    let mut task = tool.store().load_task(&task_id).unwrap();
    task.executor_task_id = None;
    tool.store()
        .save_task(std::slice::from_ref(&task), &task)
        .unwrap();

    let summary = task_summary(tool, &task_id).await;
    assert_eq!(summary["task"]["stale_dispatch"], true);
    assert_eq!(summary["task"]["unverified_dispatch"], false);
    assert!(summary["task"].get("stale_dispatches").is_none());

    let query = ok(tool, json!({"action": "query"})).await;
    assert_eq!(query["tasks"][0]["stale_dispatch"], true);
}

#[tokio::test]
async fn test_kanban_tool_verifying_receipt_and_done_flow() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let task_id = add_task(tool, "Flow", Some(vec!["item"]), None, None).await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "ready"}),
    )
    .await;
    mark_running(tool, &task_id).await;
    let verifying = mark_verifying(tool, &task_id).await;
    assert_eq!(verifying["task"]["stale_dispatch"], false);
    assert_eq!(verifying["task"]["unverified_dispatch"], true);
    complete_all_items(tool, &task_id).await;
    let done = ok(
        tool,
        json!({"action": "update_task", "task_id": task_id, "status": "done"}),
    )
    .await;
    assert_eq!(done["task"]["status"], "done");
}
