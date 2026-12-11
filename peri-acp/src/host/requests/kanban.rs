//! `kanban/snapshot`：工作区看板只读投影（设计 §6）。
//!
//! 薄适配器：gate → 会话准入 → 一次 MCP 资源读取 → envelope 解包。看板数据只经
//! 会话 MCP 池的 `kanban://` 资源到达；宿主不再直接构造看板 store 或复制领域
//! DTO。失败保留 envelope 的 `{kind,path,line}`，但消息是固定类别文案。

use std::collections::HashMap;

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
        .is_some_and(crate::session::kanban_capability_enabled);
    if !beta_enabled {
        return Err(AcpError::new(METHOD_NOT_AVAILABLE, "kanban_disabled"));
    }
    let environment = session
        .environment
        .as_ref()
        .ok_or_else(|| AcpError::new(INTERNAL_ERROR, "session environment unavailable"))?;
    // Admission check only: the board lives in the session's verified workspace.
    crate::host::workspace::validate_expected(cfg, session_id, Some(&session.cwd)).await?;
    let goal_id = optional_goal_id(params)?;
    let pool = environment
        .cfg
        .mcp_pool
        .as_ref()
        .ok_or_else(|| AcpError::new(INTERNAL_ERROR, "session MCP pool unavailable"))?;
    let uri = match goal_id {
        Some(goal_id) => format!("kanban://goals/{goal_id}"),
        None => "kanban://snapshot".to_string(),
    };
    let text = pool
        .read_instance_resource("kanban", &uri)
        .await
        .map_err(|error| {
            tracing::warn!(
                session = %session_id,
                uri = %uri,
                %error,
                "kanban snapshot resource read failed"
            );
            AcpError::new(INTERNAL_ERROR, "kanban snapshot unavailable")
        })?;
    decode_envelope(&text)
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

/// 成功返回 `snapshot` 对象；失败按 envelope 的 `kind` 映射 ACP 错误码。
fn decode_envelope(text: &str) -> Result<Value, AcpError> {
    let envelope: Value = serde_json::from_str(text).map_err(|error| {
        AcpError::new(INTERNAL_ERROR, format!("invalid kanban envelope: {error}"))
    })?;
    if envelope.get("ok") == Some(&Value::Bool(true)) {
        let snapshot = envelope
            .get("snapshot")
            .cloned()
            .ok_or_else(|| AcpError::new(INTERNAL_ERROR, "kanban envelope is missing snapshot"))?;
        if !snapshot.get("revision").is_some_and(Value::is_u64)
            || !snapshot.get("goals").is_some_and(Value::is_array)
        {
            return Err(AcpError::new(
                INTERNAL_ERROR,
                "kanban snapshot payload is malformed",
            ));
        }
        return Ok(snapshot);
    }
    let error = envelope
        .get("error")
        .ok_or_else(|| AcpError::new(INTERNAL_ERROR, "kanban envelope is missing error"))?;
    let kind = error
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| AcpError::new(INTERNAL_ERROR, "kanban error is missing kind"))?;
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("kanban read failed");
    let code = match kind {
        "invalid_argument" | "not_found" => INVALID_PARAMS,
        _ => INTERNAL_ERROR,
    };
    tracing::warn!(
        kind,
        path = ?error.get("path"),
        line = ?error.get("line"),
        "kanban snapshot board read failed"
    );
    let data = json!({
        "kind": kind,
        "path": error.get("path").cloned().unwrap_or(Value::Null),
        "line": error.get("line").cloned().unwrap_or(Value::Null),
    });
    Err(AcpError::new(code, message).with_data(data))
}
