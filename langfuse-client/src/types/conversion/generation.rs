use super::CommonAttrs;
use super::EventView;
use super::LangfuseError;
use super::OtlpSink;
use crate::stable_json::StableMap;
use crate::types::{GenerationBody, IngestionUsage, UsageDetails};
use std::collections::HashMap;

/// generation-create → OTLP span；attribute 顺序即输出字节顺序。
///
/// `model_parameters`/`usage`/`cost_details` 边序列化边转义嵌入 `stringValue`：
/// 不再先 `to_string` 造整串；map 经 [`StableMap`] 按字典序输出，不随 `HashMap` 随机迭代序漂移。
pub(super) fn generation_create(
    body: &GenerationBody,
    timestamp: &str,
    view: &EventView<'_>,
    sink: &mut OtlpSink<'_>,
) -> Result<(), LangfuseError> {
    let span = super::build_span(
        body.trace_id.as_deref(),
        body.id.as_deref(),
        body.parent_observation_id.as_deref(),
        body.start_time.as_deref(),
        body.end_time.as_deref(),
        timestamp,
    )?;
    sink.begin_span(
        &super::span_head(&span),
        body.name.as_deref().unwrap_or("generation"),
    )?;
    sink.attr_str("langfuse.observation.type", "generation")?;
    super::append_common_obs_attrs(
        sink,
        view,
        CommonAttrs {
            input: body.input.as_ref(),
            output: body.output.as_ref(),
            metadata: body.metadata.as_ref(),
            version: body.version.as_ref(),
            environment: body.environment.as_ref(),
        },
    )?;
    append_model_attrs(
        sink,
        body.model.as_deref(),
        body.model_parameters.as_ref(),
        body.usage.as_ref(),
        body.usage_details.as_ref(),
    )?;
    if let Some(cost_details) = body.cost_details.as_ref() {
        sink.attr_json(
            "langfuse.observation.cost_details",
            &StableMap(cost_details),
        )?;
    }
    if let Some(prompt_name) = body.prompt_name.as_deref() {
        sink.attr_str("langfuse.observation.prompt.name", prompt_name)?;
    }
    if let Some(version) = body.prompt_version {
        sink.attr_int("langfuse.observation.prompt.version", i64::from(version))?;
    }
    append_completion_start(sink, body.completion_start_time.as_deref())?;
    if let Some(session_id) = body.session_id.as_deref() {
        sink.attr_str("langfuse.session.id", session_id)?;
    }
    super::end_observation(sink, body.level.as_ref(), body.status_message.as_deref())
}

/// 两种 Generation 入口必须使用同一用量和参数映射。
pub(super) fn append_model_attrs(
    sink: &mut OtlpSink<'_>,
    model: Option<&str>,
    parameters: Option<&HashMap<String, serde_json::Value>>,
    legacy: Option<&IngestionUsage>,
    details: Option<&UsageDetails>,
) -> Result<(), LangfuseError> {
    if let Some(model) = model {
        sink.attr_str("langfuse.observation.model.name", model)?;
    }
    if let Some(params) = parameters {
        sink.attr_json("langfuse.observation.model.parameters", &StableMap(params))?;
    }
    if let Some(usage_details) = details {
        // 两处属性使用同一份明细，避免 legacy input 再次计入缓存。
        sink.attr_json(
            "langfuse.observation.usage_details",
            &StableMap(usage_details),
        )?;
        let mut keys: Vec<&String> = usage_details.keys().collect();
        keys.sort_unstable();
        for key in keys {
            if let Some(value) = usage_details.get(key) {
                sink.attr_int(&format!("gen_ai.usage.{key}"), *value)?;
            }
        }
    } else if let Some(usage) = legacy {
        sink.attr_json("langfuse.observation.usage_details", &StableMap(usage))?;
    }
    Ok(())
}

pub(super) fn append_completion_start(
    sink: &mut OtlpSink<'_>,
    completion_start_time: Option<&str>,
) -> Result<(), LangfuseError> {
    if let Some(completion_start) = completion_start_time {
        sink.attr_str(
            "langfuse.observation.completion_start_time",
            completion_start,
        )?;
    }
    Ok(())
}
