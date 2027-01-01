//! trace 级自定义 metadata/tags 的上报回归：配置原样进入 `TraceBody`，再经 OTLP 属性上线。
//!
//! 覆盖两条 trace 组装路径：正常轮次（`on_turn_start`）与未采样错误轮次的合成 trace
//! （`emit_error_turn`）。合成 trace 已有内部字段，配置键不得静默覆盖它们。

use std::collections::BTreeMap;
use std::sync::Arc;

use langfuse_client::types::TraceBody;
use langfuse_client::IngestionEvent;
use peri_acp_types::session::AttemptTelemetryOutcome;
use peri_config::observability::LangfuseCompression;
use serde_json::json;

use crate::langfuse::config::LangfuseConfig;
use crate::langfuse::fake_session::FakeLangfuseSession;
use crate::langfuse::session::LangfuseSession;
use crate::langfuse::session_like::LangfuseSessionLike;
use crate::langfuse::tracer::production_observation_test::CaptureServer;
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
    let session = LangfuseSession::new(
        LangfuseConfig {
            public_key: Some("pk-capture".into()),
            secret_key: Some("sk-capture".into()),
            host: server.url.clone(),
            trace_sampling: 1.0,
            // 未压缩 OTLP JSON 才能逐字段核对已上线的属性；暂存关闭时部署只用内存快照。
            compression: LangfuseCompression::None,
            spool_enabled: false,
            ..Default::default()
        },
        "sess_otlp".into(),
        None,
    )
    .await
    .expect("合法部署配置必须构造出真实 session");
    let session: Arc<dyn LangfuseSessionLike> = Arc::new(session);
    let mut config = config_with_trace_attrs(1.0);
    config.tags.push("checks:one,two".to_string());
    let mut tracer = LangfuseTracer::new(session, "sess_otlp".to_string(), config);

    tracer.on_turn_start("hello");
    tracer
        .on_turn_end(AttemptTelemetryOutcome::Completed)
        .await
        .expect("turn 结束任务不得 panic");

    let trace_span = server
        .spans()
        .into_iter()
        .find(|span| span.name.starts_with("turn "))
        .expect("OTLP 必须包含 trace 根 span");
    assert_eq!(trace_span.tags, ["env:prod", "checks:one,two"]);
    for (key, expected) in [
        ("langfuse.trace.metadata.agent_id", AGENT_ID),
        ("langfuse.trace.metadata.session_name", SESSION_NAME),
    ] {
        assert_eq!(
            trace_span.attributes.get(key).map(String::as_str),
            Some(expected),
            "缺少 OTLP 属性 {key}"
        );
    }
}
