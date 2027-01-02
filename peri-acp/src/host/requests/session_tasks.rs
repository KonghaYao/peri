//! Background task query/cancel handlers for the owning session tree.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tracing::info;

use super::super::{AcpServerConfig, SessionState};
use crate::session::AcpSession;
use crate::transport::types::AcpError;

/// Outer bound for one ACP `session/cancel-bg-task` response.
///
/// The MCP `tasks/cancel` RPC has its own shorter timeout; this bound keeps the
/// ACP request finite even if another external cancel implementation stays
/// pending. Expiry is a cancellation failure, not a terminal state.
const BG_TASK_CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) async fn handle_cancel_bg_task(
    params: &Value,
    cfg: &AcpServerConfig,
) -> Result<Value, AcpError> {
    let req_session_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
    let task_id = params
        .get("taskId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AcpError::new(-32602, "missing taskId"))?;

    // 会话不存在时如实报错（此前静默返回 success，掩盖取消未生效）
    let session = cfg
        .session_manager
        .get_session(req_session_id)
        .ok_or_else(|| AcpError::new(-32602, format!("session not found: {req_session_id}")))?;
    let manager = Arc::clone(&session.task_manager);
    drop(session);
    let manager = if let Some(child_id) = params.get("childThreadId").and_then(Value::as_str) {
        manager.child_task_manager(child_id).ok_or_else(|| {
            AcpError::new(
                -32602,
                "child resource owner is outside owning session tree",
            )
        })?
    } else {
        manager
    };
    peri_time::timeout(BG_TASK_CANCEL_TIMEOUT, manager.cancel_async(task_id))
        .await
        .map_err(|_| {
            AcpError::new(
                -32603,
                format!(
                    "background task cancellation timed out after {}s",
                    BG_TASK_CANCEL_TIMEOUT.as_secs()
                ),
            )
        })?
        .map_err(|e| AcpError::new(-32603, e.to_string()))?;
    info!(session_id = %req_session_id, task_id = %task_id, "Background task cancelled via ACP");
    Ok(serde_json::json!({ "success": true }))
}

fn retains_host(session: &AcpSession, state: Option<&SessionState>) -> bool {
    state.is_some_and(|state| {
        state.cancel_token.is_some()
            || state.continuation_in_flight
            || state.recovery_settlement_pending
    }) || session.pending_compact.is_running()
        || session.goal_state.has_scheduled_recovery()
        || session.v2_message_queue.has_online_obligations()
        || session
            .user_input_mailbox
            .as_ref()
            .is_some_and(|mailbox| mailbox.active_run_ticket().is_some())
}

pub(crate) fn handle_bg_tasks(
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &HashMap<String, SessionState>,
) -> Result<Value, AcpError> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
    let session = cfg
        .session_manager
        .get_session(session_id)
        .ok_or_else(|| AcpError::new(-32602, "session not found"))?;
    let child = params.get("childThreadId").and_then(Value::as_str);
    let manager = if let Some(child_id) = child {
        session
            .task_manager
            .child_task_manager(child_id)
            .ok_or_else(|| {
                AcpError::new(
                    -32602,
                    "child resource owner is outside owning session tree",
                )
            })?
    } else {
        session.task_manager.clone()
    };
    let mut snapshot = super::super::task_snapshot_value(manager.snapshot());
    // The prompt reply's `pendingTasks` uses the tree-wide count; expose the
    // same authority so a caller that must keep the host alive (swarm
    // retirement) does not undercount child-owned work.
    snapshot["unsettled"] = json!(manager.active_count_including_children());
    // An observer, retry or accepted online selection can outlive its Turn.
    // None is safely reconstructed just by knowing the external task ID.
    let retained = manager.requires_live_host() || retains_host(&session, sessions.get(session_id));
    let thread_id = session.thread_id.clone();
    drop(session);
    // A recovered leaf can have an offline recipient. It owns a separate
    // session, so it need not have any task registered on the root.
    let recovered_work = || {
        cfg.session_manager
            .recovered_children_of_tree(&thread_id)
            .into_iter()
            .any(|record| {
                let id = &record.child_session_id;
                let Some(state) = sessions
                    .get(id)
                    .filter(|state| state.session_generation == record.session_generation)
                else {
                    return false;
                };
                cfg.session_manager.get_session(id).is_none_or(|child| {
                    child.task_manager.requires_live_host() || retains_host(&child, Some(state))
                })
            })
    };
    snapshot["retained"] = json!(retained || (child.is_none() && recovered_work()));
    Ok(snapshot)
}
