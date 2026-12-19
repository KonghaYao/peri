//! User-facing Board projection. Host credentials are injected here, never from ACP params.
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

pub(super) async fn handle(
    method: &str,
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
        .is_some_and(crate::session::board_capability_enabled);
    if !beta_enabled {
        return Err(AcpError::new(METHOD_NOT_AVAILABLE, "board_disabled"));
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
    let (name, args) = command(method, params)?;
    let text = pool
        .call_instance_tool(
            "board",
            name,
            args,
            Some(json!({"peri/boardHuman":session_id})),
        )
        .await
        .map_err(|error| {
            tracing::debug!(%session_id, name, "Board request unsuccessful");
            let (code, detail) = if error.contains("forbidden")
                || error.contains("permission")
                || error.contains("unauthorized")
            {
                (-32003, "board_forbidden")
            } else if error.contains("stale page cursor") {
                (-32005, "board_stale")
            } else if error.contains("not_found")
                || error.contains("thread not in a published plan")
            {
                (-32004, "board_not_found")
            } else {
                (INTERNAL_ERROR, "board_unavailable")
            };
            AcpError::new(code, detail)
        })?;
    project(method, &text)
}

fn command(method: &str, params: &Value) -> Result<(&'static str, Value), AcpError> {
    let invalid = || AcpError::new(INVALID_PARAMS, "invalid board request");
    let fields = params.as_object().ok_or_else(invalid)?;
    let require = |key: &str, max: usize| {
        params[key]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= max)
            .map(str::to_owned)
            .ok_or_else(invalid)
    };
    // Board replies have no fixed length cap; reject only empty or NUL text
    // so human answers follow the same free-length rule as Board results.
    let reply_text = || {
        params["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
            .map(str::to_owned)
            .ok_or_else(invalid)
    };
    let allowed: &[&str] = match method {
        "board/reply" => &["taskId", "requestId", "text"],
        "board/unblock" | "board/reopen" => &["taskId"],
        "board/tasks" => &["state", "sort", "cursor", "limit"],
        "board/thread" => &["taskId", "cursor", "limit"],
        "board/inbox" | "board/members" => &["cursor", "limit"],
        "board/summary" => &[],
        _ => return Err(invalid()),
    };
    if fields
        .keys()
        .any(|k| k != "sessionId" && !allowed.contains(&k.as_str()))
    {
        return Err(invalid());
    }
    let action = &method["board/".len()..];
    if action == "reply" {
        return Ok((
            "BoardMessage",
            json!({
                "taskId":require("taskId",128)?,
                "text":reply_text()?,
                "requestId":require("requestId",128)?,
            }),
        ));
    }
    if matches!(action, "unblock" | "reopen") {
        return Ok((
            "BoardControl",
            json!({"taskId":require("taskId",128)?,"action":action}),
        ));
    }

    let mut args = json!({"view":action});
    if action == "thread" {
        args["taskId"] = require("taskId", 128)?.into();
    }
    if let Some(limit) = fields.get("limit") {
        args["limit"] = limit
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(invalid)?
            .into();
    }
    for field in ["sort", "state", "cursor"] {
        if fields.contains_key(field) {
            args[field] = require(field, 256)?.into();
        }
    }
    Ok(("BoardStatus", args))
}

fn project(method: &str, text: &str) -> Result<Value, AcpError> {
    use peri_acp_types::board::{Members, Messages, Summary, Tasks};
    fn typed<T: serde::de::DeserializeOwned + serde::Serialize>(
        text: &str,
    ) -> Result<Value, serde_json::Error> {
        serde_json::to_value(serde_json::from_str::<T>(text)?)
    }
    match method {
        "board/summary" => typed::<Summary>(text),
        "board/tasks" => typed::<Tasks>(text),
        "board/inbox" | "board/thread" => typed::<Messages>(text),
        "board/members" => typed::<Members>(text),
        _ => serde_json::from_str::<serde_json::Map<String, Value>>(text)
            .map(|_| json!({"accepted":true})),
    }
    .map_err(|_| AcpError::new(INTERNAL_ERROR, "invalid board response"))
}

#[cfg(test)]
#[path = "board_test.rs"]
mod tests;
