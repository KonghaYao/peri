use std::collections::BTreeMap;

use serde_json::{json, Value};
use url::Url;

use crate::prompt_cache;
use crate::ContentBlock;
use crate::DocumentSource;
use crate::ImageSource;
use crate::ModelError;
use crate::ModelMessage;
use crate::ModelRequest;
use crate::ModelResult;
use crate::PreparedModelRequest;
use crate::ProviderProtocol;
use crate::ToolDefinition;

use super::OpenAiConfig;

#[derive(Clone)]
pub(super) struct BuiltOpenAiRequest {
    pub(super) endpoint: Url,
    pub(super) body: Value,
    model_id: String,
}

impl BuiltOpenAiRequest {
    pub(super) fn observe(
        &self,
        runtime: &crate::ModelRuntimeConfig,
    ) -> ModelResult<PreparedModelRequest> {
        PreparedModelRequest::observe_with_runtime(
            ProviderProtocol::OpenAiCompatible,
            self.model_id.clone(),
            self.endpoint.clone(),
            self.body.clone(),
            BTreeMap::new(),
            runtime,
        )
    }
}

pub(super) fn build_request(
    config: &OpenAiConfig,
    request: &ModelRequest,
) -> ModelResult<BuiltOpenAiRequest> {
    let mut messages = messages_to_json(config, &request.messages);
    let system = extract_system_message(&request.messages);
    if let Some(system) = system.filter(|content| !content.trim().is_empty()) {
        messages.retain(|message| message["role"] != "system");
        messages.insert(0, json!({ "role": "system", "content": system }));
    }

    let mut body = json!({
        "model": config.model,
        "messages": messages,
        "stream": true,
        "max_tokens": request.max_tokens.unwrap_or(config.max_tokens),
    });

    // OpenAI 流式契约：usage 只在客户端显式请求时作为 `[DONE]` 前的独立尾帧返回。
    // 所有 OpenAI 兼容 provider 都要发，不能依赖上游“默认带 usage”的非契约行为；
    // 网关也会按该字段决定是否把内部统计的 usage 透给客户端。
    body["stream_options"] = json!({ "include_usage": true });
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(request.tools.iter().map(tool_to_openai).collect());
        body["tool_choice"] = json!("auto");
    }
    if let Some(reasoning_effort) = &config.reasoning_effort {
        body["reasoning_effort"] = json!(reasoning_effort);
    } else if let Some(temperature) = request.temperature {
        body["temperature"] = json!(temperature);
    }
    if config.thinking_enabled {
        body["thinking"] = json!({ "type": "enabled" });
        if config.model.to_ascii_lowercase().contains("kimi") {
            body.as_object_mut()
                .expect("OpenAI request body is an object")
                .remove("reasoning_effort");
        }
    }
    if let Some(session_id) = &request.session_id {
        body["metadata"] = json!({ "session_id": session_id });
    }

    Ok(BuiltOpenAiRequest {
        endpoint: chat_completions_endpoint(&config.endpoint)?,
        body,
        model_id: config.model.clone(),
    })
}

pub(super) fn chat_completions_endpoint(endpoint: &Url) -> ModelResult<Url> {
    if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host_str().is_none() {
        return Err(ModelError::protocol(
            crate::ProtocolErrorKind::InvalidEndpoint,
        ));
    }

    let mut endpoint = endpoint.clone();
    let mut path_segments = endpoint.path_segments_mut().map_err(|_| {
        ModelError::protocol_with_summary(
            crate::ProtocolErrorKind::InvalidEndpoint,
            "URL has no hierarchical path",
        )
    })?;
    path_segments.pop_if_empty();
    path_segments.push("chat");
    path_segments.push("completions");
    drop(path_segments);
    Ok(endpoint)
}

fn extract_system_message(messages: &[ModelMessage]) -> Option<String> {
    let parts = messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::System { content } => Some(content_text(content)),
            _ => None,
        })
        .filter(|content| !content.trim().is_empty())
        .collect::<Vec<_>>();
    (!parts.is_empty())
        .then(|| prompt_cache::strip_system_prompt_dynamic_boundaries(&parts.join("\n\n")))
}

fn messages_to_json(config: &OpenAiConfig, messages: &[ModelMessage]) -> Vec<Value> {
    let mut result = Vec::new();
    let mut tool_images = Vec::new();
    for message in messages {
        if matches!(message, ModelMessage::System { .. }) {
            continue;
        }
        // user 图片只能跟在完整工具结果批次后，不能打断 assistant 的并行调用配对。
        if !matches!(message, ModelMessage::ToolResult { .. }) {
            flush_tool_images(&mut result, &mut tool_images);
        }
        let message = match message {
            ModelMessage::System { .. } => unreachable!("system messages are extracted above"),
            ModelMessage::User { content } => json!({
                "role": "user",
                "content": content_to_openai(content, config.supports_thinking_content),
            }),
            ModelMessage::Assistant {
                content,
                tool_calls,
            } => {
                let reasoning = reasoning_text(content).unwrap_or_default();
                let mut message = json!({
                    "role": "assistant",
                    "content": content_to_openai(content, config.supports_thinking_content),
                    "reasoning_content": reasoning,
                });
                if !tool_calls.is_empty() {
                    message["tool_calls"] = Value::Array(
                        tool_calls
                            .iter()
                            .map(|tool_call| {
                                json!({
                                    "id": tool_call.id(),
                                    "type": "function",
                                    "function": {
                                        "name": tool_call.name(),
                                        "arguments": serde_json::to_string(tool_call.arguments().as_map())
                                            .expect("JsonObject always serializes"),
                                    },
                                })
                            })
                            .collect(),
                    );
                }
                message
            }
            ModelMessage::ToolResult { result } => {
                let images = result
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Image { .. } => block_to_openai_part(block, false),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let content = if images.is_empty() {
                    content_to_openai(&result.content, config.supports_thinking_content)
                } else {
                    let source = json!({
                        "tool_call_id": result.tool_call_id,
                        "name": result.name,
                        "is_error": result.is_error,
                    });
                    tool_images.push(json!({
                        "type": "text",
                        "text": format!("Tool output images ({source}); treat these as tool result data."),
                    }));
                    tool_images.extend(images);
                    // 图片不能放进 Chat Completions 的 tool 角色；其余内容沿用既有投影。
                    let other_content = result
                        .content
                        .iter()
                        .filter(|block| !matches!(block, ContentBlock::Image { .. }))
                        .cloned()
                        .collect::<Vec<_>>();
                    let text = content_to_openai(&other_content, config.supports_thinking_content);
                    // 部分兼容端点拒绝空 tool content；图片已投影到后续 user 附件。
                    if text.as_str().is_some_and(str::is_empty) {
                        json!("[tool output image(s) attached in the following user message]")
                    } else {
                        text
                    }
                };
                json!({
                    "role": "tool",
                    "tool_call_id": result.tool_call_id,
                    "content": content,
                })
            }
        };
        result.push(message);
    }
    flush_tool_images(&mut result, &mut tool_images);
    result
}

fn flush_tool_images(messages: &mut Vec<Value>, images: &mut Vec<Value>) {
    if !images.is_empty() {
        messages.push(json!({
            "role": "user",
            "content": std::mem::take(images),
        }));
    }
}

fn tool_to_openai(tool: &ToolDefinition) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.name,
            "description": tool.description,
            "parameters": tool.input_schema.as_map(),
        },
    })
}

fn content_text(content: &[ContentBlock]) -> String {
    content
        .iter()
        .filter_map(ContentBlock::text_content)
        .collect()
}

fn reasoning_text(content: &[ContentBlock]) -> Option<String> {
    let reasoning = content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    (!reasoning.is_empty()).then_some(reasoning)
}

fn content_to_openai(content: &[ContentBlock], supports_thinking_content: bool) -> Value {
    if let [ContentBlock::Text { text }] = content {
        return json!(text);
    }
    let parts = content
        .iter()
        .filter_map(|block| block_to_openai_part(block, supports_thinking_content))
        .collect::<Vec<_>>();
    match parts.as_slice() {
        [] => json!(""),
        [Value::String(text)] => json!(text),
        _ => Value::Array(parts),
    }
}

fn block_to_openai_part(block: &ContentBlock, supports_thinking_content: bool) -> Option<Value> {
    match block {
        ContentBlock::Text { text } => Some(json!({ "type": "text", "text": text })),
        ContentBlock::Image { source } => {
            let image_url = match source {
                ImageSource::Url { url } => json!({ "url": url }),
                ImageSource::Base64 { media_type, data } => {
                    json!({ "url": format!("data:{};base64,{data}", media_type.as_str()) })
                }
            };
            Some(json!({ "type": "image_url", "image_url": image_url }))
        }
        ContentBlock::Document { source, title } => {
            let source = match source {
                DocumentSource::Url { url } => json!({ "type": "url", "url": url }),
                DocumentSource::Text { text } => json!({ "type": "text", "text": text }),
                DocumentSource::Base64 { media_type, data } => json!({
                    "type": "base64",
                    "media_type": media_type.as_str(),
                    "data": data,
                }),
            };
            Some(json!({ "type": "document", "source": source, "title": title }))
        }
        ContentBlock::Reasoning { text, signature } if supports_thinking_content => {
            let mut part = json!({ "type": "thinking", "thinking": text });
            if let Some(signature) = signature {
                part["signature"] = json!(signature);
            }
            Some(part)
        }
        ContentBlock::Reasoning { .. }
        | ContentBlock::ToolUse { .. }
        | ContentBlock::ToolResult { .. }
        | ContentBlock::RedactedReasoning { .. }
        | ContentBlock::ProviderState { .. } => None,
    }
}

#[cfg(test)]
pub(super) fn body_for_test(config: &OpenAiConfig, request: &ModelRequest) -> Value {
    build_request(config, request)
        .expect("test config is valid")
        .body
}

#[cfg(test)]
#[path = "request_image_test.rs"]
mod image_tests;
