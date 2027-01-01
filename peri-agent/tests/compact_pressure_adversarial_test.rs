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
async fn protected_looking_overflow_is_replaced_by_compact_info() {
    let scenario = Scenario::default();
    let ctx = scenario.attempt(2_000);
    let history = scenario.session.transcript();
    let original = vec![
        BaseMessage::ai("older work ".repeat(300)),
        BaseMessage::human("must preserve this constraint ".repeat(1_000)),
    ];
    history.write().append_batch(original.clone());
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    scenario.wait_for_worker().await;
    scenario.finish().await;
    assert!(step(&ctx).await.unwrap());
    assert_eq!(scenario.calls(), 1);
    let t = history.read();
    let visible = t.visible_model_messages().unwrap();
    assert_eq!(visible.len(), 1, "{visible:?}");
    assert!(visible[0].content().contains("RESULT:"));
    for message in &original {
        assert!(t.is_excluded(message.id()));
        assert_eq!(t.flags(message.id()).superseded_by(), Some(visible[0].id()));
    }
}
