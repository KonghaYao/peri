//! Summary projections cannot supersede user constraints or pending exchanges.
mod compact_support;

use compact_support::{step, Scenario};
use peri_agent::messages::{BaseMessage, ToolCallRequest};

#[tokio::test]
async fn the_largest_safe_range_does_not_bridge_an_instruction_or_unread_tool_result() {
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
    assert_eq!(view.len(), 5);
    assert_eq!(serde_json::json!(view[0]), serde_json::json!(prefix));
    assert_eq!(serde_json::json!(view[1]), serde_json::json!(constraint));
    assert_eq!(serde_json::json!(view[3]), serde_json::json!(call));
    assert_eq!(serde_json::json!(view[4]), serde_json::json!(result));
    assert_eq!(t.flags(old.id()).superseded_by(), Some(view[2].id()));
    assert_eq!(
        serde_json::json!(t.get(old.id()).unwrap().message()),
        serde_json::json!(&old)
    );
    let protected = t.compact_protected_ids();
    assert!(protected.contains(&result.id()));
    assert!(protected.contains(&constraint.id()));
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
