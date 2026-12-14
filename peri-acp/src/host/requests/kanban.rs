//! `kanban/snapshot`：工作区看板只读投影（设计 §6）。
//!
//! 薄适配器：gate → 会话准入 → 一次 MCP 资源读取 → envelope 解包。看板数据只经
//! 会话 MCP 池的 `kanban://snapshot` 资源到达；宿主不再直接构造看板 store 或复制领域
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
    if params.get("goalId").is_some() {
        return Err(AcpError::new(
            INVALID_PARAMS,
            "goalId is no longer supported",
        ));
    }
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
    let pool = environment
        .cfg
        .mcp_pool
        .as_ref()
        .ok_or_else(|| AcpError::new(INTERNAL_ERROR, "session MCP pool unavailable"))?;
    let uri = "kanban://snapshot";
    let text = pool
        .read_instance_resource("kanban", uri)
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
            || !snapshot.get("tasks").is_some_and(Value::is_array)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_envelope_accepts_revision_and_tasks() {
        let snapshot =
            decode_envelope(r#"{"ok":true,"snapshot":{"revision":3,"tasks":[{"id":"task-1"}]}}"#)
                .unwrap();
        assert_eq!(snapshot["revision"], 3);
        assert_eq!(snapshot["tasks"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn decode_envelope_rejects_missing_tasks_and_legacy_goals_payload() {
        for text in [
            r#"{"ok":true,"snapshot":{"revision":3}}"#,
            r#"{"ok":true,"snapshot":{"revision":3,"goals":[]}}"#,
            r#"{"ok":true,"snapshot":{"revision":"3","tasks":[]}}"#,
            r#"{"ok":true,"snapshot":{"revision":3,"tasks":{}}}"#,
        ] {
            let error = decode_envelope(text).unwrap_err();
            assert_eq!(error.code, INTERNAL_ERROR);
            assert_eq!(error.message, "kanban snapshot payload is malformed");
        }
    }

    #[test]
    fn decode_envelope_maps_error_kinds_to_acp_codes() {
        let not_found = decode_envelope(
            r#"{"ok":false,"error":{"kind":"not_found","message":"kanban task not found"}}"#,
        )
        .unwrap_err();
        assert_eq!(not_found.code, INVALID_PARAMS);
        assert_eq!(not_found.message, "kanban task not found");

        let parse = decode_envelope(
            r#"{"ok":false,"error":{"kind":"parse_error","message":"kanban task file is malformed","path":"task-1.md","line":1}}"#,
        )
        .unwrap_err();
        assert_eq!(parse.code, INTERNAL_ERROR);
        assert_eq!(parse.data.unwrap()["kind"], "parse_error");
    }
}
