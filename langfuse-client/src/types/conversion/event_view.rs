use super::generation;
use super::metadata;
use super::observation;
use super::trace;
use super::FrozenInput;
use super::IngestionEvent;
use super::InputSource;
use super::LangfuseError;
use super::ObservationLevel;
use super::OtlpSink;
use super::SpanHead;
use super::SpanStatus;
use super::TelemetryEvent;
use super::Value;
use crate::types::otlp::OtelSpan;
#[cfg(test)]
use crate::types::otlp::OtelTraceExportRequest;
/// 一条事件的映射输入：事件原文加上已冻结的 input/output 来源。
pub(crate) struct EventView<'event> {
    pub(crate) event: &'event IngestionEvent,
    pub(super) trace: Option<&'event crate::snapshot::TraceAttributes>,
    pub(crate) input: Option<&'event InputSource>,
    pub(crate) output: Option<&'event InputSource>,
}

impl<'event> EventView<'event> {
    /// 借用遥测事件的事件原文与冻结来源（不克隆正文）。
    pub(crate) fn from_telemetry(event: &'event TelemetryEvent) -> Self {
        Self {
            event: &event.event,
            trace: event.trace.as_deref(),
            input: event.input.as_ref(),
            output: event.output.as_ref(),
        }
    }

    /// Langfuse 在每个批次独立解析 trace。根登记优先，未登记时沿用观测自带的 session。
    pub(super) fn append_trace_attrs(
        &self,
        sink: &mut OtlpSink<'_>,
        session_id: Option<&str>,
    ) -> Result<(), LangfuseError> {
        let session = self
            .trace
            .and_then(|trace| trace.session_id.as_deref())
            .or(session_id);
        if let Some(session) = session {
            sink.attr_str("langfuse.session.id", session)?;
        }
        if let Some(trace) = self.trace {
            if let Some(user) = trace.user_id.as_deref() {
                sink.attr_str("langfuse.user.id", user)?;
            }
            if let Some(name) = trace.name.as_deref() {
                sink.attr_str("langfuse.trace.name", name)?;
            }
            if let Some(tags) = trace.tags.as_ref() {
                sink.attr_strings("langfuse.trace.tags", tags)?;
            }
            if let Some(value) = trace.metadata.as_ref() {
                metadata::append_metadata_attrs(sink, "langfuse.trace.metadata", value)?;
            }
        }
        Ok(())
    }

    /// 只有事件原文、没有替代来源的视图（结构化回归物化使用，见 [`ingestion_events_to_otel`]）。
    #[cfg(test)]
    pub(crate) fn bare(event: &'event IngestionEvent) -> Self {
        Self {
            event,
            trace: None,
            input: None,
            output: None,
        }
    }
}

/// 校验后的身份与时间转成 sink 视图；`OtelSpan` 只在 `types` 内可见，sink 不再依赖它。
pub(crate) fn span_head(span: &OtelSpan) -> SpanHead<'_> {
    SpanHead {
        trace_id: span.trace_id.as_deref().unwrap_or_default(),
        span_id: span.span_id.as_deref().unwrap_or_default(),
        parent_span_id: span.parent_span_id.as_deref(),
        kind: span.kind.unwrap_or(1),
        start_time_unix_nano: span.start_time_unix_nano.as_deref().unwrap_or_default(),
        end_time_unix_nano: span.end_time_unix_nano.as_deref().unwrap_or_default(),
    }
}

/// 观测类事件的公共属性来源；书写顺序即输出字节顺序。
pub(crate) struct CommonAttrs<'event> {
    pub(crate) input: Option<&'event Value>,
    pub(crate) output: Option<&'event Value>,
    pub(crate) metadata: Option<&'event Value>,
    pub(crate) version: Option<&'event String>,
    pub(crate) environment: Option<&'event String>,
}

/// 把一条事件写成 OTLP span；SDK log 与会话记录不产生 span，Update/Score 使整批失败。
pub(crate) fn write_span(
    view: &EventView<'_>,
    sink: &mut OtlpSink<'_>,
) -> Result<(), LangfuseError> {
    let timestamp = view.event.event_timestamp();
    match view.event {
        IngestionEvent::TraceCreate { body, .. } => {
            trace::trace_create(body, timestamp, view, sink)
        }
        IngestionEvent::SpanCreate { body, .. } => {
            observation::span_create(body, timestamp, view, sink)
        }
        IngestionEvent::GenerationCreate { body, .. } => {
            generation::generation_create(body, timestamp, view, sink)
        }
        IngestionEvent::EventCreate { body, .. } => {
            observation::event_create(body, timestamp, view, sink)
        }
        IngestionEvent::ObservationCreate { body, .. } => {
            observation::observation_create(body, timestamp, view, sink)
        }
        IngestionEvent::SpanUpdate { .. }
        | IngestionEvent::GenerationUpdate { .. }
        | IngestionEvent::ObservationUpdate { .. } => Err(super::conversion_error(
            "update events require a complete create event",
        )),
        IngestionEvent::ScoreCreate { .. } => Err(super::conversion_error(
            "score events require the dedicated score API",
        )),
        IngestionEvent::SdkLog { .. }
        | IngestionEvent::SessionCreate { .. }
        | IngestionEvent::SessionUpdate { .. } => Ok(()),
    }
}

/// 结构化物化入口：驱动同一 emitter 再解析回 OTLP 结构，供既有回归断言使用；
/// 生产编码走 [`crate::encoding::write_otlp`]，本入口不构成第二条业务分支。
///
/// Create 事件导出完整 span；Update 与 Score 使整批失败而不是伪装成新 span；SdkLog 与
/// 会话记录不是 span，会被过滤掉。
#[cfg(test)]
pub(crate) fn ingestion_events_to_otel(
    events: &[IngestionEvent],
) -> Result<OtelTraceExportRequest, LangfuseError> {
    let mut body = Vec::new();
    super::write_views(events.iter().map(EventView::bare), &mut body)?;
    serde_json::from_slice(&body).map_err(LangfuseError::from)
}

/// input/output 来源选择：冻结来源优先，未冻结时退回 body 内联值（两者不会同时存在）。
pub(crate) fn frozen_input<'event>(
    body: Option<&'event Value>,
    source: Option<&'event InputSource>,
) -> Option<FrozenInput<'event>> {
    source
        .map(FrozenInput::Source)
        .or_else(|| body.map(FrozenInput::Value))
}

/// 公共观测属性：input、output、metadata（含逐字段展开）、version、environment。
pub(crate) fn append_common_obs_attrs(
    sink: &mut OtlpSink<'_>,
    view: &EventView<'_>,
    common: CommonAttrs<'_>,
) -> Result<(), LangfuseError> {
    if let Some(input) = frozen_input(common.input, view.input) {
        sink.attr_frozen("langfuse.observation.input", input)?;
    }
    if let Some(output) = frozen_input(common.output, view.output) {
        sink.attr_frozen("langfuse.observation.output", output)?;
    }
    if let Some(metadata) = common.metadata {
        metadata::append_metadata_attrs(sink, "langfuse.observation.metadata", metadata)?;
    }
    if let Some(version) = common.version {
        sink.attr_str("langfuse.version", version)?;
    }
    if let Some(environment) = common.environment {
        sink.attr_str("langfuse.environment", environment)?;
    }
    Ok(())
}

/// Langfuse 保留全部等级和消息；只有 ERROR 对应 OTLP 错误状态。
pub(crate) fn end_observation(
    sink: &mut OtlpSink<'_>,
    level: Option<&ObservationLevel>,
    status_message: Option<&str>,
) -> Result<(), LangfuseError> {
    let (name, status) = match level {
        Some(ObservationLevel::Debug) => ("DEBUG", SpanStatus::Default),
        Some(ObservationLevel::Warning) => ("WARNING", SpanStatus::Default),
        Some(ObservationLevel::Error) => (
            "ERROR",
            SpanStatus::Error {
                message: status_message,
            },
        ),
        Some(ObservationLevel::Default) | None => ("DEFAULT", SpanStatus::Default),
    };
    sink.attr_str("langfuse.observation.level", name)?;
    if let Some(message) = status_message {
        sink.attr_str("langfuse.observation.status_message", message)?;
    }
    sink.end_span(status)
}
