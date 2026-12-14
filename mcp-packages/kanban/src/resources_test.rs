//! `kanban://` 资源：完整快照、失败信封、脱敏与旧 goal 文件忽略。

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use super::server_test_support::{call_json, connect, expect_resource_not_found, read_json, Pair};
use crate::server::{KanbanMcpServer, KANBAN_SNAPSHOT_URI};
use crate::types::{new_item_id, new_task_id};

const TS: &str = "2026-12-10T02:30:00Z";
const TS2: &str = "2026-12-11T02:30:00Z";

async fn board() -> (tempfile::TempDir, Pair) {
    let directory = tempfile::tempdir().unwrap();
    let pair = connect(KanbanMcpServer::new(directory.path())).await;
    (directory, pair)
}

fn write_file(root: &Path, file_name: &str, contents: &str) {
    let directory = root.join(".peri/kanban");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(file_name), contents).unwrap();
}

fn malformed_task(task_id: &str) -> String {
    format!(
        "# Task: redaction\n\n- id: {task_id}\n- status: pending\n- created: {TS}\n- updated: {TS}\n\
         # PRIVATE-NOTE-TEXT\n"
    )
}

fn golden_task(task_id: &str, title: &str, priority: &str, item_a: &str, item_b: &str) -> String {
    format!(
        "# Task: {title}\n\n\
         - id: {task_id}\n- status: done\n- priority: {priority}\n\
         - created: {TS}\n- updated: {TS2}\n- owner_session: legacy-session\n\
         - assignee: coder\n- depends_on:\n- attempts: 1\n\
         - executor_task_id: bg-legacy\n- child_thread_id: child-legacy\n\
         - verifier_task_id: bg-verify\n- result: legacy verified\n\
         - description: legacy description\n\n\
         ### Acceptance\n\n\
         - [x] {item_a} parser keeps files\n\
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
    assert!(templates.is_empty(), "只保留静态 snapshot 资源，无模板");

    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], true);
    assert_eq!(snapshot["snapshot"]["revision"], 0);
    assert_eq!(snapshot["snapshot"]["tasks"], json!([]));
    assert!(snapshot["snapshot"].get("goals").is_none());

    let query = call_json(&peer, "Kanban", json!({"action": "query"})).await;
    assert_eq!(query["total"], 0);
    expect_resource_not_found(&peer, &format!("kanban://goals/{}", new_task_id())).await;
    assert!(
        !directory.path().join(".peri").exists(),
        "只读不创建目录或锁文件"
    );

    pair.shutdown().await;
}

#[tokio::test]
async fn snapshot_returns_the_full_board_in_one_read() {
    let (_directory, pair) = board().await;
    let peer = pair.peer();
    let created = call_json(
        &peer,
        "Kanban",
        json!({
            "action": "create_task",
            "title": "Task",
            "priority": "P1",
            "acceptance": ["first item", "second item"],
        }),
    )
    .await;
    let task_id = created["task"]["id"].as_str().unwrap().to_string();

    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], true);
    let tasks = snapshot["snapshot"]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], task_id);
    assert_eq!(tasks[0]["status"], "pending");
    assert_eq!(tasks[0]["priority"], "P1");
    assert!(tasks[0]["updated"].is_string());
    assert_eq!(tasks[0]["dependsOn"], json!([]));
    assert_eq!(tasks[0]["blockedBy"], json!([]));
    assert_eq!(tasks[0]["staleDispatch"], false);
    assert!(tasks[0].get("goalId").is_none());
    let items = tasks[0]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["text"], "first item");
    assert_eq!(items[1]["text"], "second item");
    assert_ne!(snapshot["snapshot"]["revision"], 0);

    pair.shutdown().await;
}

#[tokio::test]
async fn malformed_task_returns_a_redacted_error_envelope() {
    let (directory, pair) = board().await;
    let peer = pair.peer();
    let task_id = new_task_id();
    let file_name = format!("{task_id}.md");
    write_file(directory.path(), &file_name, &malformed_task(&task_id));

    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], false);
    let error = &snapshot["error"];
    assert_eq!(error["kind"], "parse_error");
    assert_eq!(error["message"], "kanban task file is malformed");
    assert!(error["path"].as_str().unwrap().ends_with(&file_name));
    assert!(error["line"].as_u64().is_some());
    assert!(
        !snapshot.to_string().contains("PRIVATE-NOTE-TEXT"),
        "资源正文不得转发 parser 原文"
    );

    pair.shutdown().await;
}

#[tokio::test]
async fn legacy_and_task_resource_uris_are_resource_not_found() {
    let (_directory, pair) = board().await;
    let peer = pair.peer();

    expect_resource_not_found(&peer, "kanban://nope").await;
    expect_resource_not_found(&peer, "kanban://goals/").await;
    expect_resource_not_found(&peer, "kanban://goals/a/b").await;
    expect_resource_not_found(&peer, &format!("kanban://goals/{}", uuid::Uuid::now_v7())).await;
    expect_resource_not_found(&peer, &format!("kanban://tasks/{}", new_task_id())).await;

    pair.shutdown().await;
}

#[tokio::test]
async fn golden_task_markdown_reads_with_stable_revision() {
    let (directory, pair) = board().await;
    let peer = pair.peer();
    let task_id = new_task_id();
    let item_a = new_item_id();
    let item_b = new_item_id();
    let file_name = format!("{task_id}.md");
    write_file(
        directory.path(),
        &file_name,
        &golden_task(&task_id, "Legacy board", "P1", &item_a, &item_b),
    );

    let first: Value = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    let second: Value = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(first, second, "同一文件两次读取必须得到相同 revision");
    assert_eq!(first["ok"], true);
    assert_ne!(first["snapshot"]["revision"], 0);

    let task = &first["snapshot"]["tasks"][0];
    assert_eq!(task["id"], task_id);
    assert_eq!(task["title"], "Legacy board");
    assert_eq!(task["status"], "done");
    assert_eq!(task["priority"], "P1");
    assert_eq!(task["updated"], TS2);
    assert_eq!(task["attempts"], 1);
    assert_eq!(task["assignee"], "coder");
    assert_eq!(task["items"][0]["id"], item_a);
    assert_eq!(task["items"][0]["status"], "done");
    assert_eq!(task["items"][1]["status"], "pending");

    pair.shutdown().await;
}

#[tokio::test]
async fn snapshot_ignores_legacy_goal_files() {
    let (directory, pair) = board().await;
    let peer = pair.peer();
    let task_id = new_task_id();
    let item = new_item_id();
    write_file(
        directory.path(),
        &format!("{task_id}.md"),
        &golden_task(&task_id, "Task", "P1", &item, &new_item_id()),
    );
    let legacy_name = format!("goal-{}.md", uuid::Uuid::now_v7());
    let legacy_contents = "# Goal: legacy\n\n- version: 1\n";
    write_file(directory.path(), &legacy_name, legacy_contents);

    let snapshot = read_json(&peer, KANBAN_SNAPSHOT_URI).await;
    assert_eq!(snapshot["ok"], true);
    let tasks = snapshot["snapshot"]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], task_id);
    assert_eq!(
        fs::read_to_string(directory.path().join(".peri/kanban").join(&legacy_name)).unwrap(),
        legacy_contents,
        "旧 goal 文件不得被删除或修改"
    );

    pair.shutdown().await;
}

#[tokio::test]
async fn snapshot_revision_is_stable_regardless_of_file_creation_order() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let task_a = new_task_id();
    let task_b = new_task_id();
    let markdown_a = golden_task(&task_a, "A", "P2", &new_item_id(), &new_item_id());
    let markdown_b = golden_task(&task_b, "B", "P0", &new_item_id(), &new_item_id());
    write_file(first.path(), &format!("{task_a}.md"), &markdown_a);
    write_file(first.path(), &format!("{task_b}.md"), &markdown_b);
    write_file(second.path(), &format!("{task_b}.md"), &markdown_b);
    write_file(second.path(), &format!("{task_a}.md"), &markdown_a);

    let first_pair = connect(KanbanMcpServer::new(first.path())).await;
    let second_pair = connect(KanbanMcpServer::new(second.path())).await;
    let first_snapshot = read_json(&first_pair.peer(), KANBAN_SNAPSHOT_URI).await;
    let second_snapshot = read_json(&second_pair.peer(), KANBAN_SNAPSHOT_URI).await;
    assert_eq!(
        first_snapshot, second_snapshot,
        "目录创建顺序不影响快照与 revision"
    );
    assert_eq!(
        first_snapshot["snapshot"]["tasks"][0]["id"], task_b,
        "快照顺序与 board 顺序一致（P0 在前）"
    );
    first_pair.shutdown().await;
    second_pair.shutdown().await;
}
