//! `kanban/snapshot`：工作区看板只读投影（设计 §6）。
//!
//! 只读 `.peri/kanban/`，不写看板、不触发分派。`kanban-v1` 的冻结判定与会话
//! 发布共用 [`crate::session::coordinator_beta_enabled`]：flag 关闭或槽位被显式
//! 关闭都返回 `kanban_disabled`，不暴露空快照。

use std::collections::HashMap;

use peri_acp_types::kanban::{KanbanGoal, KanbanItem, KanbanSnapshot, KanbanTask};
use serde_json::{json, Value};

use super::super::SessionState;
use crate::host::AcpServerConfig;
use crate::transport::types::AcpError;

/// ACP error code for methods the session may not use.
const METHOD_NOT_AVAILABLE: i64 = -32601;
/// ACP error code for malformed request parameters.
const INVALID_PARAMS: i64 = -32602;
/// ACP error code for board read failures after admission.
const INTERNAL_ERROR: i64 = -32603;

pub(super) async fn handle_snapshot(
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &HashMap<String, SessionState>,
) -> Result<Value, AcpError> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AcpError::new(INVALID_PARAMS, "missing sessionId"))?;
    let session = sessions
        .get(session_id)
        .ok_or_else(|| AcpError::new(INVALID_PARAMS, "session not found"))?;
    if session.closing {
        return Err(AcpError::new(INVALID_PARAMS, "session is closing"));
    }
    let beta_enabled = session
        .frozen
        .as_ref()
        .is_some_and(crate::session::coordinator_beta_enabled);
    if !beta_enabled {
        return Err(AcpError::new(METHOD_NOT_AVAILABLE, "kanban_disabled"));
    }
    // Admission check only: the board lives in the session's verified workspace.
    if session.environment.is_none() {
        return Err(AcpError::new(
            INTERNAL_ERROR,
            "session environment unavailable",
        ));
    }
    let workspace =
        crate::host::workspace::validate_expected(cfg, session_id, Some(&session.cwd)).await?;
    let goal_id = optional_goal_id(params)?;

    let store = peri_middlewares::kanban::KanbanStore::new(workspace.root);
    let goals = match goal_id {
        Some(goal_id) => vec![store.load_goal(goal_id).map_err(board_error)?],
        None => store.load_all_goals().map_err(board_error)?,
    };
    let snapshot = snapshot_from_goals(&goals);
    serde_json::to_value(snapshot)
        .map_err(|error| AcpError::new(INTERNAL_ERROR, format!("encode kanban snapshot: {error}")))
}

/// `goalId` 为空视为未指定；非字符串或空串之外的空白直接拒绝。
fn optional_goal_id(params: &Value) -> Result<Option<&str>, AcpError> {
    match params.get("goalId") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id)) if id.trim().is_empty() => Ok(None),
        Some(Value::String(id)) => Ok(Some(id)),
        Some(_) => Err(AcpError::new(INVALID_PARAMS, "goalId must be a string")),
    }
}

fn snapshot_from_goals(goals: &[peri_middlewares::kanban::Goal]) -> KanbanSnapshot {
    let goals: Vec<KanbanGoal> = goals.iter().map(goal_to_dto).collect();
    KanbanSnapshot {
        revision: revision_of(&goals),
        goals,
    }
}

fn goal_to_dto(goal: &peri_middlewares::kanban::Goal) -> KanbanGoal {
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
            .map(|task| task_to_dto(goal, task))
            .collect(),
    }
}

fn task_to_dto(
    goal: &peri_middlewares::kanban::Goal,
    task: &peri_middlewares::kanban::Task,
) -> KanbanTask {
    KanbanTask {
        id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.as_str().to_string(),
        priority: task.priority.as_str().to_string(),
        assignee: task.assignee.clone(),
        depends_on: task.depends_on.clone(),
        attempts: task.attempts,
        blocked_by: task.blocked_by(goal),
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
fn stale_dispatch(task: &peri_middlewares::kanban::Task) -> bool {
    match task.status {
        peri_middlewares::kanban::types::TaskStatus::Running => {
            task.executor_task_id.is_none() || task.child_thread_id.is_none()
        }
        peri_middlewares::kanban::types::TaskStatus::Verifying => task.verifier_task_id.is_none(),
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

/// Keep the board error structured: code, file and line travel in `data`; the
/// message is the parser/store diagnostic and never a task body the caller added.
fn board_error(error: peri_middlewares::kanban::KanbanError) -> AcpError {
    let code = match error.kind() {
        peri_middlewares::kanban::KanbanErrorKind::InvalidArgument
        | peri_middlewares::kanban::KanbanErrorKind::NotFound => INVALID_PARAMS,
        peri_middlewares::kanban::KanbanErrorKind::ParseError
        | peri_middlewares::kanban::KanbanErrorKind::InvalidTransition
        | peri_middlewares::kanban::KanbanErrorKind::MissingAcceptance
        | peri_middlewares::kanban::KanbanErrorKind::DependencyUnmet
        | peri_middlewares::kanban::KanbanErrorKind::DependencyCycle
        | peri_middlewares::kanban::KanbanErrorKind::IoError => INTERNAL_ERROR,
    };
    AcpError::new(code, error.to_string()).with_data(json!({
        "kind": error.code(),
        "path": error.path().map(|path| path.display().to_string()),
        "line": error.line(),
    }))
}
