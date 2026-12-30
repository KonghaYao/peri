//! Over-budget requests yield to one worker, or fail without losing evidence.
mod compact_support;

use compact_support::{step, Scenario};
use peri_agent::error::AgentError;
use peri_agent::messages::BaseMessage;

#[tokio::test]
async fn hard_limit_reuses_the_in_flight_worker_then_admits_the_smaller_view() {
    let scenario = Scenario::default();
    let ctx = scenario.attempt(2_000);
    let history = scenario.session.transcript();
    let old = history
        .write()
        .append(BaseMessage::ai("earlier work ".repeat(2_000)));
    let user = history
        .write()
        .append(BaseMessage::human("report the outcome"));

    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    scenario.wait_for_worker().await;
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    assert!(!history.read().is_excluded(old));
    scenario.finish().await;

    assert!(step(&ctx).await.unwrap());
    let t = history.read();
    let visible = t.visible_messages();
    assert_eq!(visible.len(), 2);
    assert!(visible[0].content().contains("RESULT:"));
    assert_eq!(visible[1].id(), user);
    assert!(t.compact_protected_ids().contains(&user));
    assert!(t.is_excluded(old));
}

#[tokio::test]
async fn protected_overflow_cannot_be_rescued_by_erasing_the_only_safe_segment() {
    let scenario = Scenario::default();
    let ctx = scenario.attempt(2_000);
    let history = scenario.session.transcript();
    let original = vec![
        BaseMessage::ai("older work ".repeat(300)),
        BaseMessage::human("must preserve this constraint ".repeat(1_000)),
    ];
    history.write().append_batch(original.clone());
    for _ in 0..2 {
        let error = step(&ctx).await.unwrap_err();
        assert!(
            matches!(error, AgentError::CompactBlocked { input_tokens, available, .. }
            if input_tokens > available && available > 0)
        );
    }
    assert_eq!(scenario.calls(), 0);
    assert_eq!(
        serde_json::json!(history.read().visible_model_messages().unwrap()),
        serde_json::json!(original)
    );
}
