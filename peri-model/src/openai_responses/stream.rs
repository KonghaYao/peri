use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;

use serde_json::Value;

use crate::runtime::stream::SseDecoderFactory;
use crate::runtime::stream::SseDecoders;
use crate::transport::SseEvent;
use crate::ModelError;
use crate::ModelMessage;
use crate::ModelResponse;
use crate::ModelResult;
use crate::ModelStreamEvent;
use crate::ProtocolErrorKind;
use crate::StopReason;

use super::replay::ReplayBinding;
use super::request;
use super::response;
use super::stream_item::StreamItem;

pub(super) fn decoders(
    binding: ReplayBinding,
    tools: BTreeSet<String>,
    emit_raw_reasoning: bool,
) -> SseDecoderFactory {
    Arc::new(move || {
        let state = Arc::new(Mutex::new(ResponsesStream {
            binding: binding.clone(),
            tools: tools.clone(),
            emit_raw_reasoning,
            items: BTreeMap::new(),
            response_id: None,
            completed: false,
        }));
        let decode_state = Arc::clone(&state);
        let decode = Arc::new(move |event: SseEvent, request_id: Option<String>| {
            decode_state
                .lock()
                .map_err(|_| request::invalid("Responses stream state lock poisoned"))?
                .decode(event, request_id)
        });
        let complete = Arc::new(move || {
            let state = state
                .lock()
                .map_err(|_| request::invalid("Responses stream state lock poisoned"))?;
            if state.completed {
                Ok(Vec::new())
            } else {
                Err(ModelError::protocol_with_summary(
                    ProtocolErrorKind::StreamEndedWithoutCompleted,
                    "Responses stream ended without response.completed",
                ))
            }
        });
        let decoders: SseDecoders = (decode, complete);
        decoders
    })
}

struct ResponsesStream {
    binding: ReplayBinding,
    tools: BTreeSet<String>,
    emit_raw_reasoning: bool,
    items: BTreeMap<usize, StreamItem>,
    response_id: Option<String>,
    completed: bool,
}

impl ResponsesStream {
    fn decode(
        &mut self,
        event: SseEvent,
        request_id: Option<String>,
    ) -> ModelResult<Vec<ModelStreamEvent>> {
        let value: Value = serde_json::from_str(&event.data).map_err(|error| {
            request::invalid("Malformed Responses SSE JSON")
                .with_error(&error)
                .with_body(&event.data)
        })?;
        let kind = response::required_string(&value, "type")?;
        if event
            .event
            .as_deref()
            .is_some_and(|name| !name.is_empty() && name != kind && name != "message")
        {
            return Err(request::invalid(
                "Responses SSE event and JSON type disagree",
            ));
        }
        if self.completed {
            return Err(request::invalid(
                "Responses event arrived after response.completed",
            ));
        }
        match kind {
            "response.created" | "response.in_progress" => {
                self.set_response_id(&value["response"])?;
                Ok(Vec::new())
            }
            "response.metadata" | "codex.response.metadata" => {
                if !value["response"].is_null() {
                    self.set_response_id(&value["response"])?;
                }
                Ok(Vec::new())
            }
            "response.output_item.added" => {
                self.add_item(index(&value, "output_index")?, &value["item"])
            }
            "response.output_item.done" => {
                let item_id = value["item"]
                    .get("id")
                    .map(|_| response::required_string(&value["item"], "id"))
                    .transpose()?;
                let index = match value.get("output_index") {
                    Some(_) => index(&value, "output_index")?,
                    None => self
                        .items
                        .iter()
                        .find(|(_, item)| item_id.is_some() && item.id() == item_id)
                        .map(|(&index, _)| index)
                        .unwrap_or_else(|| {
                            self.items.keys().next_back().map_or(0, |index| index + 1)
                        }),
                };
                let mut events = if self.items.contains_key(&index) {
                    Vec::new()
                } else {
                    self.add_item(index, &value["item"])?
                };
                events.extend(
                    self.items
                        .get_mut(&index)
                        .expect("item checked")
                        .finish(&value["item"])?,
                );
                Ok(events)
            }
            "response.output_text.delta"
            | "response.refusal.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta" => {
                let (part_kind, index_field) = match kind {
                    "response.output_text.delta" => ("output_text", "content_index"),
                    "response.refusal.delta" => ("refusal", "content_index"),
                    "response.reasoning_summary_text.delta" => ("summary_text", "summary_index"),
                    _ => ("reasoning_text", "content_index"),
                };
                let part_index = index(&value, index_field)?;
                self.item(&value)?.part_delta(
                    part_index,
                    part_kind,
                    response::required_string_allow_empty(&value, "delta")?,
                )
            }
            "response.output_text.done"
            | "response.refusal.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done" => {
                let (part_kind, index_field) = match kind {
                    "response.output_text.done" => ("output_text", "content_index"),
                    "response.refusal.done" => ("refusal", "content_index"),
                    "response.reasoning_summary_text.done" => ("summary_text", "summary_index"),
                    _ => ("reasoning_text", "content_index"),
                };
                let part_index = index(&value, index_field)?;
                let field = if part_kind == "refusal" {
                    "refusal"
                } else {
                    "text"
                };
                self.item(&value)?.part_done(
                    part_index,
                    part_kind,
                    response::required_string_allow_empty(&value, field)?,
                )
            }
            "response.function_call_arguments.delta" => self
                .item(&value)?
                .arguments_delta(response::required_string_allow_empty(&value, "delta")?),
            "response.function_call_arguments.done" => self
                .item(&value)?
                .arguments_done(response::required_string_allow_empty(&value, "arguments")?),
            "response.content_part.added"
            | "response.content_part.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done" => {
                // The item snapshot is authoritative; identity is still checked
                // on every lifecycle event so cross-item data cannot be mixed.
                self.item(&value)?;
                Ok(Vec::new())
            }
            "response.completed" => self.finish(&value["response"], request_id),
            "response.incomplete"
                if value["response"]["incomplete_details"]["reason"] == "max_output_tokens" =>
            {
                self.truncate(&value["response"], request_id)
            }
            "response.failed" | "response.incomplete" | "error" => Err(request::invalid(&format!(
                "OpenAI Responses terminal event: {kind}"
            ))
            .with_body(event.data)),
            // Output annotations do not change the normalized text. Their full
            // content remains in the completed native item for exact replay.
            "response.output_text.annotation.added" => {
                self.item(&value)?;
                Ok(Vec::new())
            }
            _ if value.get("item").is_some()
                || value.get("output_index").is_some()
                || kind.contains("tool")
                || kind.contains("call")
                || kind.starts_with("response.output_")
                || kind.starts_with("response.function_call_")
                || kind.starts_with("response.reasoning_")
                || kind.starts_with("response.custom_tool_") =>
            {
                Err(request::invalid(&format!(
                    "Unsupported Responses SSE output event: {kind}"
                )))
            }
            _ => Ok(Vec::new()),
        }
    }

    fn set_response_id(&mut self, response: &Value) -> ModelResult<()> {
        let id = response::required_string(response, "id")?;
        if self
            .response_id
            .as_deref()
            .is_some_and(|previous| previous != id)
        {
            return Err(request::invalid("Responses stream changed response ID"));
        }
        self.response_id = Some(id.to_owned());
        Ok(())
    }

    fn add_item(&mut self, index: usize, value: &Value) -> ModelResult<Vec<ModelStreamEvent>> {
        if index >= 100_000 {
            return Err(request::invalid(
                "Responses output_index exceeds the supported bound",
            ));
        }
        if self.items.contains_key(&index) {
            return Err(request::invalid("Responses output_index was added twice"));
        }
        let id = value
            .get("id")
            .map(|_| response::required_string(value, "id"))
            .transpose()?;
        if id.is_some() && self.items.values().any(|item| item.id() == id) {
            return Err(request::invalid(
                "Responses item ID belongs to two output indices",
            ));
        }
        let (item, events) = StreamItem::try_new(
            index,
            value,
            self.binding.profile,
            &self.tools,
            self.emit_raw_reasoning,
        )?;
        self.items.insert(index, item);
        Ok(events)
    }

    fn item(&mut self, event: &Value) -> ModelResult<&mut StreamItem> {
        let index = index(event, "output_index")?;
        let item = self
            .items
            .get_mut(&index)
            .ok_or_else(|| request::invalid("Responses delta has no matching output item"))?;
        item.check_id(event)?;
        Ok(item)
    }

    fn truncate(
        &mut self,
        response: &Value,
        request_id: Option<String>,
    ) -> ModelResult<Vec<ModelStreamEvent>> {
        if response
            .get("status")
            .is_some_and(|status| status.as_str() != Some("incomplete"))
        {
            return Err(request::invalid(
                "response.incomplete carried a non-incomplete status",
            ));
        }
        self.set_response_id(response)?;
        let usage = response
            .get("usage")
            .filter(|usage| !usage.is_null())
            .map(response::parse_usage)
            .transpose()?;
        let output = response
            .get("output")
            .map(|_| response::required_array(response, "output"))
            .transpose()?;
        let compacted = output.is_none()
            || self
                .items
                .keys()
                .any(|index| *index >= output.map_or(0, Vec::len));
        let mut supplied = BTreeSet::new();
        let mut events = Vec::new();
        {
            let indexed_output = output.into_iter().flatten().enumerate();
            for (position, value) in indexed_output {
                let index = if compacted {
                    let id = response::required_string(value, "id")?;
                    self.items
                        .iter()
                        .find(|(_, item)| item.id() == Some(id))
                        .map(|(&index, _)| index)
                        .ok_or_else(|| {
                            request::invalid(
                                "response.incomplete mixed omitted and untracked output items",
                            )
                        })?
                } else {
                    position
                };
                if !supplied.insert(index) {
                    return Err(request::invalid(
                        "response.incomplete repeated an output item",
                    ));
                }
                if !self.items.contains_key(&index) {
                    events.extend(self.add_item(index, value)?);
                }
                events.extend(
                    self.items
                        .get_mut(&index)
                        .expect("item inserted")
                        .truncate(value)?,
                );
            }
        }
        // 丢弃半截工具不能掩盖重复调用身份，否则提前工具事件会配到另一调用。
        let mut call_ids = BTreeSet::new();
        {
            let matching_items = self.items.values().filter_map(StreamItem::call_id);
            for call_id in matching_items {
                if !call_ids.insert(call_id) {
                    return Err(request::invalid(
                        "Responses output contains duplicate call_id values",
                    ));
                }
            }
        }
        let items = self
            .items
            .values()
            .map(StreamItem::truncated_snapshot)
            .collect::<ModelResult<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        let (mut content, calls) =
            response::project_items(&items, self.binding.profile, Some(&self.tools))?;
        if !items.is_empty() {
            content.push(super::replay::state_block(&self.binding, &items));
        }
        let reason = if calls.is_empty() {
            StopReason::MaxTokens
        } else {
            StopReason::ToolUse
        };
        let result = ModelResponse::try_new(
            ModelMessage::assistant(content, calls),
            reason,
            usage,
            request_id.or_else(|| self.response_id.clone()),
        )?;
        if let Some(usage) = result.usage() {
            events.push(ModelStreamEvent::Usage(usage.clone()));
        }
        self.completed = true;
        events.push(ModelStreamEvent::Completed(result));
        Ok(events)
    }

    fn finish(
        &mut self,
        response: &Value,
        request_id: Option<String>,
    ) -> ModelResult<Vec<ModelStreamEvent>> {
        self.set_response_id(response)?;
        let output = response
            .get("output")
            .map(|_| response::required_array(response, "output"))
            .transpose()?;
        let missing_output = output.is_none();
        let empty = Vec::new();
        let output = output.unwrap_or(&empty);
        let compacted = missing_output || self.items.keys().any(|index| *index >= output.len());
        let mut recovered = None;
        if compacted {
            let mut items = Vec::with_capacity(self.items.len());
            let mut supplied = BTreeSet::new();
            for value in output {
                let id = response::required_string(value, "id")?;
                let Some((&index, _)) = self.items.iter().find(|(_, item)| item.id() == Some(id))
                else {
                    return Err(request::invalid(
                        "response.completed mixed omitted and untracked output items",
                    ));
                };
                if !supplied.insert(index) {
                    return Err(request::invalid(
                        "response.completed repeated an output item",
                    ));
                }
            }
            for (&index, item) in &self.items {
                let value = if supplied.contains(&index) {
                    output
                        .iter()
                        .find(|value| value["id"].as_str() == item.id())
                        .expect("matched item")
                } else {
                    item.finished_snapshot().ok_or_else(|| {
                        request::invalid("response.completed omitted an unfinished output item")
                    })?
                };
                items.push(value.clone());
            }
            let mut snapshot = response.clone();
            snapshot
                .as_object_mut()
                .ok_or_else(|| request::invalid("response.completed response must be an object"))?
                .insert("output".to_owned(), Value::Array(items));
            recovered = Some(snapshot);
        }
        let response = recovered.as_ref().unwrap_or(response);
        let result = response::complete(
            response,
            &self.binding,
            &self.tools,
            request_id.or_else(|| self.response_id.clone()),
        )?;
        let output = response::required_array(response, "output")?;
        let mut events = Vec::new();
        let indices: Vec<usize> = if compacted {
            self.items.keys().copied().collect()
        } else {
            (0..output.len()).collect()
        };
        {
            let paired_indices = indices.into_iter().zip(output);
            for (index, value) in paired_indices {
                if !self.items.contains_key(&index) {
                    events.extend(self.add_item(index, value)?);
                }
                events.extend(
                    self.items
                        .get_mut(&index)
                        .expect("item inserted")
                        .finish(value)?,
                );
            }
        }
        if let Some(usage) = result.usage() {
            events.push(ModelStreamEvent::Usage(usage.clone()));
        }
        self.completed = true;
        events.push(ModelStreamEvent::Completed(result));
        Ok(events)
    }
}

fn index(value: &Value, field: &str) -> ModelResult<usize> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .filter(|index| *index < 100_000)
        .ok_or_else(|| {
            request::invalid(&format!(
                "Responses field {field} must be a bounded nonnegative index"
            ))
        })
}
