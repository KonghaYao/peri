//! 会话级后台异步摘要跨 turn 观察与发布路径用例。

use super::compact_retry_tests::{
    compact_step, make_scenario, report_pressure, soft_pressure, LoopModel, SummaryModel, WorkTool,
};
use crate::agent::compact_v2::config::CompactConfig;
use crate::agent::events_v2::{EventBus, EventHandles, ObserveEvent};
use crate::agent::stages::StageContext;
use crate::agent::token::ContextBudget;
use crate::messages::BaseMessage;
use crate::session::store::FrozenContext;
use crate::session::test_resources::TestSession;
use crate::tools::BaseTool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn build_turn_context(
    session: &crate::session::Session,
    model: Arc<LoopModel>,
    summary: Arc<SummaryModel>,
    pending: Arc<super::PendingCompact>,
) -> (StageContext, EventHandles) {
    let turn = session.start_attempt();
    let (bus, handles) = EventBus::new(Default::default());
    let order = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_llm(model)
        .with_compact_llm(summary)
        .with_context_budget(ContextBudget::new(100_000))
        .with_compact_config(CompactConfig::default())
        .with_async_compact(true)
        .with_pending_compact(pending)
        .with_tools(Arc::new(parking_lot::RwLock::new(
            std::collections::BTreeMap::from([(
                "Work".into(),
                Arc::new(WorkTool(order)) as Arc<dyn BaseTool>,
            )]),
        )))
        .with_event_bus(Arc::new(bus))
        .build();
    (ctx, handles)
}

/// Rebuild the next turn's transcript the same way Phase 5 does: fresh transcript
/// instance, inherited/own payloads from the effective history, and active flags.
async fn restore_session_from_store(
    bound: &TestSession,
    history_payloads: Vec<peri_acp_types::store::PersistedPayload>,
) -> Arc<crate::session::Session> {
    let session = bound.session("/tmp/compact-retry", FrozenContext::builder().build());
    let restore = bound
        .resources
        .load_transcript_restore_state(&bound.thread_id)
        .await
        .expect("load restore state");
    let transcript = session.transcript();
    let mut guard = transcript.write();
    let old = std::mem::take(&mut *guard);
    let inherited_payloads = restore.inherited.payloads;
    let inherited_flags = restore.inherited.flags;
    let ancestor_ids: std::collections::HashSet<_> = inherited_payloads
        .iter()
        .map(peri_acp_types::store::PersistedPayload::id)
        .collect();
    let own: Vec<_> = history_payloads
        .into_iter()
        .filter(|payload| !ancestor_ids.contains(&payload.id()))
        .collect();
    let own_ids: std::collections::HashSet<_> = own
        .iter()
        .map(peri_acp_types::store::PersistedPayload::id)
        .collect();
    let mut rebuilt = old
        .with_ancestor_payloads(inherited_payloads)
        .with_own_payloads(own);
    rebuilt.set_flags_batch(inherited_flags);
    rebuilt.set_flags_batch(
        restore
            .own_flags
            .into_iter()
            .filter(|(id, _)| own_ids.contains(id))
            .collect(),
    );
    *guard = rebuilt;
    drop(guard);
    session
}

struct CrossTurnJob {
    bound: TestSession,
    model: Arc<LoopModel>,
    summary: Arc<SummaryModel>,
    pending: Arc<super::PendingCompact>,
    cancel: Arc<CancellationToken>,
    slot: crate::messages::MessageId,
    old_id: crate::messages::MessageId,
    history_payloads: Vec<peri_acp_types::store::PersistedPayload>,
}

async fn start_paused_job() -> CrossTurnJob {
    let (bound, mut ctx, model, summary, _) = make_scenario(0, false).await;
    soft_pressure(&mut ctx, true);
    summary.paused.store(true, Ordering::SeqCst);
    let pending = Arc::clone(&ctx.compact.pending_compact);
    let cancel = ctx.session.turn.cancel_token.clone();
    let guard = pending.turn_guard();
    assert!(!compact_step(&ctx).await);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        summary.entered.notified(),
    )
    .await
    .expect("started background summary");
    let (slot, old_id) = {
        let transcript = ctx.session.transcript.read();
        let slot = transcript
            .entries()
            .iter()
            .find(|entry| transcript.is_excluded(entry.id()))
            .map(|entry| entry.id())
            .expect("reserved slot");
        (slot, transcript.entries()[0].id())
    };
    let tx = ctx
        .session
        .transcript
        .read()
        .persist_tx_handle()
        .expect("persistence writer");
    crate::session::MessageTranscript::flush_via_tx(&tx)
        .await
        .expect("flush turn persistence");
    let history_payloads = ctx.session.transcript.read().active_payloads();
    drop(guard);
    drop(ctx);
    CrossTurnJob {
        bound,
        model,
        summary,
        pending,
        cancel,
        slot,
        old_id,
        history_payloads,
    }
}

async fn wait_summary_complete(summary: &SummaryModel) {
    summary.release.notify_one();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        summary.completed.notified(),
    )
    .await
    .expect("background summary completed");
}

async fn assert_slot_inactive(bound: &TestSession, slot: crate::messages::MessageId) {
    let snapshot = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("load persisted snapshot");
    assert!(snapshot
        .flags
        .get(&slot)
        .is_some_and(|flags| flags.excluded));
    let payload = snapshot
        .payloads
        .iter()
        .find(|payload| payload.id() == slot)
        .expect("persisted slot row");
    assert!(payload
        .as_message()
        .is_some_and(|message| message.content().is_empty()));
}

#[tokio::test]
async fn async_compact_completes_across_turn_exit_and_publishes_in_next_turn() {
    let (bound, mut ctx, model, summary, _) = make_scenario(0, false).await;
    soft_pressure(&mut ctx, true);
    summary.paused.store(true, Ordering::SeqCst);
    let pending = Arc::clone(&ctx.compact.pending_compact);
    let guard = pending.turn_guard();
    assert!(!compact_step(&ctx).await);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        summary.entered.notified(),
    )
    .await
    .expect("started background summary");
    let (old_instance, slot, old_id) = {
        let transcript = ctx.session.transcript.read();
        let slot = transcript
            .entries()
            .iter()
            .find(|entry| transcript.is_excluded(entry.id()))
            .map(|entry| entry.id())
            .expect("reserved slot");
        (
            transcript.view_revision().instance,
            slot,
            transcript.entries()[0].id(),
        )
    };
    let tail = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("do not lose tail work"));
    let tx = ctx
        .session
        .transcript
        .read()
        .persist_tx_handle()
        .expect("persistence writer");
    crate::session::MessageTranscript::flush_via_tx(&tx)
        .await
        .expect("flush turn persistence");
    let history_payloads = ctx.session.transcript.read().active_payloads();
    assert_eq!(
        history_payloads
            .iter()
            .map(peri_acp_types::store::PersistedPayload::id)
            .collect::<Vec<_>>(),
        [old_id, tail],
        "turn snapshot excludes the inactive slot"
    );
    // Normal turn exit only resets the per-turn failure latch.
    drop(guard);
    drop(ctx);

    let session = restore_session_from_store(&bound, history_payloads).await;
    assert_ne!(
        session.transcript().read().view_revision().instance,
        old_instance
    );
    {
        let transcript_arc = session.transcript();
        let transcript = transcript_arc.read();
        assert!(transcript.get(slot).is_none());
        assert_eq!(
            transcript
                .entries()
                .iter()
                .map(crate::session::TranscriptEntry::id)
                .collect::<Vec<_>>(),
            [old_id, tail]
        );
    }
    let next_prompt = session
        .transcript()
        .write()
        .append(BaseMessage::human("next turn prompt"));
    let (ctx2, mut events) =
        build_turn_context(&session, model.clone(), summary.clone(), pending.clone());
    report_pressure(&ctx2, 80_000);

    // The running task crosses the turn boundary; no duplicate summary starts.
    assert!(!compact_step(&ctx2).await);
    assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
    assert!(ctx2.session.transcript.read().get(slot).is_none());

    summary.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !compact_step(&ctx2).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("background summary must publish on a later Compact observation");
    assert_eq!(summary.calls.load(Ordering::SeqCst), 1);

    {
        let transcript = ctx2.session.transcript.read();
        let visible: Vec<_> = transcript.visible_messages();
        assert_eq!(visible.len(), 3);
        assert_eq!(visible[0].id(), slot);
        assert!(visible[0].content().contains("RECOVERED"));
        assert_eq!(visible[1].id(), tail);
        assert_eq!(visible[1].content(), "do not lose tail work");
        assert_eq!(visible[2].id(), next_prompt);
        assert!(transcript.get(tail).is_some());
        assert!(transcript.get(next_prompt).is_some());
        assert_eq!(
            transcript.flags(slot),
            peri_acp_types::store::MessageFlags::default()
        );
        assert!(
            transcript.get(old_id).is_none(),
            "excluded prefix is released after the committed Full"
        );
    }
    assert!(
        ctx2.compact
            .budget_recovery
            .lock()
            .begin_request(false, Some(tail))
            .is_none(),
        "cross-turn activation must retain the tail work after the restored slot"
    );

    let active = bound
        .resources
        .load_active_snapshot(&bound.thread_id)
        .await
        .expect("load active snapshot");
    assert_eq!(
        active
            .payloads
            .iter()
            .map(peri_acp_types::store::PersistedPayload::id)
            .collect::<Vec<_>>(),
        [slot, tail, next_prompt]
    );
    assert!(active.payloads[0]
        .as_message()
        .is_some_and(|message| message.content().contains("RECOVERED")));

    let compacted: Vec<_> = std::iter::from_fn(|| events.try_observe())
        .filter_map(|event| match event {
            ObserveEvent::MessagesCompacted {
                strategy, summary, ..
            } => Some((strategy, summary)),
            _ => None,
        })
        .collect();
    assert_eq!(compacted.len(), 1);
    assert_eq!(compacted[0].0, crate::agent::events::CompactStrategy::Full);
    assert!(compacted[0].1.contains("RECOVERED"));

    let _ = crate::agent::stages::reason::run_reason(crate::agent::stages::ReasonInput {
        context: ctx2.clone(),
        has_tool_calls: false,
    })
    .await
    .expect("Reason after activation");
    let requests = model.requests.lock();
    let request = &requests[0];
    assert_eq!(request.iter().filter(|m| m.id() == slot).count(), 1);
    assert_eq!(request.iter().filter(|m| m.id() == tail).count(), 1);
    assert_eq!(request.iter().filter(|m| m.id() == next_prompt).count(), 1);
    assert!(
        request.iter().position(|m| m.id() == slot) < request.iter().position(|m| m.id() == tail)
    );
    assert!(
        request.iter().position(|m| m.id() == tail)
            < request.iter().position(|m| m.id() == next_prompt)
    );
    assert!(!request
        .iter()
        .any(|message| message.content().contains("old instruction")));
}

#[tokio::test]
async fn async_compact_discards_stale_prefix_across_turns() {
    let job = start_paused_job().await;
    wait_summary_complete(&job.summary).await;
    let replacement = BaseMessage::human("replacement prompt");
    let replacement_id = replacement.id();
    let session = restore_session_from_store(
        &job.bound,
        vec![peri_acp_types::store::PersistedPayload::Message(
            replacement,
        )],
    )
    .await;
    let (ctx2, mut events) = build_turn_context(
        &session,
        job.model.clone(),
        job.summary.clone(),
        job.pending.clone(),
    );
    report_pressure(&ctx2, 50_000);
    assert!(!compact_step(&ctx2).await);
    {
        let transcript = ctx2.session.transcript.read();
        assert_eq!(transcript.visible_messages().len(), 1);
        assert_eq!(transcript.visible_messages()[0].id(), replacement_id);
        assert!(transcript.get(job.slot).is_none());
        assert!(!transcript.full_compaction_committed());
    }
    assert!(std::iter::from_fn(|| events.try_observe()).next().is_none());
    assert_slot_inactive(&job.bound, job.slot).await;
}

#[tokio::test]
async fn async_compact_discards_changed_config_across_turns() {
    let job = start_paused_job().await;
    wait_summary_complete(&job.summary).await;
    let session = restore_session_from_store(&job.bound, job.history_payloads.clone()).await;
    let (mut ctx2, mut events) = build_turn_context(
        &session,
        job.model.clone(),
        job.summary.clone(),
        job.pending.clone(),
    );
    ctx2.compact.compact_config = Some(CompactConfig {
        summary_max_tokens: 8_000,
        ..Default::default()
    });
    report_pressure(&ctx2, 50_000);
    assert!(!compact_step(&ctx2).await);
    {
        let transcript = ctx2.session.transcript.read();
        assert_eq!(transcript.visible_messages().len(), 1);
        assert_eq!(transcript.visible_messages()[0].id(), job.old_id);
        assert!(transcript.get(job.slot).is_none());
    }
    assert!(std::iter::from_fn(|| events.try_observe()).next().is_none());
    assert_slot_inactive(&job.bound, job.slot).await;
}

#[tokio::test]
async fn async_compact_explicit_cancel_invalidates_pending_result() {
    let job = start_paused_job().await;
    job.cancel.cancel();
    tokio::task::yield_now().await;
    let session = restore_session_from_store(&job.bound, job.history_payloads.clone()).await;
    let (ctx2, mut events) = build_turn_context(
        &session,
        job.model.clone(),
        job.summary.clone(),
        job.pending.clone(),
    );
    report_pressure(&ctx2, 50_000);
    assert!(!compact_step(&ctx2).await);
    {
        let transcript = ctx2.session.transcript.read();
        assert_eq!(transcript.visible_messages().len(), 1);
        assert_eq!(transcript.visible_messages()[0].id(), job.old_id);
        assert!(transcript.get(job.slot).is_none());
    }
    assert!(std::iter::from_fn(|| events.try_observe()).next().is_none());
    assert_slot_inactive(&job.bound, job.slot).await;
}

#[tokio::test]
async fn async_compact_rewind_cancel_invalidates_pending_result() {
    let job = start_paused_job().await;
    wait_summary_complete(&job.summary).await;
    // Rewind success cancels the session-scoped reservation after the durable boundary moves.
    job.pending.cancel();
    let session = restore_session_from_store(&job.bound, job.history_payloads.clone()).await;
    let (ctx2, mut events) = build_turn_context(
        &session,
        job.model.clone(),
        job.summary.clone(),
        job.pending.clone(),
    );
    report_pressure(&ctx2, 50_000);
    assert!(!compact_step(&ctx2).await);
    {
        let transcript = ctx2.session.transcript.read();
        assert_eq!(transcript.visible_messages().len(), 1);
        assert_eq!(transcript.visible_messages()[0].id(), job.old_id);
        assert!(transcript.get(job.slot).is_none());
    }
    assert!(std::iter::from_fn(|| events.try_observe()).next().is_none());
    assert_slot_inactive(&job.bound, job.slot).await;
}

/// [回归测试] 跨 turn 发布后台摘要同样在事件前刷新冻结快照，且只刷新一次。
#[tokio::test]
async fn async_cross_turn_publish_refreshes_before_messages_compacted_event() {
    let job = start_paused_job().await;
    let session = restore_session_from_store(&job.bound, job.history_payloads.clone()).await;
    session
        .transcript()
        .write()
        .append(BaseMessage::human("next turn prompt"));
    let (mut ctx2, mut events) = build_turn_context(
        &session,
        job.model.clone(),
        job.summary.clone(),
        job.pending.clone(),
    );

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let refreshed = crate::session::exec::executor::FrozenSessionData::from_frozen_parts(
        crate::session::FrozenContext::builder()
            .system_prompt("CROSS_TURN_SYSTEM")
            .claude_md("CROSS_TURN_REFRESHED")
            .build(),
        None,
    );
    let mut chain = crate::middleware::MiddlewareChain::new();
    chain.bind_frozen_refresh(Some(crate::session::exec::executor::FrozenRefresh(
        Arc::new({
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            move || {
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                let refreshed = refreshed.clone();
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok(refreshed)
                })
            }
        }),
    )));
    ctx2.runtime.middleware_chain = Arc::new(chain);

    report_pressure(&ctx2, 80_000);
    assert!(
        !compact_step(&ctx2).await,
        "background summary still paused"
    );
    job.summary.release.notify_one();
    let publish_ctx = ctx2.clone();
    let task = tokio::spawn(async move {
        loop {
            if compact_step(&publish_ctx).await {
                break;
            }
            tokio::task::yield_now().await;
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("cross-turn publish must run refresh");
    let during: Vec<_> = std::iter::from_fn(|| events.try_observe()).collect();
    assert!(
        !during
            .iter()
            .any(|event| matches!(event, ObserveEvent::MessagesCompacted { .. })),
        "event must wait for refresh: {during:?}"
    );
    release.notify_one();
    task.await.expect("publish task joins");
    let after: Vec<_> = std::iter::from_fn(|| events.try_observe()).collect();
    assert_eq!(
        after
            .iter()
            .filter(|event| matches!(event, ObserveEvent::MessagesCompacted { .. }))
            .count(),
        1,
        "{after:?}"
    );
    let live = ctx2
        .runtime
        .middleware_chain
        .refreshed()
        .expect("published snapshot must be hot");
    assert_eq!(live.claude_md(), Some("CROSS_TURN_REFRESHED"));
}
