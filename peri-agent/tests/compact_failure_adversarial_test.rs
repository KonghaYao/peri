//! The async scheduler cannot bypass a hard input limit when no worker can run.

use peri_agent::agent::stages::{compact::run_compact, CompactInput, StageContext};
use peri_agent::agent::{CompactConfig, ContextBudget};
use peri_agent::error::AgentError;
use peri_agent::messages::BaseMessage;
use peri_agent::session::{FrozenContext, Session};
use std::sync::Arc;

fn stage(enabled: bool) -> StageContext {
    let session = Session::new(Arc::from("."), FrozenContext::builder().build(), None);
    StageContext::builder(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_context_budget(ContextBudget::new(512))
    .with_compact_config(CompactConfig {
        async_compact_enabled: enabled,
        ..CompactConfig::default()
    })
    .build()
}

fn step(context: &StageContext) -> CompactInput {
    CompactInput {
        context: context.clone(),
        has_tool_calls: false,
    }
}

#[tokio::test]
async fn overflow_cannot_erase_a_protected_input_or_fall_back_to_a_sync_summary() {
    for enabled in [false, true] {
        let ctx = stage(enabled);
        let message = BaseMessage::human("preserve my instructions".repeat(1024));
        let id = ctx.session.transcript.write().append(message);
        let original = ctx
            .session
            .transcript
            .read()
            .visible_model_messages()
            .unwrap();
        for _ in 0..2 {
            let error = run_compact(step(&ctx)).await.unwrap_err();
            assert!(matches!(error, AgentError::CompactBlocked {
                input_tokens, available, reason
            } if input_tokens > available && !reason.is_empty()));
            let transcript = ctx.session.transcript.read();
            assert_eq!(
                transcript.compact_protected_ids(),
                [id].into_iter().collect()
            );
            assert_eq!(
                serde_json::to_value(transcript.visible_model_messages().unwrap()).unwrap(),
                serde_json::to_value(&original).unwrap()
            );
            assert!(!transcript.async_compaction_committed());
        }
    }
}

#[tokio::test]
async fn stop_wins_over_unavailable_compaction_and_keeps_original_history() {
    let ctx = stage(true);
    let id = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("x".repeat(32_768)));
    ctx.session.turn.cancel_token.cancel();
    assert!(matches!(
        run_compact(step(&ctx)).await,
        Err(AgentError::Interrupted)
    ));
    assert!(ctx
        .session
        .transcript
        .read()
        .compact_protected_ids()
        .contains(&id));
}

#[tokio::test]
async fn absence_of_a_worker_does_not_block_a_request_that_fits() {
    let ctx = stage(true);
    let id = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("hello"));
    assert!(!run_compact(step(&ctx)).await.unwrap().compacted);
    assert!(ctx
        .session
        .transcript
        .read()
        .compact_protected_ids()
        .contains(&id));
}
