use std::collections::HashMap;
use std::sync::Arc;

use peri_acp_types::session::SESSION_INPUT_CLOSING_REASON;
use serde_json::{json, Value};

use super::super::{AcpServerConfig, SessionState};
use crate::transport::types::AcpError;
use crate::transport::AcpTransport;

pub(in crate::host) fn handles(method: &str) -> bool {
    matches!(
        method,
        "session/input/enqueue"
            | "session/input/dispatch"
            | "session/input/takeback"
            | "session/input/snapshot"
            | "_peri/cron_activity"
    )
}

/// 输入变更被会话关闭拒绝：与 `-32010` 一起携带稳定 `data.reason`。
fn input_closing_error() -> AcpError {
    AcpError::new(-32010, "Session is closing")
        .with_data(json!({ "reason": SESSION_INPUT_CLOSING_REASON }))
}

fn is_input_mutation(method: &str) -> bool {
    matches!(
        method,
        "session/input/enqueue" | "session/input/dispatch" | "session/input/takeback"
    )
}

/// 会话关闭时拒绝请求：只有输入变更（enqueue/dispatch/takeback）携带稳定标记。
///
/// 其它方法或其它 `-32010` 冲突保持裸错误，客户端不得据此断定请求未受理。
pub(in crate::host) fn closing_error(method: &str) -> AcpError {
    if is_input_mutation(method) {
        input_closing_error()
    } else {
        AcpError::new(-32010, "Session is closing")
    }
}

/// 关闭闸门是否应让这次请求继续：既有命令回执优先于关闭拒绝，
/// 否则一次可能已受理请求的重试会被误判为确定未受理。
///
/// 回执只随 generation 生命周期回收，保留期间按 `commandId` 解析；
/// 请求内容与回执指纹不符时仍由邮箱在回放路径拒绝。
pub(in crate::host) fn has_command_receipt(
    cfg: &AcpServerConfig,
    method: &str,
    session_id: &str,
    params: &Value,
) -> bool {
    is_input_mutation(method)
        && params
            .get("commandId")
            .and_then(Value::as_str)
            .is_some_and(|command_id| {
                cfg.session_manager
                    .user_input_mailbox_for(session_id)
                    .is_some_and(|mailbox| mailbox.has_command_receipt(command_id))
            })
}

pub(in crate::host) fn prepare(
    method: &str,
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &HashMap<String, SessionState>,
) -> Result<Option<Arc<super::super::workspace::SessionEnvironment>>, AcpError> {
    let session_id = params.get("sessionId").and_then(Value::as_str);
    let state = session_id.and_then(|session_id| sessions.get(session_id));
    if handles(method) {
        let state = state.ok_or_else(|| AcpError::new(-32602, "session not found"))?;
        if method != "session/input/snapshot"
            && state.closing
            && !session_id.is_some_and(|id| has_command_receipt(cfg, method, id, params))
        {
            return Err(closing_error(method));
        }
        if method == "_peri/cron_activity" && state.environment.is_none() {
            return Err(AcpError::new(-32603, "session environment unavailable"));
        }
    }
    Ok(state.and_then(|state| state.environment.clone()))
}

pub(in crate::host) async fn handle(
    method: &str,
    params: &Value,
    cfg: &AcpServerConfig,
    transport: &Arc<dyn AcpTransport>,
) -> Result<Value, AcpError> {
    match method {
        "_peri/cron_activity" => {
            let id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
            let active = super::cron::has_active_work(cfg, id).await?;
            Ok(serde_json::json!({ "active": active }))
        }
        "session/input/enqueue"
        | "session/input/dispatch"
        | "session/input/takeback"
        | "session/input/snapshot" => {
            super::user_input::handle_prepared_user_input(method, params, cfg, transport).await
        }
        _ => Err(AcpError::new(-32601, "unknown session IO method")),
    }
}
