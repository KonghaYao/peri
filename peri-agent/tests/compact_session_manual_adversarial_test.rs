//! This CI target covers explicit user controls after retirement of manual Compact.
mod compact_support;

use compact_support::{step, Scenario};
use peri_agent::error::AgentError;
use peri_agent::messages::BaseMessage;

#[tokio::test]
async fn disabled_automatic_compaction_has_no_implicit_full_fallback() {
    let scenario = Scenario::default();
    let history = scenario.session.transcript();
    let original = BaseMessage::ai("prior results ".repeat(1_500));
    history.write().append(original.clone());
    let mut ctx = scenario.attempt(32_000);
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .async_compact_enabled = false;
    assert!(!step(&ctx).await.unwrap());
    ctx.compact.context_budget.as_mut().unwrap().context_window = 2_000;
    assert!(matches!(
        step(&ctx).await,
        Err(AgentError::CompactBudgetUnrecovered { .. })
    ));
    assert_eq!(scenario.calls(), 0);
    assert_eq!(
        serde_json::json!(history.read().visible_model_messages().unwrap()),
        serde_json::json!([original])
    );
}

#[tokio::test]
async fn stop_revokes_the_attempt_but_the_next_admission_can_publish_the_same_job() {
    let scenario = Scenario::default();
    let ctx = scenario.attempt(32_000);
    let history = scenario.session.transcript();
    let source = history
        .write()
        .append(BaseMessage::ai("old report ".repeat(2_000)));
    assert!(!step(&ctx).await.unwrap());
    scenario.wait_for_worker().await;
    ctx.session.turn.cancel_token.cancel();
    scenario.finish().await;
    assert!(matches!(step(&ctx).await, Err(AgentError::Interrupted)));
    assert!(!history.read().is_excluded(source));

    let next = scenario.attempt(32_000);
    assert!(step(&next).await.unwrap());
    assert_eq!(scenario.calls(), 1);
    assert!(history.read().is_excluded(source));
    assert_eq!(history.read().visible_messages().len(), 1);
}
