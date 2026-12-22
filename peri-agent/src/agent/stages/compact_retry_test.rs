//! 同一轮工具循环中的 Full 失败恢复，不依赖下一条用户 prompt。

use crate::agent::compact_v2::config::CompactConfig;
use crate::agent::events_v2::{EventBus, EventHandles, ObserveEvent};
use crate::agent::react::{ReactLLM, Reasoning, StreamingContext, ToolCall};

use crate::agent::stages::LoopResult;
use crate::agent::stages::StageContext;
use crate::agent::token::ContextBudget;
use crate::error::AgentError;
use crate::messages::BaseMessage;
use crate::session::store::FrozenContext;
use crate::session::test_resources::TestSession;
use crate::session::{MessageSource, QueuedMessage};
use crate::tools::{BaseTool, ToolContext};
use peri_model::{ModelCapabilities, ModelMessage, ModelRequest, ModelResponse, ModelStream};
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct LoopModel {
    requests: parking_lot::Mutex<Vec<Vec<BaseMessage>>>,
    order: Arc<parking_lot::Mutex<Vec<&'static str>>>,
}

#[async_trait::async_trait]
impl ReactLLM for LoopModel {
    async fn generate_reasoning(
        &self,
        messages: &[BaseMessage],
        _: &[&dyn BaseTool],
        _: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        self.order.lock().push("reason");
        let mut requests = self.requests.lock();
        requests.push(messages.to_vec());
        let first = requests.len() == 1;
        let mut response = if first {
            Reasoning::with_tools(
                "",
                vec![ToolCall::new("call", "Work", serde_json::json!({}))],
            )
        } else {
            Reasoning::with_answer("", "done")
        };
        response.usage = Some(peri_model::TokenUsage {
            input_tokens: if first { 109_000 } else { 1_000 },
            output_tokens: 100,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
        Ok(response)
    }
}

struct WorkTool(Arc<parking_lot::Mutex<Vec<&'static str>>>);

#[async_trait::async_trait]
impl BaseTool for WorkTool {
    fn name(&self) -> &str {
        "Work"
    }
    fn description(&self) -> &str {
        "Complete one work item"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    async fn invoke(
        &self,
        _: serde_json::Value,
        _: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        self.0.lock().push("tool");
        Ok("work completed".into())
    }
}

#[derive(Default)]
struct SummaryModel {
    paused: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    failures: usize,
    calls: AtomicUsize,
    order: Arc<parking_lot::Mutex<Vec<&'static str>>>,
    cancel: Option<Arc<CancellationToken>>,
    requests: parking_lot::Mutex<Vec<ModelRequest>>,
}

#[async_trait::async_trait]
impl peri_model::Model for SummaryModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    async fn stream(
        &self,
        _: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelStream> {
        unreachable!("摘要只使用 complete")
    }
    async fn complete(
        &self,
        request: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelResponse> {
        self.order.lock().push("summary");
        self.requests.lock().push(request);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if self.paused.load(Ordering::SeqCst) {
            self.release.notified().await;
        }
        if let Some(cancel) = &self.cancel {
            if call == 1 {
                cancel.cancel();
                std::future::pending::<()>().await;
            }
        }
        ModelResponse::try_new(
            ModelMessage::assistant_text(if call < self.failures {
                "<analysis>no usable summary</analysis>"
            } else {
                "<summary>RECOVERED: work completed; continue the task.</summary>"
            }),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )
    }
}

async fn make_scenario(
    failures: usize,
    cancel_retry: bool,
) -> (
    TestSession,
    StageContext,
    Arc<LoopModel>,
    Arc<SummaryModel>,
    EventHandles,
) {
    let bound = TestSession::open().await;
    let session = bound.session("/tmp/compact-retry", FrozenContext::builder().build());
    let order = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let model = Arc::new(LoopModel {
        requests: Default::default(),
        order: order.clone(),
    });
    let turn = session.start_turn();
    let summary = Arc::new(SummaryModel {
        failures,
        order: order.clone(),
        cancel: cancel_retry.then(|| turn.cancel_token.clone()),
        ..Default::default()
    });
    let (bus, handles) = EventBus::new(Default::default());
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_llm(model.clone())
        .with_compact_llm(summary.clone())
        .with_context_budget(ContextBudget::new(100_000))
        .with_compact_config(CompactConfig::default())
        .with_tools(Arc::new(parking_lot::RwLock::new(
            std::collections::BTreeMap::from([(
                "Work".into(),
                Arc::new(WorkTool(order)) as Arc<dyn BaseTool>,
            )]),
        )))
        .with_event_bus(Arc::new(bus))
        .build();
    ctx.session
        .queue
        .push_async(QueuedMessage::prompt(
            MessageSource::UserInput,
            BaseMessage::human("original task"),
        ))
        .await;
    (bound, ctx, model, summary, handles)
}

/// [回归测试] 109% 时首轮空摘要，必须在下一次 Reason 前于同一次 Full 内重新生成成功。
#[tokio::test]
async fn test_compact_retry_recovers_inside_tool_loop() {
    let (bound, ctx, model, summary, mut handles) = make_scenario(1, false).await;
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(
        *model.order.lock(),
        ["reason", "tool", "summary", "summary", "reason"],
        "恢复发生在同一次 Full 内，不产生第二次 Full 重试"
    );
    assert_eq!(summary.calls.load(Ordering::SeqCst), 2);
    assert!(model.requests.lock()[1]
        .iter()
        .any(|message| message.content().contains("RECOVERED")));
    {
        let requests = summary.requests.lock();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[1].messages.iter().all(|message| !matches!(
                message,
                ModelMessage::Assistant { content, .. } if content.is_empty()
            )),
            "重新生成不得回填空 assistant"
        );
        assert!(serde_json::to_string(&requests[1])
            .expect("to_string must accept this test fixture representation")
            .contains("original task"));
    }
    assert_eq!(
        std::iter::from_fn(|| handles.try_observe())
            .filter(|e| matches!(e, ObserveEvent::MessagesCompacted { .. }))
            .count(),
        1
    );
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let snapshot = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    // 热态已释放被排除的旧工作（收缩），因此按持久化事实核对「成功摘要替换旧工作」：
    // 摘要（含 CONTINUATION_HINT）之前的历史必须全部带 excluded；摘要与其后的新工作
    // 不在本次压缩范围内，不得被标记。
    let summary_index = snapshot
        .payloads
        .iter()
        .position(|payload| {
            payload.as_message().is_some_and(|message| {
                message
                    .content()
                    .contains(crate::agent::compact_v2::CONTINUATION_HINT)
            })
        })
        .expect("持久化历史必须包含 continuation 摘要");
    assert!(summary_index > 0, "摘要之前必须有被替换的旧工作");
    for payload in &snapshot.payloads[..summary_index] {
        assert!(
            snapshot
                .flags
                .get(&payload.id())
                .is_some_and(|flags| flags.excluded),
            "成功摘要之前的历史必须在持久化事实中被排除（{:?}）",
            payload.id()
        );
    }
    assert!(
        transcript
            .entries()
            .iter()
            .all(|entry| !transcript.flags(entry.id()).excluded),
        "收缩后热态不得残留被排除条目"
    );
}

/// [回归测试] 连续空摘要不得静默禁用 Compact 并继续发送超预算请求。
#[tokio::test]
async fn test_compact_retry_exhaustion_stops_before_next_reason() {
    let (_bound, ctx, model, summary, mut handles) = make_scenario(usize::MAX, false).await;
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
    let LoopResult::Error(error) = result else {
        panic!("压缩失败必须显式终止：{result:?}");
    };
    assert!(
        matches!(
            error,
            AgentError::CompactRecoveryExhausted {
                attempts: 2,
                last_reason: crate::error::SummaryRecoveryReason::EmptyResponse,
            }
        ),
        "高压下恢复耗尽必须带真实次数与原因终止：{error}"
    );
    assert_eq!(
        summary.calls.load(Ordering::SeqCst),
        2,
        "空响应只允许一次重新生成，不与外层重试相乘"
    );
    assert_eq!(model.requests.lock().len(), 1);
    assert!(ctx
        .session
        .transcript
        .read()
        .visible_messages()
        .iter()
        .any(|m| m.content() == "original task"));
    let events: Vec<_> = std::iter::from_fn(|| handles.try_observe()).collect();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, ObserveEvent::CompactEnded { .. }))
            .count(),
        1
    );
    assert!(!events
        .iter()
        .any(|e| matches!(e, ObserveEvent::MessagesCompacted { .. })));
}

/// [回归测试] 同阶段摘要重试必须继续响应用户取消。
#[tokio::test]
async fn test_compact_retry_cancel_stops_before_next_reason() {
    let (_bound, ctx, model, summary, _) = make_scenario(usize::MAX, true).await;
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
    assert!(matches!(result, LoopResult::Interrupted), "{result:?}");
    assert_eq!(summary.calls.load(Ordering::SeqCst), 2);
    assert_eq!(model.requests.lock().len(), 1);
    assert!(!ctx.session.transcript.read().visible_messages().is_empty());
}

/// [回归测试] 已达失败上限的高压状态不能经 Skipped 继续进入 Reason。
#[tokio::test]
async fn test_compact_retry_existing_failure_limit_is_terminal() {
    let (_bound, ctx, model, summary, _) = make_scenario(0, false).await;
    ctx.compact
        .compact_consecutive_failures
        .store(3, Ordering::Relaxed);
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 109_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    let result = crate::agent::stages::run_react_loop(ctx, 10).await;
    assert!(
        matches!(
            result,
            LoopResult::Error(AgentError::CompactRetriesExhausted {
                attempts: 3,
                context_tokens: 109_000,
                context_window: 100_000,
            })
        ),
        "{result:?}"
    );
    assert_eq!(summary.calls.load(Ordering::SeqCst), 0);
    assert!(model.requests.lock().is_empty());
}

fn soft_pressure(ctx: &mut StageContext, enabled: bool) {
    ctx.compact.compact_config = Some(CompactConfig {
        async_compact_enabled: enabled,
        ..Default::default()
    });
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old instruction"));
    report_pressure(ctx, 80_000);
}

async fn compact_step(ctx: &StageContext) -> bool {
    super::run_compact(crate::agent::stages::CompactInput {
        context: ctx.clone(),
        has_tool_calls: false,
    })
    .await
    .expect("compact boundary")
    .compacted
}

#[tokio::test]
async fn async_compact_slot_keeps_reason_live_and_preserves_tail_on_reload() {
    let (bound, mut ctx, model, summary, mut events) = make_scenario(0, false).await;
    soft_pressure(&mut ctx, true);
    summary.paused.store(true, Ordering::SeqCst);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        assert!(!compact_step(&ctx).await);
        summary.entered.notified().await;
        assert!(!compact_step(&ctx).await);
        assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
        let pending = bound
            .resources
            .load_session_snapshot(&bound.thread_id)
            .await
            .expect("read persisted snapshot");
        assert_eq!(pending.payloads.len(), 2);
        let slot = pending.payloads[1].id();
        assert!(pending.flags[&slot].excluded);
        assert!(pending.payloads[1]
            .as_message()
            .is_some_and(|m| m.content().is_empty()));
        let before = bound
            .resources
            .load_active_snapshot(&bound.thread_id)
            .await
            .expect("read persisted snapshot");
        assert_eq!(before.payloads.len(), 1);
        let reason = || {
            crate::agent::stages::reason::run_reason(crate::agent::stages::ReasonInput {
                context: ctx.clone(),
                has_tool_calls: false,
            })
        };
        let _ = reason()
            .await
            .expect("Reason must not wait for a speculative summary");
        assert!(model.requests.lock()[0].iter().all(|m| m.id() != slot));
        let tail = ctx
            .session
            .transcript
            .write()
            .append(BaseMessage::human("do not commit"));
        summary.release.notify_one();
        while !compact_step(&ctx).await {
            tokio::task::yield_now().await;
        }
        // The post-slot instruction was not covered by this summary. Its next
        // request must not spend the same-work Full recovery allowance.
        assert!(ctx
            .compact
            .budget_recovery
            .lock()
            .begin_request(false, Some(tail))
            .is_none());
        let _ = reason().await.expect("Reason after activation");
        let active = bound
            .resources
            .load_active_snapshot(&bound.thread_id)
            .await
            .expect("read persisted snapshot");
        let ids: Vec<_> = active.payloads.iter().map(|p| p.id()).collect();
        assert_eq!(ids, [slot, tail]);
        assert!(active.payloads[0]
            .as_message()
            .is_some_and(|m| m.content().contains("RECOVERED")));
        let requests = model.requests.lock();
        let after = &requests[1];
        assert_eq!(after.iter().filter(|m| m.id() == slot).count(), 1);
        assert_eq!(after.iter().filter(|m| m.id() == tail).count(), 1);
        assert!(
            after.iter().position(|m| m.id() == slot) < after.iter().position(|m| m.id() == tail)
        );
        assert!(!after
            .iter()
            .any(|m| m.content().contains("old instruction")));
        assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            std::iter::from_fn(|| events.try_observe())
                .filter(|event| matches!(event, ObserveEvent::MessagesCompacted { .. }))
                .count(),
            1
        );
    })
    .await
    .expect("background work must not block the foreground");
}

#[tokio::test]
async fn async_compact_off_and_shadow_do_not_reserve() {
    for enabled in [false, true] {
        let (bound, mut ctx, _, summary, _) = make_scenario(0, false).await;
        soft_pressure(&mut ctx, enabled);
        ctx.compact
            .compact_config
            .as_mut()
            .expect("config")
            .shadow_mode_enabled = enabled;
        assert!(!compact_step(&ctx).await);
        let transcript = std::mem::take(&mut *ctx.session.transcript.write());
        transcript.flush_persistence().await.expect("flush history");
        let snapshot = bound
            .resources
            .load_session_snapshot(&bound.thread_id)
            .await
            .expect("read persisted snapshot");
        assert_eq!(snapshot.payloads.len(), 1);
        assert_eq!(summary.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn async_compact_rejects_an_edited_prefix() {
    let (_bound, mut ctx, _, summary, _) = make_scenario(0, false).await;
    soft_pressure(&mut ctx, true);
    summary.paused.store(true, Ordering::SeqCst);
    assert!(!compact_step(&ctx).await);
    let first = ctx.session.transcript.read().entries()[0].id();
    ctx.session
        .transcript
        .write()
        .replace_by_id(BaseMessage::human("new instruction").with_message_id(first));
    summary.release.notify_one();
    assert!(!compact_step(&ctx).await);
    let transcript = ctx.session.transcript.read();
    assert_eq!(
        transcript.visible_messages()[0].content(),
        "new instruction"
    );
    assert!(!transcript.full_compaction_committed());
}

#[tokio::test]
async fn async_compact_slot_transaction_rolls_back_and_rejects_replay() {
    use crate::messages::MessageId;
    use crate::thread::CompactionChange;
    use peri_acp_types::store::MessageFlags;

    let bound = TestSession::open().await;
    let mut transcript = crate::session::MessageTranscript::new()
        .with_persistence(bound.resources(), bound.thread_id());
    let slot = MessageId::new();
    transcript
        .reserve_compact_slot(slot)
        .await
        .expect("reserve slot");
    let summary = BaseMessage::human("ready").with_message_id(slot);
    let mut change = CompactionChange {
        appended_messages: Vec::new(),
        flag_updates: vec![
            (slot, MessageFlags::default()),
            (MessageId::new(), MessageFlags::default()),
        ],
    };
    let writer = bound.resources.compact_slots().expect("SQLite slots");
    assert!(writer
        .activate(&bound.thread_id, &summary, &change)
        .await
        .is_err());
    let old = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("read persisted snapshot");
    assert!(old.flags[&slot].excluded);
    assert!(old.payloads[0]
        .as_message()
        .is_some_and(|m| m.content().is_empty()));
    change.flag_updates.pop();
    writer
        .activate(&bound.thread_id, &summary, &change)
        .await
        .expect("activate exactly once");
    assert!(writer
        .activate(&bound.thread_id, &summary, &change)
        .await
        .is_err());
}

#[tokio::test]
async fn async_compact_turn_exit_leaves_original_history_active() {
    let (bound, mut ctx, _, summary, _) = make_scenario(0, false).await;
    soft_pressure(&mut ctx, true);
    summary.paused.store(true, Ordering::SeqCst);
    let guard = ctx.compact.pending_compact.turn_guard();
    assert!(!compact_step(&ctx).await);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        summary.entered.notified(),
    )
    .await
    .expect("started background summary");
    drop(guard);
    summary.release.notify_one();
    tokio::task::yield_now().await;
    assert!(!compact_step(&ctx).await);
    let active = bound
        .resources
        .load_active_snapshot(&bound.thread_id)
        .await
        .expect("reload after cancellation");
    assert_eq!(active.payloads.len(), 1);
    assert_eq!(
        active.payloads[0].as_message().expect("original").content(),
        "old instruction"
    );
}

fn report_pressure(ctx: &StageContext, input_tokens: u32) {
    let usage = peri_model::TokenUsage {
        input_tokens,
        output_tokens: 0,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: None,
    };
    ctx.compact.token_tracker.write().accumulate(&usage);
}

#[tokio::test]
async fn async_compact_bypasses_profitable_micro_at_both_thresholds() {
    use crate::agent::events::CompactStrategy;

    // Same closed, exposed and recomputable fixture as the positive Micro test.
    for hard in [false, true] {
        let (mut ctx, mut events) = super::tests::make_context_with_observe();
        super::tests::append_compactable_history(&ctx);
        let _bound = super::tests::confirm_fixture_exposure(&ctx).await;
        let summary = Arc::new(SummaryModel::default());
        summary.paused.store(!hard, Ordering::SeqCst);
        ctx.compact.compact_llm = Some(summary.clone());
        ctx.compact.context_budget = Some(ContextBudget::new(200_000));
        ctx.compact.compact_config = Some(CompactConfig {
            async_compact_enabled: true,
            micro_compact_stale_steps: 1,
            ..Default::default()
        });
        report_pressure(&ctx, 149_999);
        assert!(!compact_step(&ctx).await);
        assert_eq!(ctx.session.transcript.read().entries().len(), 24);
        report_pressure(&ctx, if hard { 190_000 } else { 150_000 });
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            assert_eq!(compact_step(&ctx).await, hard);
            summary.entered.notified().await;
        })
        .await
        .expect("soft pressure starts a worker, hard pressure runs Full");
        assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
        let transcript = ctx.session.transcript.read();
        assert_eq!(
            transcript.visible_messages().len(),
            if hard { 1 } else { 24 }
        );
        assert_eq!(transcript.full_compaction_committed(), hard);
        assert!(transcript
            .entries()
            .iter()
            .all(|entry| !transcript.flags(entry.id()).truncated));
        let starts: Vec<_> = std::iter::from_fn(|| events.try_observe())
            .filter_map(|event| match event {
                ObserveEvent::CompactStarted { strategy, .. } => Some(strategy),
                _ => None,
            })
            .collect();
        assert_eq!(starts, [CompactStrategy::Full]);
        summary.release.notify_one();
    }
}

#[tokio::test]
async fn async_compact_failure_preserves_the_only_foreground_attempt() {
    use crate::agent::compact_v2::CompactOutcome;

    for consume_below_limit in [true, false] {
        let (_bound, mut ctx, _, summary, mut events) = make_scenario(2, false).await;
        soft_pressure(&mut ctx, true);
        let config = ctx.compact.compact_config.as_mut().expect("config");
        config.max_consecutive_failures = 1;
        assert!(!compact_step(&ctx).await);
        if consume_below_limit {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    tokio::task::yield_now().await;
                    assert!(!compact_step(&ctx).await);
                    if std::iter::from_fn(|| events.try_observe()).any(|event| {
                        matches!(
                            event,
                            ObserveEvent::CompactEnded {
                                outcome: CompactOutcome::FullFailed,
                                ..
                            }
                        )
                    }) {
                        break;
                    }
                }
            })
            .await
            .expect("observe optional worker failure");
            assert_eq!(
                ctx.compact
                    .compact_consecutive_failures
                    .load(Ordering::Relaxed),
                0
            );
            report_pressure(&ctx, 87_000);
            assert!(!compact_step(&ctx).await);
            assert_eq!(ctx.session.transcript.read().entries().len(), 2);
        }
        report_pressure(&ctx, 95_000);
        assert!(compact_step(&ctx).await);
        assert_eq!(summary.calls.load(Ordering::SeqCst), 3);
        let transcript = ctx.session.transcript.read();
        assert_eq!(transcript.visible_messages().len(), 1);
        assert!(transcript.visible_messages()[0]
            .content()
            .contains("RECOVERED"));
    }
}
