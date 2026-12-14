//! `kanban://` 资源：完整快照、单 goal、失败信封与脱敏。

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use super::server_test_support::{call_json, connect, expect_resource_not_found, read_json, Pair};
use crate::server::{KanbanMcpServer, KANBAN_GOAL_URI_TEMPLATE, KANBAN_SNAPSHOT_URI};
use crate::types::{new_goal_id, new_item_id, new_task_id};

const TS: &str = "2026-12-10T02:30:00Z";

async fn board() -> (tempfile::TempDir, Pair) {
    let directory = tempfile::tempdir().unwrap();
    let pair = connect(KanbanMcpServer::new(directory.path())).await;
    (directory, pair)
}

fn goal_uri(goal_id: &str) -> String {
    KANBAN_GOAL_URI_TEMPLATE.replace("{goalId}", goal_id)
}

fn write_goal_file(root: &Path, file_name: &str, contents: &str) {
    let directory = root.join(".peri/kanban");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(file_name), contents).unwrap();
}

fn goal_id_from_file_name(file_name: &str) -> String {
    file_name.trim_end_matches(".md").to_string()
}

fn malformed_goal(goal_id: &str, task_id: &str) -> String {
    format!(
        "# Goal: redaction\n\n- version: 1\n- id: {goal_id}\n- status: active\n- priority: P2\n\
         - created: {TS}\n- updated: {TS}\n\n\
         ## Task: t\n\n- id: {task_id}\n- status: pending\n- priority: P2\n- attempts: 0\n\
         # PRIVATE-NOTE-TEXT\n"
    )
}

fn golden_goal(goal_id: &str, task_id: &str, item_a: &str, item_b: &str) -> String {
    format!(
        "# Goal: Legacy board\n\n\
         - version: 1\n- id: {goal_id}\n- status: active\n- priority: P1\n\
         - created: {TS}\n- updated: {TS}\n- owner_session: legacy-session\n\n\
         ## Task: Legacy task\n\n\
         - id: {task_id}\n- status: done\n- priority: P2\n- assignee: coder\n\
         - depends_on:\n- attempts: 1\n- executor_task_id: bg-legacy\n\
         - child_thread_id: child-legacy\n- verifier_task_id: bg-verify\n\
         - result: legacy verified\n\n\
         ### Acceptance\n\n\
         - [x] {item_a} parser keeps old files\n\
         - [ ] {item_b} second item\n\n\
         ### Notes\n\nlegacy notes\n"
    )
}

#[tokio::test]
async fn empty_board_snapshot_is_zero_revision() {
    let (directory, pair) = board().await;
    let peer = pair.peer();

    let resources = peer.list_all_resources().await.unwrap();
    assert!(resources
        .iter()
        .any(|resource| resource.uri == KANBAN_SNAPSHOT_URI));
    let templates = peer.list_all_resource_templates().await.unwrap();
    assert!(templates
        .iter()
        .any(|template| template.uri_template == KANBAN_GOAL_URI_TEMPLATE));

    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], true);
    assert_eq!(snapshot["snapshot"]["revision"], 0);
    assert_eq!(snapshot["snapshot"]["goals"], json!([]));

    for action in ["list_goals", "query"] {
        let body = call_json(&peer, "Kanban", json!({"action": action})).await;
        assert_eq!(body["total"], 0);
    }
    let missing = read_json(&peer, &goal_uri(&new_goal_id())).await;
    assert_eq!(missing["error"]["kind"], "not_found");
    assert!(
        !directory.path().join(".peri").exists(),
        "只读不创建目录或锁文件"
    );

    pair.shutdown().await;
}

#[tokio::test]
async fn snapshot_returns_the_full_tree_in_one_read() {
    let (_directory, pair) = board().await;
    let peer = pair.peer();
    let goal = call_json(
        &peer,
        "Kanban",
        json!({"action": "create_goal", "title": "Tree goal", "priority": "P1"}),
    )
    .await;
    let goal_id = goal["goal"]["id"].as_str().unwrap().to_string();
    let task = call_json(
        &peer,
        "Kanban",
        json!({
            "action": "add_task",
            "goal_id": goal_id,
            "title": "Task",
            "acceptance": ["first item", "second item"],
        }),
    )
    .await;
    let task_id = task["task"]["id"].as_str().unwrap().to_string();

    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], true);
    let goals = snapshot["snapshot"]["goals"].as_array().unwrap();
    assert_eq!(goals.len(), 1);
    assert_eq!(goals[0]["id"], goal_id);
    let tasks = goals[0]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], task_id);
    let items = tasks[0]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["text"], "first item");
    assert_eq!(items[1]["text"], "second item");

    pair.shutdown().await;
}

#[tokio::test]
async fn goal_resource_returns_only_the_requested_goal() {
    let (_directory, pair) = board().await;
    let peer = pair.peer();
    let mut created = Vec::new();
    for title in ["First", "Second"] {
        let goal = call_json(
            &peer,
            "Kanban",
            json!({"action": "create_goal", "title": title}),
        )
        .await;
        created.push(goal["goal"]["id"].as_str().unwrap().to_string());
    }

    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["snapshot"]["goals"].as_array().unwrap().len(), 2);

    let single = read_json(&peer, &goal_uri(&created[1])).await;
    assert_eq!(single["ok"], true);
    let goals = single["snapshot"]["goals"].as_array().unwrap();
    assert_eq!(goals.len(), 1);
    assert_eq!(goals[0]["id"], created[1]);
    assert_ne!(single["snapshot"]["revision"], 0);

    pair.shutdown().await;
}

#[tokio::test]
async fn malformed_goal_returns_a_redacted_error_envelope() {
    let (directory, pair) = board().await;
    let peer = pair.peer();
    let file_name = format!("{}.md", new_goal_id());
    let goal_id = goal_id_from_file_name(&file_name);
    write_goal_file(
        directory.path(),
        &file_name,
        &malformed_goal(&goal_id, &new_task_id()),
    );

    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], false);
    let error = &snapshot["error"];
    assert_eq!(error["kind"], "parse_error");
    assert_eq!(error["message"], "kanban goal file is malformed");
    assert!(error["path"].as_str().unwrap().ends_with(&file_name));
    assert!(error["line"].as_u64().is_some());
    assert!(
        !snapshot.to_string().contains("PRIVATE-NOTE-TEXT"),
        "资源正文不得转发 parser 原文"
    );

    pair.shutdown().await;
}

#[tokio::test]
async fn missing_goal_returns_not_found_envelope() {
    let (_directory, pair) = board().await;
    let peer = pair.peer();
    let missing = new_goal_id();

    let body = read_json(&peer, &goal_uri(&missing)).await;
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "not_found");
    assert_eq!(body["error"]["message"], "kanban goal not found");
    assert!(body["error"]["path"].as_str().unwrap().ends_with(".md"));

    pair.shutdown().await;
}

#[tokio::test]
async fn invalid_goal_id_returns_invalid_argument_envelope() {
    let (_directory, pair) = board().await;
    let peer = pair.peer();

    let body = read_json(&peer, "kanban://goals/not-a-goal-id").await;
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "invalid_argument");
    assert_eq!(body["error"]["message"], "invalid kanban request");

    pair.shutdown().await;
}

#[tokio::test]
async fn unknown_goal_uris_are_resource_not_found() {
    let (_directory, pair) = board().await;
    let peer = pair.peer();

    expect_resource_not_found(&peer, "kanban://nope").await;
    expect_resource_not_found(&peer, "kanban://goals/").await;
    expect_resource_not_found(&peer, "kanban://goals/a/b").await;

    pair.shutdown().await;
}

#[tokio::test]
async fn golden_legacy_markdown_reads_with_stable_revision() {
    let (directory, pair) = board().await;
    let peer = pair.peer();
    let file_name = format!("{}.md", new_goal_id());
    let goal_id = goal_id_from_file_name(&file_name);
    let task_id = new_task_id();
    let item_a = new_item_id();
    let item_b = new_item_id();
    write_goal_file(
        directory.path(),
        &file_name,
        &golden_goal(&goal_id, &task_id, &item_a, &item_b),
    );

    let first: Value = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    let second: Value = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(first, second, "同一文件两次读取必须得到相同 revision");
    assert_eq!(first["ok"], true);
    assert_ne!(first["snapshot"]["revision"], 0);

    let goal = &first["snapshot"]["goals"][0];
    assert_eq!(goal["id"], goal_id);
    assert_eq!(goal["title"], "Legacy board");
    let task = &goal["tasks"][0];
    assert_eq!(task["id"], task_id);
    assert_eq!(task["status"], "done");
    assert_eq!(task["items"][0]["id"], item_a);
    assert_eq!(task["items"][0]["status"], "done");
    assert_eq!(task["items"][1]["status"], "pending");

    pair.shutdown().await;
}
