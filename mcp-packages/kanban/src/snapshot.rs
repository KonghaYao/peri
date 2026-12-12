//! `kanban://` 资源正文：领域树 → 线协议快照与固定信封。
//!
//! 读取失败作为**资源正文**返回，而不是 MCP transport error：
//! `read_instance_resource` 只能拿到文本，无法携带 `McpError.data`，而面板需要
//! `{kind,path,line}`。`message` 只放固定类别文案，parser/store 原文只进日志，
//! 保持只读面板的脱敏语义。

use peri_acp_types::kanban::{KanbanGoal, KanbanItem, KanbanSnapshot, KanbanTask};
use serde_json::{json, Value};

use crate::types::{Goal, KanbanError, KanbanErrorKind, Task, TaskStatus};

/// 完整 goal/task/item 树；空看板 revision 为 0。
pub(crate) fn snapshot_from_goals(goals: &[Goal]) -> KanbanSnapshot {
    let goals: Vec<KanbanGoal> = goals.iter().map(goal_to_dto).collect();
    KanbanSnapshot {
        revision: revision_of(&goals),
        goals,
    }
}

/// 成功信封：`{ok: true, snapshot: {revision, goals}}`。
pub(crate) fn success_envelope(goals: &[Goal]) -> Value {
    json!({ "ok": true, "snapshot": snapshot_from_goals(goals) })
}

/// 失败信封：`{ok: false, error: {kind, message, path, line}}`。
pub(crate) fn error_envelope(error: &KanbanError) -> Value {
    tracing::warn!(
        kind = error.code(),
        path = ?error.path(),
        line = ?error.line(),
        "kanban resource read failed"
    );
    json!({
        "ok": false,
        "error": {
            "kind": error.code(),
            "message": board_error_message(error.kind()),
            "path": error.path().map(|path| path.display().to_string()),
            "line": error.line(),
        }
    })
}

fn goal_to_dto(goal: &Goal) -> KanbanGoal {
    let done = goal.completed_task_ids();
    KanbanGoal {
        id: goal.id.clone(),
        title: goal.title.clone(),
        status: goal.status.as_str().to_string(),
        priority: goal.priority.as_str().to_string(),
        updated: goal.updated.clone(),
        description: goal.description.clone(),
        tasks: goal
            .tasks
            .iter()
            .map(|task| task_to_dto(&done, task))
            .collect(),
    }
}

fn task_to_dto(done: &std::collections::HashSet<&str>, task: &Task) -> KanbanTask {
    KanbanTask {
        id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.as_str().to_string(),
        priority: task.priority.as_str().to_string(),
        assignee: task.assignee.clone(),
        depends_on: task.depends_on.clone(),
        attempts: task.attempts,
        blocked_by: task.blocked_by_in(done),
        stale_dispatch: stale_dispatch(task),
        items: task
            .items
            .iter()
            .map(|item| KanbanItem {
                id: item.id.clone(),
                text: item.text.clone(),
                status: item.status.as_str().to_string(),
            })
            .collect(),
    }
}

/// running 需要 executor 与 child thread；verifying 需要 verifier。缺失即陈旧引用。
fn stale_dispatch(task: &Task) -> bool {
    match task.status {
        TaskStatus::Running => task.executor_task_id.is_none() || task.child_thread_id.is_none(),
        TaskStatus::Verifying => task.verifier_task_id.is_none(),
        _ => false,
    }
}

/// FNV-1a over the serialized goal tree; empty board has revision 0.
fn revision_of(goals: &[KanbanGoal]) -> u64 {
    if goals.is_empty() {
        return 0;
    }
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let bytes = serde_json::to_vec(goals).expect("kanban snapshot goals are serializable");
    for byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 面板可见的固定类别文案；不得携带 parser/store 原文。
fn board_error_message(kind: KanbanErrorKind) -> &'static str {
    match kind {
        KanbanErrorKind::InvalidArgument => "invalid kanban request",
        KanbanErrorKind::NotFound => "kanban goal not found",
        KanbanErrorKind::ParseError => "kanban goal file is malformed",
        KanbanErrorKind::InvalidTransition => "kanban task transition rejected",
        KanbanErrorKind::MissingAcceptance => "kanban task lacks acceptance items",
        KanbanErrorKind::DependencyUnmet => "kanban task dependency is unmet",
        KanbanErrorKind::DependencyCycle => "kanban task dependency cycle",
        KanbanErrorKind::IoError => "kanban store read failed",
    }
}
