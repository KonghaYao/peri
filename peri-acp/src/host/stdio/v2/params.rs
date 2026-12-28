//! ACP v2 request validation and host input preparation.

use std::path::Path;

use peri_acp_types::messages::ContentBlock;
use serde_json::{json, Value};

use crate::transport::types::AcpError;

use super::{capabilities, errors};

/// The shared host supplies the replay marks and durable delivery events this
/// transport needs, even for clients that only use standard v2 methods.
pub(super) fn initialize_params(mut params: Value) -> Result<Value, AcpError> {
    crate::dispatch::validate_initialize(&params)?;
    if let Some(meta) = params
        .pointer_mut("/capabilities/_meta")
        .and_then(Value::as_object_mut)
    {
        if meta.get("peri.extensions").and_then(Value::as_bool) == Some(true) {
            // The history profile requires explicit rejection when unavailable.
            // Silently ignoring it would deliver a different history contract.
            if meta.contains_key("peri.history") {
                return Err(errors::invalid_params(
                    "The peri.history profile is unavailable over stdio",
                ));
            }
            meta.retain(|name, _| capabilities::supports_meta(name));
        } else {
            meta.retain(|name, _| !name.starts_with("peri.") || capabilities::is_event_meta(name));
        }
    }
    params["capabilities"]["_meta"]["peri.userInputQueue"] = json!(true);
    // 内部队列投影也使用 schema 2；是否对外回显由原始客户端声明决定。
    params["capabilities"]["_meta"][peri_acp_types::peri_caps::PERI_EVENT_SCHEMA_KEY] =
        json!(peri_acp_types::peri_caps::PERI_EVENT_SCHEMA);
    params["capabilities"]["_meta"]["peri.replay"] = json!(true);
    Ok(params)
}

/// Validate the setup parameters both session entry points share.
///
/// `cwd` is required and must be absolute (pinned `AbsolutePath`). The adapter
/// advertises neither `additionalDirectories` nor `systemPrompt`, so a client
/// that sends them is told so rather than having them silently dropped.
pub(super) fn setup_params(params: &Value) -> Result<(), AcpError> {
    let cwd = params
        .get("cwd")
        .and_then(Value::as_str)
        .ok_or_else(|| errors::invalid_params("cwd is required"))?;
    if !Path::new(cwd).is_absolute() {
        return Err(errors::invalid_params("cwd must be an absolute path"));
    }
    if params
        .get("additionalDirectories")
        .and_then(Value::as_array)
        .is_some_and(|roots| !roots.is_empty())
    {
        return Err(errors::invalid_params(
            "additionalDirectories is not advertised by Peri ACP v2",
        ));
    }
    if params
        .get("systemPrompt")
        .is_some_and(|prompt| !prompt.is_null())
    {
        return Err(errors::invalid_params(
            "systemPrompt is not advertised by Peri ACP v2",
        ));
    }
    Ok(())
}

/// The durable input uses Peri message content. The delivery echo and the
/// idempotency signature use the accepted ACP v2 representation.
#[derive(Debug)]
pub(super) struct PromptBlocks {
    pub content: Vec<ContentBlock>,
    pub echo: Value,
}

/// Translate the v2 prompt content blocks the adapter accepts.
///
/// `resource_link` is passed as a text reference (never fetched); `audio` and
/// embedded `resource` blocks are rejected with Invalid params, matching the
/// agent capabilities advertised in `initialize`.
pub(super) fn prompt_blocks(params: &Value) -> Result<PromptBlocks, AcpError> {
    let invalid = || errors::invalid_params("Invalid or unsupported prompt content");
    let blocks = params
        .get("prompt")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    if blocks.is_empty() {
        return Err(invalid());
    }
    let mut content = Vec::with_capacity(blocks.len());
    let mut accepted = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = block
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                content.push(ContentBlock::text(text));
                accepted.push(json!({"type":"text","text":text}));
            }
            Some("image") => {
                let mime = block
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                let data = block
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                content.push(ContentBlock::image_base64(mime, data));
                accepted.push(json!({"type":"image","mimeType":mime,"data":data}));
            }
            Some("resource_link") => {
                let uri = block
                    .get("uri")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                // A link is a reference, not an instruction to fetch it.
                let text = format!("{name}: {uri}");
                accepted.push(json!({"type":"text","text":text}));
                content.push(ContentBlock::text(text));
            }
            _ => return Err(invalid()),
        }
    }
    Ok(PromptBlocks {
        content,
        echo: Value::Array(accepted),
    })
}

#[cfg(test)]
#[path = "params_test.rs"]
mod tests;
