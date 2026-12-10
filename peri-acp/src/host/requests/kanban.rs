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
/// message is a fixed kind-level diagnostic, never the parser/store text, which
/// can embed note bodies the read-only panel must not display.
type KanbanErrorKind = peri_middlewares::kanban::KanbanErrorKind;

fn board_error(error: peri_middlewares::kanban::KanbanError) -> AcpError {
    let kind = error.kind();
    let code = match kind {
        KanbanErrorKind::InvalidArgument | KanbanErrorKind::NotFound => INVALID_PARAMS,
        KanbanErrorKind::ParseError
        | KanbanErrorKind::InvalidTransition
        | KanbanErrorKind::MissingAcceptance
        | KanbanErrorKind::DependencyUnmet
        | KanbanErrorKind::DependencyCycle
        | KanbanErrorKind::IoError => INTERNAL_ERROR,
    };
    tracing::warn!(
        kind = error.code(),
        path = ?error.path(),
        line = ?error.line(),
        "kanban snapshot board read failed"
    );
    AcpError::new(code, board_error_message(kind)).with_data(json!({
        "kind": error.code(),
        "path": error.path().map(|path| path.display().to_string()),
        "line": error.line(),
    }))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    /// Notes 行含 `# ...` 时 parser 的 "unexpected heading" 诊断会复制该行正文；
    /// 面板只允许固定诊断 + 结构化 path/line（设计 §6 只读视图）。
    #[test]
    fn kanban_board_error_redacts_note_like_parser_text() {
        let path = std::path::Path::new("/w/.peri/kanban/goal-1.md");
        let content = format!(
            "# Goal: redaction\n\n- version: 1\n- id: {}\n- status: active\n- priority: P2\n\
             - created: 2026-12-10T02:30:00Z\n- updated: 2026-12-10T02:30:00Z\n\n\
             ## Task: t\n\n- id: {}\n- status: pending\n- priority: P2\n- attempts: 0\n\
             # PRIVATE-NOTE-TEXT\n",
            peri_middlewares::kanban::types::new_goal_id(),
            peri_middlewares::kanban::types::new_task_id(),
        );
        let error =
            peri_middlewares::kanban::parse_goal_at(path, &content).expect_err("必须是解析错误");
        let original_line = error.line();
        assert!(
            error.to_string().contains("PRIVATE-NOTE-TEXT"),
            "前提：原始诊断确实复述了 note 文本"
        );

        let mapped = board_error(error);

        assert!(
            !mapped.message.contains("PRIVATE-NOTE-TEXT"),
            "面板消息不得转发 parser 诊断: {}",
            mapped.message
        );
        assert_eq!(mapped.message, "kanban goal file is malformed");
        let data = mapped.data.expect("结构化数据必须保留 path/line/kind");
        assert_eq!(data["kind"], "parse_error");
        assert_eq!(data["path"], "/w/.peri/kanban/goal-1.md");
        assert_eq!(
            data["line"].as_u64().map(|line| line as usize),
            original_line
        );
    }
}
