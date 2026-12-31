use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;

use serde_json::Value;

use crate::runtime::stream::{checked_stop_reason, provider_stream_error, SseDecoderFactory};
use crate::transport::SseEvent;
use crate::ContentBlock;
use crate::JsonObject;
use crate::ModelError;
use crate::ModelMessage;
use crate::ModelResponse;
use crate::ModelResult;
use crate::ModelStreamEvent;
use crate::TokenUsage;
use crate::ToolCall;

use super::response;
use super::response::decode_usage;
use super::response::provider_protocol_error;

/// 畸形帧的解码诊断：保留 `Provider` 分类并附带有界摘要，
/// 使 fail-closed 的原因在错误出口可见，而不是被降级成空事件。
fn malformed_frame_error(summary: &str) -> ModelError {
    ModelError::protocol_with_summary(crate::ProtocolErrorKind::Provider, summary)
}

#[derive(Default)]
struct ToolCallAccumulator {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

impl ToolCallAccumulator {
    fn update_identity(&mut self, id: Option<&str>, name: Option<&str>) -> ModelResult<()> {
        let conflict = || {
            ModelError::protocol(crate::ProtocolErrorKind::ProviderTerminal)
                .with_message("OpenAI stream changed a tool call's identity at the same index")
        };
        if let Some(id) = id {
            match &self.id {
                Some(current) if current != id => return Err(conflict()),
                None => self.id = Some(id.to_owned()),
                _ => {}
            }
        }
        if let Some(name) = name {
            // 兼容先分片输出名称或重复已输出名称。已累积的参数不能转给另一个工具。
            match &mut self.name {
                None => self.name = Some(name.to_owned()),
                Some(current) if current.as_str() == name => {}
                Some(_) if !self.arguments.is_empty() => return Err(conflict()),
                Some(current) if name.starts_with(current.as_str()) => name.clone_into(current),
                Some(current) => current.push_str(name),
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct StreamState {
    text: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, ToolCallAccumulator>,
    usage: Option<TokenUsage>,
    request_id: Option<String>,
    choice_index: Option<u64>,
    finish_reason: Option<crate::StopReason>,
}

impl StreamState {
    fn admit_choice(&mut self, frame: &Value, choice: &Value) -> ModelResult<()> {
        let terminal = |message: &str| {
            ModelError::protocol(crate::ProtocolErrorKind::ProviderTerminal).with_message(message)
        };
        // Tool indices are local to one completion choice. Never combine a
        // call from one choice with arguments or a stop signal from another.
        if let Some(id) = frame["id"].as_str().filter(|id| !id.is_empty()) {
            if self.request_id.as_deref().is_some_and(|prior| prior != id) {
                return Err(terminal("OpenAI stream changed completion ID"));
            }
            self.request_id.get_or_insert_with(|| id.to_owned());
        }
        if let Some(index) = choice["index"].as_u64() {
            if self.choice_index.is_some_and(|prior| prior != index) {
                return Err(terminal("OpenAI stream changed choice index"));
            }
            self.choice_index = Some(index);
        }
        let reason = choice["finish_reason"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .map(|value| checked_stop_reason(response::stop_reason(Some(value))))
            .transpose()?;
        if let Some(prior) = &self.finish_reason {
            // Some providers repeat an empty choice alongside trailing usage.
            // No later frame can extend or replace the already finished output.
            let delta = &choice["delta"];
            if reason.as_ref().is_some_and(|reason| reason != prior)
                || ["content", "reasoning_content", "reasoning"]
                    .iter()
                    .any(|key| delta[*key].as_str().is_some_and(|text| !text.is_empty()))
                || delta["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| !calls.is_empty())
            {
                return Err(terminal("OpenAI stream changed output after finish_reason"));
            }
        } else {
            self.finish_reason = reason;
        }
        Ok(())
    }
}

pub(super) fn decoders() -> SseDecoderFactory {
    Arc::new(|| {
        let state = Arc::new(Mutex::new(StreamState::default()));
        let decoder = {
            let state = Arc::clone(&state);
            Arc::new(move |event, _header_request_id: Option<String>| decode_event(&state, event))
        };
        let completion_decoder = Arc::new(move || complete_stream(&state));
        (decoder, completion_decoder)
    })
}

fn decode_event(state: &Mutex<StreamState>, event: SseEvent) -> ModelResult<Vec<ModelStreamEvent>> {
    let body = event.data.clone();
    decode_event_inner(state, event).map_err(|error| error.with_body(body))
}

fn decode_event_inner(
    state: &Mutex<StreamState>,
    event: SseEvent,
) -> ModelResult<Vec<ModelStreamEvent>> {
    if event.data == "[DONE]" {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(&event.data)
        .map_err(|error| response::provider_protocol_error().with_error(&error))?;
    if let Some(error) = provider_stream_error(&value, event.event.as_deref()) {
        return Err(error);
    }
    let mut state = state
        .lock()
        .map_err(|error| response::provider_protocol_error().with_message(error.to_string()))?;
    let mut events = Vec::new();
    if let Some(usage) = value.get("usage").and_then(decode_usage) {
        state.usage = Some(usage.clone());
        events.push(ModelStreamEvent::Usage(usage));
    }

    let Some(choice) = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
    else {
        // 无 choices 的帧只有携带 usage 对象时才是合法 usage-only 尾帧（Qwen 等适配器）；
        // 其余帧是畸形帧，必须上报诊断而不是静默降级为空事件。
        if value.get("usage").is_some_and(Value::is_object) {
            return Ok(events);
        }
        return Err(malformed_frame_error("openai_stream_missing_choices"));
    };
    if !choice.is_object() {
        return Err(malformed_frame_error("openai_stream_choice_not_object"));
    }
    state.admit_choice(&value, choice)?;
    let delta = match choice.get("delta") {
        Some(delta) if !delta.is_object() && !delta.is_null() => {
            return Err(malformed_frame_error("openai_stream_delta_not_object"));
        }
        Some(delta) => delta,
        None => &Value::Null,
    };

    if let Some(reasoning) = delta
        .get("reasoning_content")
        .and_then(Value::as_str)
        .or_else(|| delta.get("reasoning").and_then(Value::as_str))
        .filter(|reasoning| !reasoning.is_empty())
    {
        state.reasoning.push_str(reasoning);
        events.push(ModelStreamEvent::ReasoningDelta {
            text: reasoning.to_owned(),
        });
    }
    if let Some(text) = delta
        .get("content")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        state.text.push_str(text);
        events.push(ModelStreamEvent::TextDelta {
            text: text.to_owned(),
        });
    }
    if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
        for tool_call in tool_calls {
            let index = tool_call
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .ok_or_else(provider_protocol_error)?;
            let accumulator = state.tool_calls.entry(index).or_default();
            let id = tool_call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned);
            let name = tool_call
                .get("function")
                .and_then(|function| function.get("name"))
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned);
            // `function` 缺失（首个分片只带 id/name）与 `arguments` 空串是合法 wire 形态；
            // 只有显式类型错误才上升为诊断，避免把缺参数误判成畸形帧。
            let function = tool_call.get("function");
            if function.is_some_and(|function| !function.is_object()) {
                return Err(malformed_frame_error("openai_stream_function_not_object"));
            }
            let arguments_delta = match function.and_then(|function| function.get("arguments")) {
                Some(Value::String(arguments)) => arguments.clone(),
                Some(arguments) if !arguments.is_null() => {
                    return Err(malformed_frame_error("openai_stream_arguments_not_string"));
                }
                _ => String::new(),
            };
            accumulator.update_identity(id.as_deref(), name.as_deref())?;
            accumulator.arguments.push_str(&arguments_delta);
            events.push(ModelStreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            });
        }
    }

    Ok(events)
}

fn complete_stream(state: &Mutex<StreamState>) -> ModelResult<Vec<ModelStreamEvent>> {
    let state = state
        .lock()
        .map_err(|error| response::provider_protocol_error().with_message(error.to_string()))?;
    // DONE 只代表传输结束；缺失 provider 结束原因时不能把部分响应当作 EndTurn。
    let finish_reason = state
        .finish_reason
        .clone()
        .ok_or_else(provider_protocol_error)?;
    Ok(vec![ModelStreamEvent::Completed(completed_response(
        &state,
        finish_reason,
    )?)])
}

fn completed_response(
    state: &StreamState,
    finish_reason: crate::StopReason,
) -> ModelResult<ModelResponse> {
    let tool_calls = state
        .tool_calls
        .values()
        .map(|tool_call| {
            let id = tool_call
                .id
                .as_deref()
                .ok_or_else(provider_protocol_error)?;
            let name = tool_call
                .name
                .as_deref()
                .ok_or_else(provider_protocol_error)?;
            let arguments: Value = serde_json::from_str(&tool_call.arguments).map_err(|error| {
                response::provider_protocol_error()
                    .with_error(&error)
                    .with_body(&tool_call.arguments)
            })?;
            let arguments = JsonObject::from_value(arguments)
                .map_err(|error| response::provider_protocol_error().with_error(&error))?;
            Ok(ToolCall::new(id, name, arguments))
        })
        .collect::<ModelResult<Vec<_>>>()?;
    let mut content = Vec::new();
    if !state.reasoning.is_empty() {
        content.push(ContentBlock::reasoning(&state.reasoning));
    }
    if !state.text.is_empty() {
        content.push(ContentBlock::text(&state.text));
    }
    ModelResponse::try_new(
        ModelMessage::assistant(content, tool_calls),
        finish_reason,
        state.usage.clone(),
        state.request_id.clone(),
    )
}
