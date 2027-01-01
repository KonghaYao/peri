use super::CommonAttrs;
use super::EventView;
use super::LangfuseError;
use super::OtlpSink;
use crate::types::{EventBody, ObservationBody, SpanBody};

/// span-create → OTLP span；属性顺序：type、公共观测属性、session、观测等级与状态。
pub(super) fn span_create(
    body: &SpanBody,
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
        body.name.as_deref().unwrap_or("span"),
    )?;
    sink.attr_str("langfuse.observation.type", "span")?;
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
    view.append_trace_attrs(sink, body.session_id.as_deref())?;
    super::end_observation(sink, body.level.as_ref(), body.status_message.as_deref())
}

/// event-create → OTLP span；没有 end time，会话属性来自 trace 登记。
pub(super) fn event_create(
    body: &EventBody,
    timestamp: &str,
    view: &EventView<'_>,
    sink: &mut OtlpSink<'_>,
) -> Result<(), LangfuseError> {
    let span = super::build_span(
        body.trace_id.as_deref(),
        body.id.as_deref(),
        body.parent_observation_id.as_deref(),
        body.start_time.as_deref(),
        None,
        timestamp,
    )?;
    sink.begin_span(
        &super::span_head(&span),
        body.name.as_deref().unwrap_or("event"),
    )?;
    sink.attr_str("langfuse.observation.type", "event")?;
    // 某些接收端按 span 起始时刻逐字段归并。终态事件只写 trace 正文，
    // 不重复创建根 span，也不会把原文传播给其他子观测。
    let result = view.trace.is_some()
        && body.name.as_deref() == Some(EventBody::TRACE_RESULT)
        && view.input.is_none()
        && view.output.is_none();
    if result {
        for (key, value) in [
            ("langfuse.trace.input", body.input.as_ref()),
            ("langfuse.trace.output", body.output.as_ref()),
        ] {
            if let Some(value) = value {
                sink.attr_frozen(key, super::FrozenInput::Value(value))?;
            }
        }
    }
    super::append_common_obs_attrs(
        sink,
        view,
        CommonAttrs {
            input: if result { None } else { body.input.as_ref() },
            output: if result { None } else { body.output.as_ref() },
            metadata: body.metadata.as_ref(),
            version: body.version.as_ref(),
            environment: body.environment.as_ref(),
        },
    )?;
    view.append_trace_attrs(sink, None)?;
    super::end_observation(sink, body.level.as_ref(), body.status_message.as_deref())
}

/// observation-create → OTLP span；类型名来自 body 的小写枚举名，缺省名回退到该类型。
pub(super) fn observation_create(
    body: &ObservationBody,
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
    let obs_type = serde_json::to_value(&body.r#type)?;
    let obs_type = obs_type.as_str().unwrap_or("SPAN").to_ascii_lowercase();
    let name = body.name.as_deref().unwrap_or(&obs_type);
    sink.begin_span(&super::span_head(&span), name)?;
    sink.attr_str("langfuse.observation.type", &obs_type)?;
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
    super::generation::append_model_attrs(
        sink,
        body.model.as_deref(),
        body.model_parameters.as_ref(),
        body.usage.as_ref(),
        None,
    )?;
    super::generation::append_completion_start(sink, body.completion_start_time.as_deref())?;
    view.append_trace_attrs(sink, body.session_id.as_deref())?;
    super::end_observation(sink, body.level.as_ref(), body.status_message.as_deref())
}
