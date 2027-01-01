use super::{build_usage_details, TokenUsage};
use crate::langfuse::tracer::production_observation_test::CaptureServer;
use crate::langfuse::{LangfuseConfig, LangfuseSession, LangfuseTracer};
use peri_acp_types::session::AttemptTelemetryOutcome;
use peri_config::observability::LangfuseCompression;
use serde_json::{json, Value};
use std::sync::Arc;

#[test]
fn contradictory_and_large_counts_preserve_totals_without_wrapping() {
    let mut usage = TokenUsage::new(u32::MAX, u32::MAX);
    usage.cache_read_input_tokens = Some(u32::MAX);
    usage.cache_creation_input_tokens = Some(1);
    let details = build_usage_details(&usage);
    assert_eq!(details["total"], 8_589_934_590);
    assert_eq!(details["input"], i64::from(u32::MAX));
    assert_eq!(details.len(), 3);
    usage.cache_creation_input_tokens = Some(0);
    let details = build_usage_details(&usage);
    assert_eq!(details["input"], 0);
    assert_eq!(details["cache_read_input_tokens"], i64::from(u32::MAX));
    assert_eq!(details["cache_creation_input_tokens"], 0);
}

#[tokio::test]
async fn live_and_unresolved_generations_publish_exclusive_usage_on_the_wire() {
    let server = CaptureServer::start();
    let config = LangfuseConfig {
        public_key: Some("pk-local".into()),
        secret_key: Some("sk-local".into()),
        host: server.url.clone(),
        compression: LangfuseCompression::None,
        spool_enabled: false,
        ..Default::default()
    };
    let session = LangfuseSession::new(config.clone(), "deployment".into(), None)
        .await
        .unwrap();
    let mut tracer = LangfuseTracer::new(Arc::new(session), "sid".into(), config);
    tracer.set_main_agent_id("main".into());
    tracer.on_turn_start("hello");
    let usage = TokenUsage {
        input_tokens: 123,
        output_tokens: 7,
        cache_read_input_tokens: Some(31),
        cache_creation_input_tokens: Some(2),
    };
    let missing = TokenUsage::new(20_000, 5);
    let zero = TokenUsage {
        cache_read_input_tokens: Some(0),
        ..missing.clone()
    };
    for (step, owner, counts) in [
        (1, "main", Some(&usage)),
        (2, "unknown", Some(&usage)),
        (3, "main", None),
        (4, "main", Some(&missing)),
        (5, "main", Some(&zero)),
    ] {
        tracer.on_llm_start(owner, step, &[], &[]);
        tracer.on_llm_end(owner, step, "model", "provider", "done", counts, None);
    }
    tracer
        .on_turn_end(AttemptTelemetryOutcome::Completed)
        .await
        .unwrap();
    let spans = server.spans();
    let details = |step| {
        let span = spans
            .iter()
            .find(|span| span.name == format!("step-{step}"))
            .unwrap();
        span.attributes
            .get("langfuse.observation.usage_details")
            .map(|raw| serde_json::from_str::<Value>(raw).unwrap())
    };
    let expected = json!({"input": 90, "output": 7, "total": 130,
        "cache_read_input_tokens":31, "cache_creation_input_tokens":2});
    assert_eq!(details(1), Some(expected.clone()));
    assert_eq!(details(2), Some(expected));
    assert_eq!(details(3), None);
    assert!(details(4).unwrap().get("cache_read_input_tokens").is_none());
    assert_eq!(details(5).unwrap()["cache_read_input_tokens"], 0);
    let warnings: Vec<_> = spans
        .iter()
        .filter(|span| span.name == "cache-hit-rate-low")
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0].attributes["langfuse.observation.level"],
        "WARNING"
    );
    let input: Value =
        serde_json::from_str(&warnings[0].attributes["langfuse.observation.input"]).unwrap();
    assert_eq!(input["step"], 5);
}
