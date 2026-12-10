//! `Kanban` 工具：action 覆盖、状态机门槛、错误码与视图。

use peri_agent::tools::{BaseTool, ToolContext};
use serde_json::{json, Value};

use crate::kanban::middleware::KanbanMiddleware;
use crate::kanban::tool::KanbanTool;
use crate::kanban::types::{GoalStatus, KanbanError};
use peri_agent::middleware::Middleware;

struct Fixture {
    _directory: tempfile::TempDir,
    tool: KanbanTool,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let tool = KanbanTool::new(directory.path());
        Self {
            _directory: directory,
            tool,
        }
    }
}

async fn call(tool: &KanbanTool, input: Value) -> Result<Value, KanbanError> {
    let ctx = ToolContext::new(&[], ".");
    match tool.invoke(input, ctx).await {
        Ok(text) => Ok(serde_json::from_str(&text).expect("kanban returns JSON")),
        Err(error) => Err(*error
            .downcast::<KanbanError>()
            .expect("kanban tool errors are KanbanError")),
    }
}

async fn ok(tool: &KanbanTool, input: Value) -> Value {
    call(tool, input)
        .await
        .unwrap_or_else(|error| panic!("kanban call failed: {error}"))
}

async fn err(tool: &KanbanTool, input: Value) -> KanbanError {
    call(tool, input)
        .await
        .expect_err("kanban call should fail")
}

async fn create_goal(tool: &KanbanTool, title: &str, priority: &str) -> String {
    let response = ok(
        tool,
        json!({"action": "create_goal", "title": title, "priority": priority}),
    )
    .await;
    response["goal"]["id"].as_str().unwrap().to_string()
}

async fn add_task(
    tool: &KanbanTool,
    goal_id: &str,
    title: &str,
    acceptance: Option<Vec<&str>>,
    depends_on: Option<Vec<&str>>,
    assignee: Option<&str>,
) -> String {
    let mut input = json!({"action": "add_task", "goal_id": goal_id, "title": title});
    if let Some(acceptance) = acceptance {
        input["acceptance"] = json!(acceptance);
    }
    if let Some(depends_on) = depends_on {
        input["depends_on"] = json!(depends_on);
    }
    if let Some(assignee) = assignee {
        input["assignee"] = json!(assignee);
    }
    let response = ok(tool, input).await;
    response["task"]["id"].as_str().unwrap().to_string()
}

async fn task_detail(tool: &KanbanTool, goal_id: &str, task_id: &str) -> Value {
    ok(
        tool,
        json!({
            "action": "get_goal",
            "goal_id": goal_id,
            "view": "task",
            "task_id": task_id,
        }),
    )
    .await
}

async fn mark_running(tool: &KanbanTool, goal_id: &str, task_id: &str) -> Value {
    ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "running",
            "executor_task_id": format!("bg-{task_id}"),
            "child_thread_id": format!("child-{task_id}"),
        }),
    )
    .await
}

async fn mark_verifying(tool: &KanbanTool, goal_id: &str, task_id: &str) -> Value {
    ok(
        tool,
        json!({
            "action": "update_task",
            "goal_id": goal_id,
            "task_id": task_id,
            "status": "verifying",
            "verifier_task_id": format!("verify-{task_id}"),
            "result": "executor summary",
        }),
    )
    .await
}

async fn complete_all_items(tool: &KanbanTool, goal_id: &str, task_id: &str) {
    let detail = task_detail(tool, goal_id, task_id).await;
    let items = detail["task"]["items"].as_array().unwrap().clone();
    for item in items {
        let item_id = item["id"].as_str().unwrap();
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
    }
}

#[test]
fn test_kanban_tool_metadata_and_direct() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    assert_eq!(tool.name(), "Kanban");
    assert!(tool.is_direct());
    assert!(tool.description().contains("coordinator-owned"));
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

    let missing = crate::kanban::types::new_task_id();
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

    let unknown_goal = crate::kanban::types::new_goal_id();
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
    use crate::kanban::types::{MAX_ITEM_TEXT_CHARS, MAX_TITLE_CHARS};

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
async fn test_kanban_middleware_uses_workspace_root_for_subdirectory_session() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_path_buf();
    let subdirectory = root.join("nested");
    std::fs::create_dir_all(&subdirectory).unwrap();

    let middleware = KanbanMiddleware::new(&root);
    let tools = middleware.collect_tools(subdirectory.to_str().unwrap());
    assert_eq!(tools.len(), 1);
    let text = tools[0]
        .invoke(
            json!({"action": "create_goal", "title": "Workspace root board"}),
            ToolContext::new(&[], subdirectory.to_str().unwrap()),
        )
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&text).unwrap();
    let path = response["path"].as_str().unwrap();
    assert!(
        path.starts_with(root.to_str().unwrap()),
        "看板必须写 workspace root，实际: {path}"
    );
    assert!(root.join(".peri/kanban").exists());
    assert!(
        !subdirectory.join(".peri").exists(),
        "子目录会话不得创建独立看板"
    );
}
