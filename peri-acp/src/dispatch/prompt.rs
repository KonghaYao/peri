//! Decode Peri turn requests and normalized stdio input. Public ACP prompt
//! content has already been validated and converted by the stdio adapter.

use peri_acp_types::messages::MessageContent;
use serde_json::Value;

use crate::transport::types::AcpError;

/// Require explicit content. Empty text is a valid request to keep going.
pub fn extract_prompt_params(params: &Value) -> Result<(String, MessageContent), AcpError> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
    let content = params
        .get("message")
        .and_then(|message| message.get("content"))
        .ok_or_else(|| AcpError::new(-32602, "missing message"))?;
    let content = serde_json::from_value(content.clone())
        .map_err(|error| AcpError::new(-32602, format!("invalid message.content: {error}")))?;

    Ok((session_id.to_owned(), content))
}

/// 解析客户端提交的可选插件选择。
///
/// 只接受插件 ID 列表；形状不符时显式拒绝本轮 prompt，不能静默忽略选择后照常
/// 执行（否则用户标签与真实执行语义不一致）。
pub(crate) fn extract_plugin_selections(
    params: &Value,
) -> Result<Vec<peri_acp_types::session::PluginSelection>, AcpError> {
    match params.get("pluginSelections") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|error| AcpError::new(-32602, format!("invalid pluginSelections: {error}"))),
    }
}

/// Validate a `_peri/attempt` request without starting the executor.
pub fn handle_prompt(
    params: &Value,
    session_exists: impl Fn(&str) -> bool,
) -> Result<Value, AcpError> {
    let (session_id, _) = extract_prompt_params(params)?;

    if !session_exists(&session_id) {
        return Err(AcpError::new(-32602, "session not found"));
    }

    Ok(serde_json::json!({}))
}

#[cfg(test)]
#[path = "prompt_test.rs"]
mod tests;
