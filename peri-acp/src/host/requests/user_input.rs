//! Short user input RPCs; execution is admitted separately by the Agent mailbox.

use std::collections::HashMap;
use std::sync::Arc;

use peri_acp_types::session::{
    DispatchUserInputsRequest, EnqueueUserInputRequest, TakeBackUserInputRequest,
    UserInputQueueSnapshot, UserInputQueueSnapshotRequest,
};
use peri_agent::session::user_input_mailbox::UserInputQueueError;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use super::super::{AcpServerConfig, SessionState};
use crate::transport::types::AcpError;
use crate::transport::AcpTransport;

pub(super) async fn handle_user_input(
    method: &str,
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &HashMap<String, SessionState>,
    transport: &Arc<dyn AcpTransport>,
) -> Result<Value, AcpError> {
    let session_id = negotiated_session_id(params, cfg)?;
    sessions
        .get(session_id)
        .ok_or_else(|| AcpError::new(-32602, "session not found"))?;
    handle_prepared_user_input(method, params, cfg, transport).await
}

fn negotiated_session_id<'params>(
    params: &'params Value,
    cfg: &AcpServerConfig,
) -> Result<&'params str, AcpError> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
    if !cfg.session_manager.get_caps(session_id).user_input_queue {
        return Err(AcpError::new(
            -32601,
            "user input queue capability not negotiated",
        ));
    }
    Ok(session_id)
}

pub(super) async fn handle_prepared_user_input(
    method: &str,
    params: &Value,
    cfg: &AcpServerConfig,
    transport: &Arc<dyn AcpTransport>,
) -> Result<Value, AcpError> {
    let session_id = negotiated_session_id(params, cfg)?;
    // 已有回执仍交给邮箱按指纹回放，避免把已接纳的输入误报为新拒绝。
    if super::super::user_input::starts_execution(method)
        && !super::session_io::has_command_receipt(cfg, method, session_id, params)
    {
        super::super::recovery::wiring::ensure_execution_allowed(cfg, session_id)?;
    }
    let mailbox = super::super::user_input::ensure_mailbox(session_id, cfg, transport).await?;
    let receipt = match method {
        "session/input/enqueue" => {
            let request: EnqueueUserInputRequest = decode(params)?;
            if cfg
                .session_manager
                .get_caps(session_id)
                .user_input_queue_tool_boundary
            {
                mailbox.enqueue_at_tool_boundary(&request).await
            } else {
                mailbox.enqueue(&request).await
            }
        }
        "session/input/dispatch" => {
            let request: DispatchUserInputsRequest = decode(params)?;
            mailbox.dispatch(&request).await
        }
        "session/input/takeback" => {
            let request: TakeBackUserInputRequest = decode(params)?;
            mailbox.take_back(&request).await
        }
        "session/input/snapshot" => {
            let request: UserInputQueueSnapshotRequest = decode(params)?;
            // 快照 RPC 是显式对账入口：先按 MQ 查询结果同步记录，再读取纯投影。
            // 查询失败返回 RPC 错误，不能把“未知”伪装成空队列。
            mailbox
                .refresh_from_store()
                .await
                .map_err(|error| AcpError::new(-32603, error.to_string()))?;
            let snapshot = mailbox.snapshot().await;
            if request
                .generation
                .is_some_and(|generation| generation != snapshot.generation)
            {
                return Err(AcpError::new(-32602, "user input queue generation changed")
                    .with_data(serde_json::json!({
                        "rejected": true,
                        "snapshot": snapshot,
                    })));
            }
            return encode(snapshot);
        }
        _ => return Err(AcpError::new(-32601, "unknown user input method")),
    };
    match receipt {
        Ok(receipt) => encode(receipt),
        // 错误响应只附加纯投影：不得查询、清理或推进 revision。
        Err(error) => Err(input_error(method, error, mailbox.snapshot().await)),
    }
}

fn input_error(
    method: &str,
    error: UserInputQueueError,
    snapshot: UserInputQueueSnapshot,
) -> AcpError {
    // 发送查询失败时，选择可能已经发布。-32602 会让客户端按未发送恢复原稿。
    let uncertain = matches!(error, UserInputQueueError::Unconfirmed(_))
        || (method == "session/input/dispatch" && matches!(error, UserInputQueueError::Store(_)));
    AcpError::new(if uncertain { -32603 } else { -32602 }, error.to_string())
        .with_data(serde_json::json!({ "rejected": !uncertain, "snapshot": snapshot }))
}

fn decode<T: DeserializeOwned>(params: &Value) -> Result<T, AcpError> {
    serde_json::from_value(params.clone())
        .map_err(|error| AcpError::new(-32602, format!("invalid user input request: {error}")))
}

fn encode<T: Serialize>(value: T) -> Result<Value, AcpError> {
    serde_json::to_value(value)
        .map_err(|_| AcpError::new(-32603, "user input response serialization failed"))
}

#[cfg(test)]
#[path = "user_input_test.rs"]
mod tests;
