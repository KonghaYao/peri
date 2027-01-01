//! Publishing a completed summary must preserve all newer input and reject edits.
mod compact_support;

use compact_support::{step, Scenario};
use peri_agent::messages::BaseMessage;

#[tokio::test]
async fn publication_keeps_a_concurrent_append_after_the_original_tail() {
    let scenario = Scenario::default();
    let ctx = scenario.attempt(32_000);
    let history = scenario.session.transcript();
    let first = history
        .write()
        .append(BaseMessage::human("first instruction"));
    let source = history
        .write()
        .append(BaseMessage::ai("old report ".repeat(2_000)));
    let stop = history
        .write()
        .append(BaseMessage::human("keep this boundary"));
    assert!(!step(&ctx).await.unwrap());
    scenario.wait_for_worker().await;
    let late = history
        .write()
        .append(BaseMessage::human("arrived after capture"));
    scenario.finish().await;
    assert!(!history.read().is_excluded(source));

    assert!(step(&ctx).await.unwrap());
    let t = history.read();
    let visible = t.visible_messages();
    assert_eq!(visible.len(), 3, "{visible:?}");
    let summary = visible[0].id();
    assert_eq!(
        visible.iter().map(|m| m.id()).collect::<Vec<_>>(),
        [summary, stop, late]
    );
    assert!(visible[0].content().contains("RESULT:"));
    assert!(t.is_excluded(first));
    assert_eq!(t.flags(source).superseded_by(), Some(summary));
    assert_eq!(t.flags(first).superseded_by(), Some(summary));
    let range = t
        .projection_ref(summary)
        .unwrap()
        .compact_range
        .as_ref()
        .unwrap();
    assert_eq!(range.after, None);
    assert_eq!(range.source, Some((first, source)));
    let protected = t.compact_protected_ids();
    for id in [stop, late] {
        assert!(protected.contains(&id));
    }
}

#[tokio::test]
async fn correcting_a_body_with_the_same_identity_invalidates_the_capture() {
    let scenario = Scenario::default();
    let ctx = scenario.attempt(32_000);
    let history = scenario.session.transcript();
    let source = history
        .write()
        .append(BaseMessage::ai("obsolete report ".repeat(1_500)));
    assert!(!step(&ctx).await.unwrap());
    scenario.wait_for_worker().await;
    let corrected = BaseMessage::ai("corrected report ".repeat(1_500)).with_message_id(source);
    history.write().replace_by_id(corrected.clone());
    scenario.finish().await;
    assert!(!step(&ctx).await.unwrap());
    let t = history.read();
    assert_eq!(
        serde_json::json!(t.visible_model_messages().unwrap()),
        serde_json::json!([corrected])
    );
    assert!(!t.async_compaction_committed());
    assert!(!t.is_excluded(source));
}
