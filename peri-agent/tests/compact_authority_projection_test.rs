//! Summary projections cannot supersede user constraints or pending exchanges.
mod compact_support;

use compact_support::{step, Scenario};
use peri_agent::messages::{BaseMessage, ToolCallRequest};

#[tokio::test]
async fn whole_prefix_replacement_removes_protected_tail_and_keeps_original_bodies() {
    let scenario = Scenario::default();
    let ctx = scenario.attempt(32_000);
    let history = scenario.session.transcript();
    let prefix = BaseMessage::ai("small ".repeat(500));
    let constraint = BaseMessage::human("never edit this file");
    let old = BaseMessage::ai("large ".repeat(3_000));
    let call = BaseMessage::ai_with_tool_calls(
        "",
        vec![ToolCallRequest::new(
            "read-id",
            "Read",
            serde_json::json!({"file":"state"}),
        )],
    );
    let result = BaseMessage::tool_result("read-id", "evidence ".repeat(3_000));
    history.write().append_batch(vec![
        prefix.clone(),
        constraint.clone(),
        old.clone(),
        call.clone(),
        result.clone(),
    ]);
    assert!(!step(&ctx).await.unwrap());
    scenario.wait_for_worker().await;
    scenario.finish().await;
    assert!(step(&ctx).await.unwrap());

    let t = history.read();
    let view = t.visible_model_messages().unwrap();
    assert_eq!(view.len(), 1, "{view:?}");
    assert!(view[0].content().contains("RESULT:"));
    let summary = view[0].id();
    for id in [
        prefix.id(),
        constraint.id(),
        old.id(),
        call.id(),
        result.id(),
    ] {
        assert_eq!(t.flags(id).superseded_by(), Some(summary));
        assert!(t.is_excluded(id));
    }
    assert_eq!(
        serde_json::json!(t.get(old.id()).unwrap().message()),
        serde_json::json!(&old)
    );
}

#[tokio::test]
async fn a_staged_exchange_cannot_be_archived_before_its_commit() {
    let scenario = Scenario::default();
    let ctx = scenario.attempt(32_000);
    let history = scenario.session.transcript();
    let earlier = history
        .write()
        .append(BaseMessage::ai("old report ".repeat(2_000)));
    history
        .write()
        .stage_ai_message(BaseMessage::ai_with_tool_calls(
            "",
            vec![ToolCallRequest::new("held", "Read", serde_json::json!({}))],
        ));
    assert!(!step(&ctx).await.unwrap());
    assert!(history.read().has_staged());
    assert!(!history.read().is_excluded(earlier));
    assert_eq!(scenario.calls(), 0);
}
