use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::{ModelResult, ModelStreamEvent};

use super::request;
use super::response;
use super::ResponsesProfile;

pub(super) struct StreamItem {
    identity: Value,
    pub index: usize,
    kind: String,
    emit_raw_reasoning: bool,
    parts: BTreeMap<(&'static str, usize), (String, String)>,
    arguments: String,
    done: Option<Value>,
}

impl StreamItem {
    pub(super) fn try_new(
        index: usize,
        item: &Value,
        profile: ResponsesProfile,
        tools: &BTreeSet<String>,
        emit_raw_reasoning: bool,
    ) -> ModelResult<(Self, Vec<ModelStreamEvent>)> {
        if item.get("id").is_some() {
            response::required_string(item, "id")?;
        }
        let kind = response::required_string(item, "type")?.to_owned();
        let mut events = Vec::new();
        match kind.as_str() {
            "message" => {
                if response::required_string(item, "role")? != "assistant" {
                    return Err(request::invalid("Output message has a non-assistant role"));
                }
            }
            "reasoning" => {}
            "function_call" => {
                let name = response::function_name(item, profile)?;
                if !tools.contains(name) {
                    return Err(request::invalid(
                        "Responses called a function that was not offered",
                    ));
                }
                events.push(ModelStreamEvent::ToolCallDelta {
                    index,
                    id: Some(response::required_string(item, "call_id")?.to_owned()),
                    name: Some(name.to_owned()),
                    arguments_delta: String::new(),
                });
            }
            _ => {
                return Err(request::invalid(
                    "Unsupported Responses output item; hosted/executable tools are not enabled",
                ));
            }
        }
        let mut state = Self {
            identity: item.clone(),
            index,
            kind,
            emit_raw_reasoning,
            parts: BTreeMap::new(),
            arguments: String::new(),
            done: None,
        };
        events.extend(state.reconcile(item, false)?);
        Ok((state, events))
    }

    pub(super) fn id(&self) -> Option<&str> {
        self.identity["id"].as_str()
    }

    pub(super) fn call_id(&self) -> Option<&str> {
        if self.kind == "function_call" {
            self.identity["call_id"].as_str()
        } else {
            None
        }
    }

    pub(super) fn finished_snapshot(&self) -> Option<&Value> {
        self.done.as_ref()
    }

    pub(super) fn truncate(&mut self, item: &Value) -> ModelResult<Vec<ModelStreamEvent>> {
        match item.get("status").filter(|status| !status.is_null()) {
            Some(status) if status == "completed" => self.finish(item),
            Some(status) if status != "in_progress" && status != "incomplete" => Err(
                request::invalid("Responses output item has an invalid status"),
            ),
            _ if self.done.is_some() => self.finish(item),
            _ => self.reconcile(item, true),
        }
    }

    pub(super) fn truncated_snapshot(&self) -> ModelResult<Option<Value>> {
        if let Some(done) = &self.done {
            match done.get("status").filter(|status| !status.is_null()) {
                None => return Ok(Some(done.clone())),
                Some(status) if status == "completed" => return Ok(Some(done.clone())),
                Some(status) if status == "in_progress" || status == "incomplete" => {}
                _ => {
                    return Err(request::invalid(
                        "Responses output item has an invalid status",
                    ))
                }
            }
        }
        if self.done.is_none()
            && self
                .identity
                .get("status")
                .filter(|status| !status.is_null())
                .is_some_and(|status| {
                    !matches!(
                        status.as_str(),
                        Some("completed" | "in_progress" | "incomplete")
                    )
                })
        {
            return Err(request::invalid(
                "Responses output item has an invalid status",
            ));
        }
        // 半截思考和函数调用没有安全回放依据；正文只保留已校验的纯内容，
        // 不伪造原生 item 的完成状态或携带其未完成身份。
        if self.kind != "message" || self.parts.values().all(|(_, text)| text.is_empty()) {
            return Ok(None);
        }
        let content: Vec<Value> = self
            .parts
            .values()
            .map(|(kind, text)| {
                if kind == "refusal" {
                    serde_json::json!({"type": kind, "refusal": text})
                } else {
                    serde_json::json!({"type": kind, "text": text})
                }
            })
            .collect();
        Ok(Some(serde_json::json!({
            "type": "message", "role": "assistant", "content": content
        })))
    }

    pub(super) fn check_id(&self, event: &Value) -> ModelResult<()> {
        if Some(response::required_string(event, "item_id")?) != self.id() {
            return Err(request::invalid(
                "Responses output_index and item_id disagree",
            ));
        }
        Ok(())
    }

    pub(super) fn part_delta(
        &mut self,
        index: usize,
        part_kind: &str,
        delta: &str,
    ) -> ModelResult<Vec<ModelStreamEvent>> {
        self.ensure_live()?;
        let valid = match self.kind.as_str() {
            "message" => matches!(part_kind, "output_text" | "refusal"),
            "reasoning" => matches!(part_kind, "summary_text" | "reasoning_text"),
            _ => false,
        };
        if !valid {
            return Err(request::invalid(
                "Responses delta kind does not match its output item",
            ));
        }
        let channel = part_channel(&self.kind, part_kind);
        let part = self
            .parts
            .entry((channel, index))
            .or_insert_with(|| (part_kind.to_owned(), String::new()));
        if part.0 != part_kind {
            return Err(request::invalid(
                "Responses content index changed its content kind",
            ));
        }
        part.1.push_str(delta);
        if part_kind == "reasoning_text" {
            if !self.emit_raw_reasoning || delta.is_empty() {
                return Ok(Vec::new());
            }
            return Ok(vec![ModelStreamEvent::RawReasoningDelta {
                output_index: self.index,
                item_id: self.id().map(str::to_owned),
                content_index: index,
                text: delta.to_owned(),
            }]);
        }
        Ok(self.text_event(delta))
    }

    pub(super) fn arguments_delta(&mut self, delta: &str) -> ModelResult<Vec<ModelStreamEvent>> {
        self.ensure_live()?;
        if self.kind != "function_call" {
            return Err(request::invalid(
                "Arguments delta belongs to a non-function item",
            ));
        }
        self.arguments.push_str(delta);
        Ok(self.arguments_event(delta))
    }

    pub(super) fn arguments_done(&mut self, arguments: &str) -> ModelResult<Vec<ModelStreamEvent>> {
        self.ensure_live()?;
        if self.kind != "function_call" {
            return Err(request::invalid(
                "Arguments completion belongs to a non-function item",
            ));
        }
        let suffix = arguments
            .strip_prefix(&self.arguments)
            .ok_or_else(|| {
                request::invalid("Function arguments snapshot disagrees with emitted deltas")
            })?
            .to_owned();
        self.arguments = arguments.to_owned();
        Ok(self.arguments_event(&suffix))
    }

    pub(super) fn part_done(
        &mut self,
        index: usize,
        kind: &str,
        text: &str,
    ) -> ModelResult<Vec<ModelStreamEvent>> {
        self.ensure_live()?;
        let emitted = self
            .parts
            .get(&(part_channel(&self.kind, kind), index))
            .map(|part| part.1.as_str())
            .unwrap_or("");
        let suffix = text
            .strip_prefix(emitted)
            .ok_or_else(|| request::invalid("Content snapshot disagrees with emitted deltas"))?
            .to_owned();
        self.part_delta(index, kind, &suffix)
    }

    pub(super) fn finish(&mut self, item: &Value) -> ModelResult<Vec<ModelStreamEvent>> {
        if let Some(done) = &self.done {
            if equivalent_finished_item(done, item) {
                return Ok(Vec::new());
            }
            return Err(request::invalid(
                "Completed Responses item changed after output_item.done",
            ));
        }
        let partial = matches!(item["status"].as_str(), Some("in_progress" | "incomplete"));
        let events = self.reconcile(item, partial)?;
        self.done = Some(item.clone());
        Ok(events)
    }

    fn reconcile(&mut self, item: &Value, partial: bool) -> ModelResult<Vec<ModelStreamEvent>> {
        for field in ["id", "type", "role", "call_id", "name", "namespace"] {
            // Optional fields may be omitted initially and serialized as null
            // later. Both represent the same absent namespace/identity field.
            let before = self.identity.get(field).filter(|value| !value.is_null());
            let after = item.get(field).filter(|value| !value.is_null());
            if before != after {
                return Err(request::invalid(
                    "Responses item changed identity during the stream",
                ));
            }
        }
        if self.kind == "function_call" {
            return self.arguments_done(response::required_string_allow_empty(item, "arguments")?);
        }
        let mut events = Vec::new();
        if self.kind == "message" {
            let parts = response::required_array(item, "content")?;
            self.reconcile_parts(parts, "content", None, &mut events)?;
        } else {
            // Discarded reasoning may omit a partial channel. Still check any
            // supplied parts and always reconcile both channels for completed items.
            for (parts, channel, kind) in [
                (
                    response::required_array(item, "summary")?.as_slice(),
                    "summary",
                    "summary_text",
                ),
                (
                    response::reasoning_content(item)?,
                    "content",
                    "reasoning_text",
                ),
            ] {
                if !partial || !parts.is_empty() {
                    self.reconcile_parts(parts, channel, Some(kind), &mut events)?;
                }
            }
        }
        Ok(events)
    }

    fn reconcile_parts(
        &mut self,
        parts: &[Value],
        channel: &'static str,
        expected_kind: Option<&str>,
        events: &mut Vec<ModelStreamEvent>,
    ) -> ModelResult<()> {
        if self
            .parts
            .keys()
            .any(|(part_channel, index)| *part_channel == channel && *index >= parts.len())
        {
            return Err(request::invalid(
                "Responses snapshot omitted previously emitted content",
            ));
        }
        for (index, part) in parts.iter().enumerate() {
            let (kind, text) = if let Some(expected) = expected_kind {
                (expected, response::reasoning_text(part, expected)?)
            } else {
                let kind = response::required_string(part, "type")?;
                let field = if kind == "refusal" { "refusal" } else { "text" };
                (kind, response::required_string_allow_empty(part, field)?)
            };
            events.extend(self.part_done(index, kind, text)?);
        }
        Ok(())
    }

    fn ensure_live(&self) -> ModelResult<()> {
        if self.done.is_some() {
            return Err(request::invalid(
                "Responses delta arrived after output_item.done",
            ));
        }
        Ok(())
    }

    fn text_event(&self, text: &str) -> Vec<ModelStreamEvent> {
        if text.is_empty() {
            return Vec::new();
        }
        vec![if self.kind == "reasoning" {
            ModelStreamEvent::ReasoningDelta {
                text: text.to_owned(),
            }
        } else {
            ModelStreamEvent::TextDelta {
                text: text.to_owned(),
            }
        }]
    }

    fn arguments_event(&self, delta: &str) -> Vec<ModelStreamEvent> {
        if delta.is_empty() {
            return Vec::new();
        }
        vec![ModelStreamEvent::ToolCallDelta {
            index: self.index,
            id: None,
            name: None,
            arguments_delta: delta.to_owned(),
        }]
    }
}

fn part_channel(kind: &str, part_kind: &str) -> &'static str {
    if kind == "reasoning" && part_kind == "summary_text" {
        "summary"
    } else {
        "content"
    }
}

fn equivalent_finished_item(before: &Value, after: &Value) -> bool {
    let normalize = |value: &Value| {
        let mut value = value.clone();
        if value.get("namespace").is_some_and(Value::is_null) {
            value
                .as_object_mut()
                .expect("validated object")
                .remove("namespace");
        }
        value
    };
    normalize(before) == normalize(after)
}
