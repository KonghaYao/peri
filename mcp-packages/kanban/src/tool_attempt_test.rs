//! 多路证明的异步回执：通过实际 Kanban 工具、同一工作区的持久卡片验证。

use serde_json::{json, Value};

use crate::tool_test_support::{
    add_task, complete_all_items, err, mark_running, mark_verifying, ok, task_detail, Fixture,
};
use crate::KanbanTool;

async fn running_proof(tool: &KanbanTool, title: &str) -> String {
    let id = add_task(
        tool,
        title,
        Some(vec!["证明", "反例搜索", "形式化"]),
        None,
        None,
    )
    .await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": id, "status": "ready"}),
    )
    .await;
    mark_running(tool, &id).await;
    id
}

fn retry(id: &str) -> Value {
    json!({
        "action": "update_task", "task_id": id, "status": "running",
        "executor_task_id": "bg-proof-b", "child_thread_id": "proof-b"
    })
}

#[tokio::test]
async fn replay_preserves_evidence_but_a_new_proof_must_pass_before_synthesis() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let sibling = KanbanTool::new(tool.store().workspace_root());
    let (id, lemma) = tokio::join!(
        running_proof(tool, "证明主引理"),
        running_proof(&sibling, "证明边界引理")
    );
    let downstream = add_task(
        tool,
        "合并两路证明",
        Some(vec!["核对前提"]),
        Some(vec![&id, &lemma]),
        None,
    )
    .await;
    complete_all_items(&sibling, &lemma).await;
    mark_verifying(&sibling, &lemma).await;
    ok(
        &sibling,
        json!({
            "action": "update_task", "task_id": lemma, "status": "done",
            "verifier_task_id": format!("verify-{lemma}")
        }),
    )
    .await;
    complete_all_items(tool, &id).await;
    mark_verifying(tool, &id).await;
    let before = task_detail(tool, &id).await;
    mark_running(tool, &id).await;
    assert_eq!(task_detail(tool, &id).await, before);

    let second = ok(tool, retry(&id)).await;
    assert_eq!(second["task"]["attempts"], 2);
    assert_eq!(second["task"]["item_counts"]["pending"], 3);
    assert!(second["task"].get("verifier_task_id").is_none());
    ok(
        tool,
        json!({
            "action": "update_task", "task_id": id, "status": "verifying",
            "verifier_task_id": "bg-review-b", "expected_attempts": 2
        }),
    )
    .await;
    // 回放旧 running 时若只比较回执，会被误识为第三轮真实重派。
    let reviewing = task_detail(tool, &id).await;
    let old_launch = json!({
        "action":"update_task", "task_id":id, "status":"running", "expected_attempts":0,
        "executor_task_id":format!("bg-{id}"), "child_thread_id":format!("child-{id}")
    });
    assert_eq!(err(&sibling, old_launch).await.code(), "invalid_transition");
    assert_eq!(task_detail(tool, &id).await, reviewing);
    let done = json!({
        "action": "update_task", "task_id": id, "status": "done",
        "verifier_task_id": "bg-review-b", "expected_attempts": 2
    });
    assert_eq!(err(tool, done.clone()).await.code(), "missing_acceptance");
    let ready = json!({"action": "update_task", "task_id": downstream, "status": "ready"});
    assert_eq!(err(tool, ready.clone()).await.code(), "dependency_unmet");
    assert_eq!(
        task_detail(tool, &downstream).await["task"]["blocked_by"],
        json!([id])
    );

    complete_all_items(tool, &id).await;
    // 旧证明的成功消息在第二轮验收期间到达，不得代替新的复核。
    let mut late = done.clone();
    late["expected_attempts"] = json!(1);
    late["verifier_task_id"] = json!(format!("verify-{id}"));
    assert_eq!(err(&sibling, late).await.code(), "invalid_transition");
    ok(tool, done).await;
    assert_eq!(ok(tool, ready).await["task"]["status"], "ready");
}

#[tokio::test]
async fn blocked_then_redispatched_proof_reopens_all_checks() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let id = running_proof(tool, "证明主引理").await;
    let detail = task_detail(tool, &id).await;
    for (index, status) in ["done", "skipped", "in_progress"].into_iter().enumerate() {
        ok(
            tool,
            json!({
                "action": "update_item", "task_id": id, "status": status,
                "item_id": detail["task"]["items"][index]["id"]
            }),
        )
        .await;
    }
    ok(
        tool,
        json!({
            "action": "update_task", "task_id": id, "status": "blocked",
            "reason": "题设变更，需要新的证明"
        }),
    )
    .await;
    ok(
        tool,
        json!({"action": "update_task", "task_id": id, "status": "ready"}),
    )
    .await;
    ok(tool, retry(&id)).await;
    let fresh = task_detail(tool, &id).await;
    assert_eq!(fresh["task"]["attempts"], 2);
    assert_eq!(fresh["task"]["item_counts"]["pending"], 3);
}

#[tokio::test]
async fn executor_cannot_reuse_its_own_receipt_to_verify() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let id = running_proof(tool, "证明主引理").await;
    let before = task_detail(tool, &id).await;
    let failure = err(
        tool,
        json!({
            "action": "update_task", "task_id": id, "status": "verifying",
            "verifier_task_id": format!("  bg-{id}  ")
        }),
    )
    .await;
    assert_eq!(failure.code(), "invalid_transition");
    assert_eq!(task_detail(tool, &id).await, before);
    mark_verifying(tool, &id).await;
}

#[tokio::test]
async fn late_worker_cannot_change_a_new_attempt_with_the_old_counter() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let id = running_proof(tool, "证明主引理").await;
    let first = task_detail(tool, &id).await;
    let item = &first["task"]["items"][0]["id"];
    mark_verifying(tool, &id).await;
    ok(tool, retry(&id)).await;
    for mut update in [
        json!({"action": "update_task", "result": "补充材料"}),
        json!({"action": "update_item", "item_id": item, "status": "done"}),
        json!({"action": "add_item", "text": "检查旧引理"}),
    ] {
        let before = task_detail(tool, &id).await;
        update["task_id"] = json!(id);
        update["expected_attempts"] = first["task"]["attempts"].clone();
        assert_eq!(err(tool, update.clone()).await.code(), "invalid_transition");
        assert_eq!(task_detail(tool, &id).await, before);
        update["expected_attempts"] = json!(2);
        assert_eq!(ok(tool, update).await["task"]["attempts"], 2);
        assert_ne!(task_detail(tool, &id).await, before);
    }
}

#[tokio::test]
async fn inconsistent_restored_receipts_are_visible_and_cannot_unlock_dependents() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let id = running_proof(tool, "复核恢复前的证明").await;
    complete_all_items(tool, &id).await;
    mark_verifying(tool, &id).await;
    let original = tool.store().load_task(&id).unwrap();
    for missing in ["executor", "child", "verifier", "duplicate"] {
        let mut task = original.clone();
        match missing {
            "executor" => task.executor_task_id = None,
            "child" => task.child_thread_id = None,
            "verifier" => task.verifier_task_id = None,
            _ => task.verifier_task_id = task.executor_task_id.clone(),
        }
        tool.store()
            .save_task(std::slice::from_ref(&task), &task)
            .unwrap();
        let query = ok(tool, json!({"action":"query"})).await;
        assert_eq!(query["tasks"][0]["stale_dispatch"], true);
        assert_eq!(query["tasks"][0]["unverified_dispatch"], false);
        let loaded = tool.store().load_board().unwrap();
        assert!(crate::snapshot::snapshot_from_tasks(&loaded).tasks[0].stale_dispatch);
        let done = json!({"action":"update_task","task_id":id,"status":"done"});
        assert_eq!(err(tool, done).await.code(), "invalid_transition");
        assert_eq!(tool.store().load_task(&id).unwrap(), task);
    }
}

#[tokio::test]
async fn old_card_receipts_signal_retry_even_without_a_counter_and_overflow_is_rejected() {
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let id = running_proof(tool, "恢复旧版卡片").await;
    complete_all_items(tool, &id).await;
    ok(
        tool,
        json!({"action":"update_task","task_id":id,"status":"blocked","reason":"recheck"}),
    )
    .await;
    ok(
        tool,
        json!({"action":"update_task","task_id":id,"status":"ready"}),
    )
    .await;
    let mut task = tool.store().load_task(&id).unwrap();
    task.attempts = u32::MAX;
    tool.store()
        .save_task(std::slice::from_ref(&task), &task)
        .unwrap();
    assert_eq!(err(tool, retry(&id)).await.code(), "invalid_transition");
    assert_eq!(tool.store().load_task(&id).unwrap(), task);
    let path = tool.store().task_path(&id).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        path,
        text.replace(&format!("- attempts: {}\n", u32::MAX), ""),
    )
    .unwrap();
    let retried = ok(tool, retry(&id)).await;
    assert_eq!(retried["task"]["attempts"], 1);
    assert_eq!(retried["task"]["item_counts"]["pending"], 3);
}

/// 每条分支的迟到验收与改派竞争：先落盘则被重开，后落盘则被拒绝。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_proof_branches_cannot_carry_old_passes_into_synthesis() {
    use crate::tool_test_support::call;
    let fixture = Fixture::new();
    let tool = &fixture.tool;
    let mut races = tokio::task::JoinSet::new();
    for n in 0..8 {
        let workspace = tool.store().workspace_root().to_owned();
        races.spawn(async move {
            let dispatcher = KanbanTool::new(&workspace);
            let reviewer = KanbanTool::new(&workspace);
            let id = running_proof(&dispatcher, &format!("独立子引理 {n}")).await;
            mark_verifying(&dispatcher, &id).await;
            let task = task_detail(&reviewer, &id).await;
            let mut launch = retry(&id);
            launch["expected_attempts"] = json!(1);
            launch["executor_task_id"] = json!(format!("bg-retry-{n}"));
            launch["child_thread_id"] = json!(format!("proof-retry-{n}"));
            let pass = json!({
                "action":"update_item", "task_id":id, "expected_attempts":1,
                "item_id":task["task"]["items"][0]["id"], "status":"done"
            });
            let (_, old) = tokio::join!(ok(&dispatcher, launch), call(&reviewer, pass));
            match old {
                Ok(value) => assert_eq!(value["task"]["attempts"], 1),
                Err(conflict) => assert_eq!(conflict.code(), "invalid_transition"),
            }
            let current = task_detail(&dispatcher, &id).await;
            assert_eq!(current["task"]["attempts"], 2);
            assert_eq!(current["task"]["item_counts"]["pending"], 3);
            id
        });
    }
    let mut ids = Vec::new();
    while let Some(result) = races.join_next().await {
        ids.push(result.unwrap());
    }
    let synthesis = add_task(
        tool,
        "总证明与交叉复核",
        Some(vec!["核对八条引理的假设与引用"]),
        Some(ids.iter().map(String::as_str).collect()),
        None,
    )
    .await;
    let current = task_detail(tool, &synthesis).await;
    assert_eq!(current["task"]["blocked_by"].as_array().unwrap().len(), 8);
}
