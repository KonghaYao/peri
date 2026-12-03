//! trace 级自定义 metadata/tags 的上报回归：配置原样进入 `TraceBody`，再经 OTLP 属性上线。
//!
//! 覆盖两条 trace 组装路径：正常轮次（`on_turn_start`）与未采样错误轮次的合成 trace
//! （`emit_error_turn`）。合成 trace 已有内部字段，配置键不得静默覆盖它们。
//!
//! 另覆盖 Langfuse v4 的 upsert 要求：同一 trace 的每个 span 都携带同一份 trace 级属性
//! （`session.rs` 的 `try_add`/`try_add_prepared` 收口），空配置不写出空对象/空数组。

use std::collections::{BTreeMap, HashSet};

use langfuse_client::types::{SpanBody, TraceBody};
use langfuse_client::{IngestionEvent, TelemetryEvent};
use peri_acp_types::session::TurnTelemetryOutcome;
use serde_json::json;

use crate::langfuse::config::LangfuseConfig;
use crate::langfuse::fake_session::FakeLangfuseSession;
use crate::langfuse::tracer::production_observation_test::{
    capture_session, capture_session_with_config, CaptureServer,
};
use crate::langfuse::tracer::LangfuseTracer;

const AGENT_ID: &str = "agt_001";
const SESSION_NAME: &str = "发布前检查";

fn config_with_trace_attrs(rate: f64) -> LangfuseConfig {
    LangfuseConfig {
        trace_sampling: rate,
        metadata: BTreeMap::from([
            ("agent_id".to_string(), json!(AGENT_ID)),
            ("session_name".to_string(), json!(SESSION_NAME)),
        ]),
        tags: vec!["env:prod".to_string()],
        ..Default::default()
    }
}

fn trace_bodies(session: &FakeLangfuseSession) -> Vec<TraceBody> {
    session
        .events_snapshot()
        .into_iter()
        .filter_map(|event| match event {
            IngestionEvent::TraceCreate { body, .. } => Some(body),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn sampled_turn_writes_configured_metadata_and_tags_on_trace() {
    let session = FakeLangfuseSession::new("sess_meta");
    let mut tracer = LangfuseTracer::new(
        session.clone(),
        "sess_meta".to_string(),
        config_with_trace_attrs(1.0),
    );
    tracer.on_turn_start("hello");

    let traces = trace_bodies(&session);
    assert_eq!(traces.len(), 1, "采样轮次只创建一条 trace");
    assert_eq!(
        traces[0].metadata,
        Some(json!({"agent_id": AGENT_ID, "session_name": SESSION_NAME}))
    );
    assert_eq!(traces[0].tags, Some(vec!["env:prod".to_string()]));
}

#[tokio::test]
async fn empty_config_keeps_trace_metadata_and_tags_absent() {
    let session = FakeLangfuseSession::new("sess_default");
    let mut tracer = LangfuseTracer::new(
        session.clone(),
        "sess_default".to_string(),
        LangfuseConfig::default(),
    );
    tracer.on_turn_start("hello");

    let traces = trace_bodies(&session);
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].metadata, None, "未配置时不得上报空对象");
    assert_eq!(traces[0].tags, None, "未配置时不得上报空数组");
}

#[tokio::test]
async fn unsampled_error_turn_merges_configured_metadata_under_internal_fields() {
    let session = FakeLangfuseSession::new("sess_error");
    let mut config = config_with_trace_attrs(0.0);
    config
        .metadata
        .insert("synthetic_error".to_string(), json!("from-config"));
    config
        .metadata
        .insert("error_class".to_string(), json!("from-config"));
    config
        .metadata
        .insert("error_schema_version".to_string(), json!(99));
    let tracer = LangfuseTracer::new(session.clone(), "sess_error".to_string(), config);

    tracer.emit_error_turn(false, None, "internal_failure");

    let traces = trace_bodies(&session);
    assert_eq!(traces.len(), 1, "未采样错误轮次创建合成 trace");
    let metadata = traces[0]
        .metadata
        .as_ref()
        .expect("合成错误 trace 必须带 metadata");
    assert_eq!(metadata["synthetic_error"], json!(true));
    assert_eq!(metadata["error_class"], json!("internal_failure"));
    assert_eq!(metadata["error_schema_version"], json!(3));
    assert_eq!(metadata["agent_id"], json!(AGENT_ID));
    assert_eq!(metadata["session_name"], json!(SESSION_NAME));
    assert_eq!(traces[0].tags, Some(vec!["env:prod".to_string()]));
}

#[tokio::test]
async fn sampled_error_turn_keeps_single_trace_with_configured_metadata() {
    let session = FakeLangfuseSession::new("sess_error_sampled");
    let mut tracer = LangfuseTracer::new(
        session.clone(),
        "sess_error_sampled".to_string(),
        config_with_trace_attrs(1.0),
    );
    tracer.on_turn_start("hello");
    tracer.emit_error_turn(true, None, "internal_failure");

    let traces = trace_bodies(&session);
    assert_eq!(traces.len(), 1, "采样错误轮次复用 turn 开始时的 trace");
    let metadata = traces[0].metadata.as_ref().expect("配置 metadata 必须上报");
    assert_eq!(metadata["agent_id"], json!(AGENT_ID));
    assert!(
        metadata.get("synthetic_error").is_none(),
        "采样错误轮次不得伪造合成标记"
    );
    assert_eq!(traces[0].tags, Some(vec!["env:prod".to_string()]));
}

/// 真实部署链路：捕获端点 + 有界内存路径（无暂存），核对已上线的 OTLP 属性。
#[tokio::test]
async fn configured_trace_metadata_reaches_otlp_attributes() {
    let server = CaptureServer::start();
    // 生产装配把同一份 LangfuseConfig 交给 session 与 tracer（见 ACP host 的 hooks 构造）。
    let config = config_with_trace_attrs(1.0);
    let session = capture_session_with_config(&server, config.clone()).await;
    let mut tracer = LangfuseTracer::new(session, "session-observation".to_string(), config);

    tracer.on_turn_start("hello");
    tracer
        .on_turn_end(TurnTelemetryOutcome::Completed)
        .await
        .expect("turn 结束任务不得 panic");

    let trace_span = server
        .spans()
        .into_iter()
        .find(|span| span.name.starts_with("turn "))
        .expect("OTLP 必须包含 trace 根 span");
    for (key, expected) in [
        ("langfuse.trace.metadata.agent_id", AGENT_ID),
        ("langfuse.trace.metadata.session_name", SESSION_NAME),
        ("langfuse.trace.tags", "env:prod"),
    ] {
        assert_eq!(
            trace_span.attributes.get(key).map(String::as_str),
            Some(expected),
            "缺少 OTLP 属性 {key}"
        );
    }
}

/// Langfuse v4 的 trace upsert 以任一 span 为输入：整轮导出的每个 span（根与子 span）
/// 都必须携带同一份 trace 级 metadata/tags，后到的更新才不会覆盖自定义属性。
#[tokio::test]
async fn every_span_in_turn_carries_configured_trace_attrs() {
    let server = CaptureServer::start();
    let config = config_with_trace_attrs(1.0);
    let session = capture_session_with_config(&server, config.clone()).await;
    let mut tracer = LangfuseTracer::new(session, "session-observation".to_string(), config);

    tracer.on_turn_start("hello");
    tracer
        .on_turn_end(TurnTelemetryOutcome::Completed)
        .await
        .expect("turn 结束任务不得 panic");

    let spans = server.spans();
    let trace_ids: HashSet<&str> = spans.iter().map(|span| span.trace_id.as_str()).collect();
    assert_eq!(trace_ids.len(), 1, "整轮只应产生一个 trace");
    let turn_spans: Vec<_> = spans
        .iter()
        .filter(|span| trace_ids.contains(span.trace_id.as_str()))
        .collect();
    assert!(
        turn_spans.len() >= 2,
        "至少应包含 trace 根 span 与 agent-run 子 span，实际 {} 个",
        turn_spans.len()
    );
    assert!(
        turn_spans.iter().any(|span| span.name == "agent-run"),
        "agent-run 子 span 必须导出"
    );
    for span in turn_spans {
        for (key, expected) in [
            ("langfuse.trace.metadata.agent_id", AGENT_ID),
            ("langfuse.trace.metadata.session_name", SESSION_NAME),
            ("langfuse.trace.tags", "env:prod"),
        ] {
            assert_eq!(
                span.attributes.get(key).map(String::as_str),
                Some(expected),
                "span {} 缺少 OTLP 属性 {key}",
                span.name
            );
        }
        assert_eq!(
            span.attributes
                .get("langfuse.trace.metadata")
                .map(String::as_str),
            Some(r#"{"agent_id":"agt_001","session_name":"发布前检查"}"#),
            "span {} 缺少整份 trace metadata",
            span.name
        );
    }
}

/// 配置为空时任何 span 都不得写出空对象/空数组。
#[tokio::test]
async fn empty_config_leaves_every_span_without_trace_attrs() {
    let server = CaptureServer::start();
    let session = capture_session(&server).await;
    let mut tracer = LangfuseTracer::new(
        session,
        "session-observation".to_string(),
        LangfuseConfig {
            trace_sampling: 1.0,
            ..Default::default()
        },
    );

    tracer.on_turn_start("hello");
    tracer
        .on_turn_end(TurnTelemetryOutcome::Completed)
        .await
        .expect("turn 结束任务不得 panic");

    let spans = server.spans();
    assert!(spans.len() >= 2, "根 span 与子 span 都必须导出");
    for span in spans {
        assert!(
            !span.attributes.contains_key("langfuse.trace.tags"),
            "span {} 不应写出空 tags",
            span.name
        );
        assert!(
            !span
                .attributes
                .keys()
                .any(|key| key == "langfuse.trace.metadata"
                    || key.starts_with("langfuse.trace.metadata.")),
            "span {} 不应写出空 metadata",
            span.name
        );
    }
}

/// 已冻结事件走 `try_add_prepared` 收口点，同样必须在准入前复制 trace 级属性。
#[tokio::test]
async fn prepared_events_carry_configured_trace_attrs() {
    let server = CaptureServer::start();
    let config = config_with_trace_attrs(1.0);
    let session = capture_session_with_config(&server, config).await;
    let event = IngestionEvent::SpanCreate {
        id: "evt-prepared".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        body: SpanBody {
            id: Some("span-prepared".to_string()),
            trace_id: Some("0123456789abcdef0123456789abcdef".to_string()),
            name: Some("prepared-child".to_string()),
            start_time: Some("2026-01-01T00:00:00Z".to_string()),
            end_time: Some("2026-01-01T00:00:01Z".to_string()),
            ..Default::default()
        },
        metadata: None,
    };
    let prepared = TelemetryEvent::try_new(event, None, None, session.memory_budget())
        .expect("同一部署预算内的事件必须可准入");
    session
        .try_add_prepared(prepared)
        .expect("prepared 事件必须入队");
    session.flush().await.expect("flush 必须确认交付");

    let span = server
        .spans()
        .into_iter()
        .find(|span| span.name == "prepared-child")
        .expect("prepared 事件必须导出");
    for (key, expected) in [
        ("langfuse.trace.metadata.agent_id", AGENT_ID),
        ("langfuse.trace.metadata.session_name", SESSION_NAME),
        ("langfuse.trace.tags", "env:prod"),
    ] {
        assert_eq!(
            span.attributes.get(key).map(String::as_str),
            Some(expected),
            "prepared span 缺少 OTLP 属性 {key}"
        );
    }
}
