use super::metadata;
use super::EventView;
use super::LangfuseError;
use super::OtlpSink;
use super::SpanStatus;
use crate::types::TraceBody;

/// trace-create → OTLP span；属性书写顺序即输出字节顺序。
pub(super) fn trace_create(
    body: &TraceBody,
    timestamp: &str,
    view: &EventView<'_>,
    sink: &mut OtlpSink<'_>,
) -> Result<(), LangfuseError> {
    // 显式登记的轮次在结束时入队，信封时间为结束时间。独立 TraceCreate 保持时点语义。
    let turn = view.trace.is_some();
    let span = super::build_span(
        body.id.as_deref(),
        body.id.as_deref(),
        None,
        body.timestamp.as_deref(),
        turn.then_some(timestamp),
        timestamp,
    )?;
    sink.begin_span(
        &super::span_head(&span),
        body.name.as_deref().unwrap_or("trace"),
    )?;
    if let Some(session_id) = body.session_id.as_deref() {
        sink.attr_str("langfuse.session.id", session_id)?;
    }
    if let Some(user_id) = body.user_id.as_deref() {
        sink.attr_str("langfuse.user.id", user_id)?;
    }
    if let Some(release) = body.release.as_deref() {
        sink.attr_str("langfuse.release", release)?;
    }
    if let Some(version) = body.version.as_deref() {
        sink.attr_str("langfuse.version", version)?;
    }
    if let Some(environment) = body.environment.as_deref() {
        sink.attr_str("langfuse.environment", environment)?;
    }
    if let Some(tags) = body.tags.as_ref() {
        sink.attr_strings("langfuse.trace.tags", tags)?;
    }
    if let Some(input) = super::frozen_input(body.input.as_ref(), view.input) {
        sink.attr_frozen("langfuse.trace.input", input)?;
    }
    if let Some(output) = super::frozen_input(body.output.as_ref(), view.output) {
        sink.attr_frozen("langfuse.trace.output", output)?;
    }
    if turn {
        // v4 从根 observation 读取 I/O；同时保留已有 trace 字段供兼容接收端读取。
        if let Some(input) = super::frozen_input(body.input.as_ref(), view.input) {
            sink.attr_frozen("langfuse.observation.input", input)?;
        }
        if let Some(output) = super::frozen_input(body.output.as_ref(), view.output) {
            sink.attr_frozen("langfuse.observation.output", output)?;
        }
    }
    if let Some(name) = body.name.as_deref() {
        sink.attr_str("langfuse.trace.name", name)?;
    }
    if let Some(metadata) = body.metadata.as_ref() {
        metadata::append_metadata_attrs(sink, "langfuse.trace.metadata", metadata)?;
    }
    sink.end_span(SpanStatus::Default)
}
