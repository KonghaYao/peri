//! `Kanban` 工具测试共用夹具与 action 辅助。

use peri_agent::tools::{BaseTool, ToolContext};
use serde_json::{json, Value};

use crate::tool::KanbanTool;
use crate::types::KanbanError;

pub(crate) struct Fixture {
    _directory: tempfile::TempDir,
    pub(crate) tool: KanbanTool,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let tool = KanbanTool::new(directory.path());
        Self {
            _directory: directory,
            tool,
        }
    }
}

pub(crate) async fn call(tool: &KanbanTool, input: Value) -> Result<Value, KanbanError> {
    let ctx = ToolContext::new(&[], ".");
    match tool.invoke(input, ctx).await {
        Ok(text) => Ok(serde_json::from_str(&text).expect("kanban returns JSON")),
        Err(error) => Err(*error
            .downcast::<KanbanError>()
            .expect("kanban tool errors are KanbanError")),
    }
}

pub(crate) async fn ok(tool: &KanbanTool, input: Value) -> Value {
    call(tool, input)
        .await
        .unwrap_or_else(|error| panic!("kanban call failed: {error}"))
}

pub(crate) async fn err(tool: &KanbanTool, input: Value) -> KanbanError {
    call(tool, input)
        .await
        .expect_err("kanban call should fail")
}

pub(crate) async fn create_task(tool: &KanbanTool, title: &str, priority: &str) -> String {
    let response = ok(
        tool,
        json!({"action": "create_task", "title": title, "priority": priority}),
    )
    .await;
    response["task"]["id"].as_str().unwrap().to_string()
}

pub(crate) async fn create_task_with(
    tool: &KanbanTool,
    title: &str,
    acceptance: Option<Vec<&str>>,
    depends_on: Option<Vec<&str>>,
    assignee: Option<&str>,
) -> Value {
    let mut input = json!({"action": "create_task", "title": title});
    if let Some(acceptance) = acceptance {
        input["acceptance"] = json!(acceptance);
    }
    if let Some(depends_on) = depends_on {
        input["depends_on"] = json!(depends_on);
    }
    if let Some(assignee) = assignee {
        input["assignee"] = json!(assignee);
    }
    ok(tool, input).await
}

pub(crate) async fn add_task(
    tool: &KanbanTool,
    title: &str,
    acceptance: Option<Vec<&str>>,
    depends_on: Option<Vec<&str>>,
    assignee: Option<&str>,
) -> String {
    create_task_with(tool, title, acceptance, depends_on, assignee).await["task"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

pub(crate) async fn task_detail(tool: &KanbanTool, task_id: &str) -> Value {
    ok(
        tool,
        json!({"action": "get_task", "view": "full", "task_id": task_id}),
    )
    .await
}

pub(crate) async fn task_summary(tool: &KanbanTool, task_id: &str) -> Value {
    ok(
        tool,
        json!({"action": "get_task", "view": "summary", "task_id": task_id}),
    )
    .await
}

pub(crate) async fn mark_running(tool: &KanbanTool, task_id: &str) -> Value {
    ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": task_id,
            "status": "running",
            "executor_task_id": format!("bg-{task_id}"),
            "child_thread_id": format!("child-{task_id}"),
        }),
    )
    .await
}

pub(crate) async fn mark_verifying(tool: &KanbanTool, task_id: &str) -> Value {
    ok(
        tool,
        json!({
            "action": "update_task",
            "task_id": task_id,
            "status": "verifying",
            "verifier_task_id": format!("verify-{task_id}"),
            "result": "executor summary",
        }),
    )
    .await
}

pub(crate) async fn complete_all_items(tool: &KanbanTool, task_id: &str) {
    let detail = task_detail(tool, task_id).await;
    let items = detail["task"]["items"].as_array().unwrap().clone();
    for item in items {
        let item_id = item["id"].as_str().unwrap();
        ok(
            tool,
            json!({
                "action": "update_item",
                "task_id": task_id,
                "item_id": item_id,
                "status": "done",
            }),
        )
        .await;
    }
}
