//! Full Compact 提交后冻结快照刷新的触发边界用例。

use super::compact_retry_tests::{compact_step, make_scenario, report_pressure, soft_pressure};
use super::tests::{
    append_compactable_history, confirm_fixture_exposure, make_context_with_observe,
};
use crate::agent::compact_v2::config::CompactConfig;
use crate::agent::events_v2::ObserveEvent;
use crate::agent::stages::StageContext;
use crate::agent::token::ContextBudget;
use crate::messages::BaseMessage;
use peri_model::TokenUsage;
use std::sync::atomic::Ordering;
use std::sync::Arc;

fn refresh_snapshot(claude_md: &str) -> crate::session::exec::executor::FrozenSessionData {
    crate::session::exec::executor::FrozenSessionData::from_frozen_parts(
        crate::session::FrozenContext::builder()
            .system_prompt("REFRESHED_SYSTEM")
            .environment_prompt("REFRESHED_ENV")
            .claude_md(claude_md)
            .build(),
        None,
    )
}

fn bind_refresh_counter(ctx: &mut StageContext) -> Arc<std::sync::atomic::AtomicUsize> {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let snapshot = refresh_snapshot("REFRESHED_CLAUDE");
    let mut chain = crate::middleware::MiddlewareChain::new();
    chain.bind_frozen_refresh(Some(crate::session::exec::executor::FrozenRefresh(
        Arc::new(move || {
            let counter = Arc::clone(&counter);
            let snapshot = snapshot.clone();
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(snapshot)
            })
        }),
    )));
    ctx.runtime.middleware_chain = Arc::new(chain);
    calls
}

fn bind_gated_refresh(
    ctx: &mut StageContext,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
) {
    let snapshot = refresh_snapshot("GATED_REFRESH");
    let mut chain = crate::middleware::MiddlewareChain::new();
    chain.bind_frozen_refresh(Some(crate::session::exec::executor::FrozenRefresh(
        Arc::new(move || {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let snapshot = snapshot.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Ok(snapshot)
            })
        }),
    )));
    ctx.runtime.middleware_chain = Arc::new(chain);
}

#[tokio::test]
async fn test_micro_commit_does_not_refresh_frozen_snapshot() {
    let (mut ctx, _handles) = make_context_with_observe();
    append_compactable_history(&ctx);
    let _bound = confirm_fixture_exposure(&ctx).await;
    ctx.compact.context_budget = Some(ContextBudget::new(200_000));
    ctx.compact.compact_config = Some(CompactConfig {
        micro_compact_stale_steps: 1,
        ..Default::default()
    });
    ctx.compact.token_tracker.write().accumulate(&TokenUsage {
        input_tokens: 160_000,
        output_tokens: 0,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: None,
    });
    let refresh = bind_refresh_counter(&mut ctx);
    let output = crate::agent::stages::compact::run_compact(crate::agent::stages::CompactInput {
        context: ctx,
        has_tool_calls: true,
    })
    .await
    .expect("Micro commit");
    assert!(output.compacted);
    assert_eq!(refresh.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_cancelled_uncommitted_compact_does_not_refresh_frozen_snapshot() {
    let (mut ctx, _handles) = make_context_with_observe();
    append_compactable_history(&ctx);
    let _bound = confirm_fixture_exposure(&ctx).await;
    ctx.compact.context_budget = Some(ContextBudget::new(200_000));
    ctx.compact.compact_config = Some(CompactConfig {
        micro_compact_stale_steps: 1,
        ..Default::default()
    });
    ctx.compact.token_tracker.write().accumulate(&TokenUsage {
        input_tokens: 160_000,
        output_tokens: 0,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: None,
    });
    let refresh = bind_refresh_counter(&mut ctx);
    ctx.session.turn.cancel_token.cancel();
    let error = crate::agent::stages::compact::run_compact(crate::agent::stages::CompactInput {
        context: ctx,
        has_tool_calls: true,
    })
    .await
    .expect_err("cancelled before commit");
    assert!(matches!(error, crate::error::AgentError::Interrupted));
    assert_eq!(refresh.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn auto_full_commit_refreshes_frozen_snapshot_once() {
    let (_bound, mut ctx, _model, summary, _) = make_scenario(0, false).await;
    let refresh = bind_refresh_counter(&mut ctx);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old instruction"));
    report_pressure(&ctx, 99_000);
    assert!(compact_step(&ctx).await);
    assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
    assert_eq!(refresh.load(Ordering::SeqCst), 1);
    assert!(ctx.runtime.middleware_chain.refreshed().is_some());
}

#[tokio::test]
async fn failed_full_compact_does_not_refresh_frozen_snapshot() {
    let (_bound, mut ctx, _model, _summary, _) = make_scenario(usize::MAX, false).await;
    let refresh = bind_refresh_counter(&mut ctx);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old instruction"));
    report_pressure(&ctx, 99_000);
    let result = crate::agent::stages::compact::run_compact(crate::agent::stages::CompactInput {
        context: ctx,
        has_tool_calls: false,
    })
    .await;
    assert!(result.is_err(), "unusable summaries exhaust retries");
    assert_eq!(refresh.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn async_summary_refreshes_only_when_published() {
    let (_bound, mut ctx, _model, summary, _) = make_scenario(0, false).await;
    let refresh = bind_refresh_counter(&mut ctx);
    soft_pressure(&mut ctx, true);
    summary.paused.store(true, Ordering::SeqCst);
    assert!(!compact_step(&ctx).await);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        summary.entered.notified(),
    )
    .await
    .expect("background summary started");
    assert_eq!(refresh.load(Ordering::SeqCst), 0);
    summary.release.notify_one();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        summary.completed.notified(),
    )
    .await
    .expect("background summary completed");
    assert_eq!(
        refresh.load(Ordering::SeqCst),
        0,
        "completed but unpublished background summary must not refresh"
    );
    assert!(compact_step(&ctx).await);
    assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
    assert_eq!(refresh.load(Ordering::SeqCst), 1);
}

/// [回归测试] 刷新失败或超时保留链上已有快照；初始失败保持无刷新态。
#[tokio::test(start_paused = true)]
async fn refresh_failure_and_timeout_keep_previous_chain_snapshot() {
    use crate::session::exec::executor::{FrozenRefresh, FrozenSessionData};
    use std::sync::atomic::AtomicUsize;

    let snapshot = FrozenSessionData::from_frozen_parts(
        crate::session::FrozenContext::builder()
            .claude_md("KEEP_OLD")
            .build(),
        None,
    );
    let kept = snapshot.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_hook = Arc::clone(&calls);
    let mut chain = crate::middleware::MiddlewareChain::new();
    chain.bind_frozen_refresh(Some(FrozenRefresh(Arc::new(move || {
        let call = calls_for_hook.fetch_add(1, Ordering::SeqCst);
        let kept = kept.clone();
        Box::pin(async move {
            match call {
                0 => Ok(kept),
                1 => Err("refresh failed".to_string()),
                _ => std::future::pending::<Result<FrozenSessionData, String>>().await,
            }
        })
    }))));
    chain.run_after_applied_full_compact().await;
    assert_eq!(chain.refreshed().unwrap().claude_md(), Some("KEEP_OLD"));

    chain.run_after_applied_full_compact().await;
    assert_eq!(chain.refreshed().unwrap().claude_md(), Some("KEEP_OLD"));

    let started = tokio::time::Instant::now();
    chain.run_after_applied_full_compact().await;
    assert!(started.elapsed() >= std::time::Duration::from_secs(10));
    assert_eq!(chain.refreshed().unwrap().claude_md(), Some("KEEP_OLD"));

    let mut empty = crate::middleware::MiddlewareChain::new();
    empty.bind_frozen_refresh(Some(FrozenRefresh(Arc::new(|| {
        Box::pin(async { Err("no snapshot".to_string()) })
    }))));
    empty.run_after_applied_full_compact().await;
    assert!(empty.refreshed().is_none());
}

#[tokio::test]
async fn smart_commit_does_not_refresh_frozen_snapshot() {
    let (mut ctx, _handles) = make_context_with_observe();
    append_compactable_history(&ctx);
    let _bound = confirm_fixture_exposure(&ctx).await;
    ctx.compact.context_budget = Some(ContextBudget::new(200_000));
    ctx.compact.compact_config = Some(CompactConfig {
        micro_compact_stale_steps: 1,
        smart_compact_enabled: true,
        ..Default::default()
    });
    ctx.compact.token_tracker.write().accumulate(&TokenUsage {
        input_tokens: 160_000,
        output_tokens: 0,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: None,
    });
    let refresh = bind_refresh_counter(&mut ctx);
    let output = crate::agent::stages::compact::run_compact(crate::agent::stages::CompactInput {
        context: ctx,
        has_tool_calls: true,
    })
    .await
    .expect("Smart commit");
    assert!(output.compacted);
    assert_eq!(refresh.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn skipped_and_deferred_compacts_do_not_refresh_frozen_snapshot() {
    let (mut ctx, _handles) = make_context_with_observe();
    ctx.compact.context_budget = Some(ContextBudget::new(200_000));
    ctx.compact.compact_config = Some(CompactConfig::default());
    let refresh = bind_refresh_counter(&mut ctx);
    let output = crate::agent::stages::compact::run_compact(crate::agent::stages::CompactInput {
        context: ctx,
        has_tool_calls: false,
    })
    .await
    .expect("below threshold skips");
    assert!(!output.compacted);
    assert_eq!(refresh.load(Ordering::SeqCst), 0);

    let (mut ctx, _handles) = make_context_with_observe();
    append_compactable_history(&ctx);
    let _bound = confirm_fixture_exposure(&ctx).await;
    ctx.compact.context_budget = Some(ContextBudget::new(200_000));
    ctx.compact.compact_config = Some(CompactConfig {
        micro_compact_stale_steps: 1,
        micro_min_gain_divisor: 1,
        ..Default::default()
    });
    ctx.compact.token_tracker.write().accumulate(&TokenUsage {
        input_tokens: 160_000,
        output_tokens: 0,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: None,
    });
    let refresh = bind_refresh_counter(&mut ctx);
    let output = crate::agent::stages::compact::run_compact(crate::agent::stages::CompactInput {
        context: ctx,
        has_tool_calls: true,
    })
    .await
    .expect("low gain is deferred, not failed");
    assert!(!output.compacted);
    assert_eq!(refresh.load(Ordering::SeqCst), 0);
}

/// [回归测试] 刷新先于 `MessagesCompacted` 观测事件完成。
#[tokio::test]
async fn auto_full_refreshes_before_messages_compacted_event() {
    let (_bound, mut ctx, _model, _summary, mut events) = make_scenario(0, false).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    bind_gated_refresh(&mut ctx, Arc::clone(&entered), Arc::clone(&release));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old instruction"));
    report_pressure(&ctx, 99_000);
    let task = tokio::spawn(async move { compact_step(&ctx).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("refresh must start");
    let during: Vec<_> = std::iter::from_fn(|| events.try_observe()).collect();
    assert!(
        during
            .iter()
            .any(|event| matches!(event, ObserveEvent::CompactStarted { .. })),
        "{during:?}"
    );
    assert!(
        !during
            .iter()
            .any(|event| matches!(event, ObserveEvent::MessagesCompacted { .. })),
        "event must wait for refresh: {during:?}"
    );
    release.notify_one();
    assert!(task.await.expect("compact task joins"));
    let after: Vec<_> = std::iter::from_fn(|| events.try_observe()).collect();
    assert!(
        after
            .iter()
            .any(|event| matches!(event, ObserveEvent::MessagesCompacted { .. })),
        "{after:?}"
    );
}
