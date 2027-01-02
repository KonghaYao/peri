//! 异步任务的发布、重载、受阻请求重入和停止。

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

pub(super) struct LoopModel {
    pub(super) requests: parking_lot::Mutex<Vec<Vec<BaseMessage>>>,
    order: Arc<parking_lot::Mutex<Vec<&'static str>>>,
    fixed_prompt_tokens: u64,
}

#[async_trait::async_trait]
impl ReactLLM for LoopModel {
    fn estimate_request_tokens(&self, messages: &[BaseMessage], tools: &[&dyn BaseTool]) -> u64 {
        crate::agent::token::estimate_request_tokens(messages, tools)
            .saturating_add(self.fixed_prompt_tokens)
    }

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
            input_tokens: 1_000u32
                .saturating_add(u32::try_from(self.fixed_prompt_tokens).unwrap_or(u32::MAX)),
            output_tokens: 100,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
        Ok(response)
    }
}

pub(super) struct WorkTool(pub(super) Arc<parking_lot::Mutex<Vec<&'static str>>>);

#[async_trait::async_trait]
impl BaseTool for WorkTool {
    fn name(&self) -> &str {
        "Work"
    }
    fn description(&self) -> &str {
        "Complete one work item"
    }
    fn context_retention(&self) -> crate::tools::ContextRetention {
        crate::tools::ContextRetention::Recomputable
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
pub(super) struct SummaryModel {
    window: Option<u32>,
    pub(super) paused: std::sync::atomic::AtomicBool,
    pub(super) entered: tokio::sync::Notify,
    pub(super) release: tokio::sync::Notify,
    pub(super) completed: tokio::sync::Notify,
    failures: usize,
    pub(super) calls: AtomicUsize,
    /// 非零时生成接近该字符数的摘要，用于覆盖小窗口摘要预留。
    pub(super) summary_chars: AtomicUsize,
    /// 非零时声明对应的 provider 单次输出上限（0 = 未声明）。
    pub(super) output_limit: AtomicUsize,
    /// 非零时前 N 次摘要调用以 MaxTokens 截断返回未闭合草稿。
    pub(super) truncated_calls: AtomicUsize,
    order: Arc<parking_lot::Mutex<Vec<&'static str>>>,
    cancel: Option<Arc<CancellationToken>>,
    requests: parking_lot::Mutex<Vec<ModelRequest>>,
}

fn recovered_summary(chars: usize) -> String {
    const HEAD: &str = "<summary>RECOVERED: work completed; ";
    if chars == 0 {
        return format!("{HEAD}continue the task.</summary>");
    }
    let tail = " continue the task.</summary>";
    let padding = chars.saturating_sub(HEAD.len() + tail.len());
    format!("{HEAD}{}{tail}", "s".repeat(padding))
}

#[async_trait::async_trait]
impl peri_model::Model for SummaryModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    fn context_window(&self) -> Option<u32> {
        self.window
    }
    fn output_token_limit(&self) -> Option<u32> {
        let limit = self.output_limit.load(Ordering::SeqCst);
        (limit > 0).then_some(u32::try_from(limit).unwrap_or(u32::MAX))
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
        let truncated = self.truncated_calls.load(Ordering::SeqCst);
        let (text, stop_reason) = if call < self.failures {
            (
                "<analysis>no usable summary</analysis>".to_string(),
                peri_model::StopReason::EndTurn,
            )
        } else if call < truncated {
            (
                "<summary>PARTIAL draft without closing tag".to_string(),
                peri_model::StopReason::MaxTokens,
            )
        } else {
            (
                recovered_summary(self.summary_chars.load(Ordering::SeqCst)),
                peri_model::StopReason::EndTurn,
            )
        };
        let response =
            ModelResponse::try_new(ModelMessage::assistant_text(text), stop_reason, None, None)?;
        self.completed.notify_one();
        Ok(response)
    }
}

pub(super) async fn make_scenario(
    failures: usize,
    cancel_retry: bool,
) -> (
    TestSession,
    StageContext,
    Arc<LoopModel>,
    Arc<SummaryModel>,
    EventHandles,
) {
    make_scenario_with_fixed_prompt(failures, cancel_retry, 0).await
}

pub(super) async fn make_scenario_with_fixed_prompt(
    failures: usize,
    cancel_retry: bool,
    fixed_prompt_tokens: u64,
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
        fixed_prompt_tokens,
    });
    let turn = session.start_attempt();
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
        .with_context_budget(ContextBudget::new(4_000))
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

async fn step(ctx: &StageContext) -> crate::error::AgentResult<bool> {
    super::run_compact(crate::agent::stages::CompactInput {
        context: ctx.clone(),
        has_tool_calls: false,
    })
    .await
    .map(|out| out.compacted)
}

async fn complete(ctx: &StageContext, model: &SummaryModel) {
    let mut signal = ctx
        .compact
        .pending_compact
        .completion()
        .expect("pending summary");
    model.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), signal.changed())
        .await
        .unwrap()
        .unwrap_err();
}

fn exchange(ctx: &StageContext) -> crate::messages::MessageId {
    let mut transcript = ctx.session.transcript.write();
    transcript.append(BaseMessage::human("read-only"));
    transcript.append(BaseMessage::ai_with_tool_calls(
        "",
        vec![crate::messages::ToolCallRequest::new(
            "old",
            "Work",
            serde_json::json!({}),
        )],
    ));
    let result = transcript.append(BaseMessage::tool_result(
        "old",
        "historical data ".repeat(500),
    ));
    let receipt = transcript
        .request_receipt(&transcript.visible_model_messages().unwrap())
        .unwrap();
    let mut ai = BaseMessage::ai("inspected");
    receipt.bind(&mut ai);
    transcript.append(ai);
    transcript.append(BaseMessage::ai_with_tool_calls(
        "",
        vec![crate::messages::ToolCallRequest::new(
            "new",
            "Work",
            serde_json::json!({}),
        )],
    ));
    transcript.append(BaseMessage::tool_result("new", "must be read first"));
    transcript.append(BaseMessage::human("new instruction"));
    result
}

#[tokio::test]
async fn running_job_is_reused_and_prefix_compaction_preserves_tail_and_rewind() {
    let (bound, mut ctx, main, worker, mut events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(3_000));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .compact_user_message_max_tokens = 200;
    let old_user = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("old instruction"));
    let archived = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("x".repeat(8_000)));
    let tail_user = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("keep this tail"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 2_700,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert!(
        !step(&ctx).await.unwrap(),
        "a pending proportional compact must not backpressure the next request"
    );
    let appended = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("arrived during summary"));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    let request = serde_json::to_string(&worker.requests.lock()[0]).unwrap();
    assert!(request.contains("old instruction"));
    assert!(!request.contains("keep this tail"));
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    assert!(main.requests.lock().is_empty());
    let summary_id = {
        let history = ctx.session.transcript.read();
        let messages = history.visible_messages();
        assert_eq!(messages.len(), 3, "{messages:?}");
        assert!(messages[0]
            .content()
            .contains(crate::agent::compact_v2::CONTINUATION_HINT));
        assert!(messages[0].content().contains("RECOVERED"));
        assert_eq!(messages[1].id(), tail_user);
        assert_eq!(messages[2].id(), appended);
        messages[0].id()
    };
    let visible_ids = {
        let history = ctx.session.transcript.read();
        history
            .visible_messages()
            .iter()
            .map(|message| message.id())
            .collect::<Vec<_>>()
    };
    let cold = bound
        .resources
        .load_active_snapshot(&bound.thread_id)
        .await
        .unwrap();
    assert_eq!(
        cold.payloads.iter().map(|m| m.id()).collect::<Vec<_>>(),
        visible_ids
    );
    let all = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .unwrap();
    assert_eq!(all.flags[&archived].superseded_by(), Some(summary_id));
    assert_eq!(all.flags[&old_user].superseded_by(), Some(summary_id));
    assert!(all.payloads.iter().any(|payload| payload.id() == archived));
    let mut history = std::mem::take(&mut *ctx.session.transcript.write());
    history.rewind_to(tail_user).await.unwrap();
    assert!(history.get(archived).is_some());
    assert!(!history.is_excluded(archived));
    assert!(!history.is_excluded(old_user));
    assert!(history.get(summary_id).is_none());
    *ctx.session.transcript.write() = history;
    assert_eq!(
        std::iter::from_fn(|| events.try_observe())
            .filter(|event| matches!(event, ObserveEvent::MessagesCompacted { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn same_id_content_change_or_explicit_rewind_discards_a_job() {
    for rewind in [true, false] {
        let (_bound, mut ctx, _, worker, _) = make_scenario(0, false).await;
        ctx.compact
            .compact_config
            .as_mut()
            .unwrap()
            .async_compact_threshold = 0.;
        let old = exchange(&ctx);
        worker.paused.store(true, Ordering::SeqCst);
        assert!(!step(&ctx).await.unwrap());
        tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
            .await
            .unwrap();
        if rewind {
            ctx.compact.pending_compact.cancel();
            assert!(ctx.compact.pending_compact.completion().is_none());
        } else {
            ctx.session
                .transcript
                .write()
                .replace_by_id(BaseMessage::tool_result("old", "corrected").with_message_id(old));
            complete(&ctx, &worker).await;
            assert!(!step(&ctx).await.unwrap());
        }
        assert!(ctx.session.transcript.read().get(old).is_some());
        assert_eq!(ctx.session.transcript.read().visible_messages().len(), 7);
    }
}

#[tokio::test]
async fn over_window_yields_then_resumes_without_another_prompt() {
    let (_bound, ctx, main, worker, _) = make_scenario(1, false).await;
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("background ".repeat(2000)));
    let result = crate::agent::stages::run_react_loop(ctx, 8).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        2,
        "one empty generation and one bounded regeneration"
    );
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[0]
        .iter()
        .any(|m| m.content().contains("RECOVERED")));
    assert!(requests[0].iter().any(|m| m.content() == "original task"));
    assert!(requests[1].iter().any(|m| m.content() == "work completed"));
}

#[tokio::test]
async fn over_window_reasoning_turns_yield_to_compaction_instead_of_blocking() {
    use crate::messages::{ContentBlock, MessageContent, ToolCallRequest};
    let (_bound, ctx, main, worker, _) = make_scenario(0, false).await;
    {
        let mut history = ctx.session.transcript.write();
        history.append(BaseMessage::ai_with_tool_calls(
            MessageContent::Blocks(vec![ContentBlock::Reasoning {
                text: "inspect the generated data before summarizing".into(),
                signature: None,
            }]),
            vec![ToolCallRequest::new("call", "Work", serde_json::json!({}))],
        ));
        history.append(BaseMessage::tool_result(
            "call",
            "background ".repeat(2_000),
        ));
        let receipt = history
            .request_receipt(&history.visible_model_messages().unwrap())
            .unwrap();
        let mut consumer = BaseMessage::ai("inspected");
        receipt.bind(&mut consumer);
        history.append(consumer);
    }
    let result = crate::agent::stages::run_react_loop(ctx, 8).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert!(worker.calls.load(Ordering::SeqCst) >= 1);
    assert!(main
        .requests
        .lock()
        .first()
        .is_some_and(|request| request.iter().any(|m| m.content().contains("RECOVERED"))));
}

#[tokio::test]
async fn resident_budget_compacts_below_the_token_gain_floor() {
    let (_bound, mut ctx, _main, worker, _) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(200_000));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .max_resident_history_bytes = 1;
    exchange(&ctx);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .expect("resident budget must not wait for the token gain floor");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stop_during_yield_never_restarts_the_request_or_cancels_the_job() {
    let (_bound, ctx, main, worker, _) = make_scenario(0, false).await;
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("background ".repeat(2000)));
    worker.paused.store(true, Ordering::SeqCst);
    let run = tokio::spawn(crate::agent::stages::run_react_loop(ctx.clone(), 8));
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    ctx.session.turn.cancel_token.cancel();
    assert!(matches!(run.await.unwrap(), LoopResult::Interrupted));
    complete(&ctx, &worker).await;
    assert!(main.requests.lock().is_empty());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn protected_history_still_compacts_without_protection_rules() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    let big_user = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("large constraint ".repeat(2_000)));
    let tail_ai = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("eligible ".repeat(200)));
    ctx.compact.context_budget = Some(ContextBudget::new(4_000));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 3_700,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let history = ctx.session.transcript.read();
    let visible = history.visible_messages();
    assert_eq!(visible.len(), 2, "{visible:?}");
    assert!(visible[0].content().contains("RECOVERED"));
    assert_eq!(visible[1].id(), tail_ai);
    assert!(!visible.iter().any(|message| message.id() == big_user));
}

#[tokio::test]
async fn summary_failure_surfaces_recovery_error_without_killing_turn_and_can_retry() {
    let (_bound, ctx, main, worker, _) = make_scenario(usize::MAX, false).await;
    let id = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("large background ".repeat(2000)));
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 8).await;
    assert!(
        matches!(
            result,
            LoopResult::Error(AgentError::CompactRecoveryExhausted { .. })
        ),
        "summary failure must surface CompactRecoveryExhausted, not fatal LlmError: {result:?}"
    );
    assert!(main.requests.lock().is_empty());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    assert!(ctx.session.transcript.read().get(id).is_some());
    // The failed snapshot is not permanently rejected: an explicit retry may schedule again.
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    ctx.compact.pending_compact.cancel();
}

#[test]
fn only_completed_builtin_exchanges_can_leave_the_active_view() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    use peri_acp_types::tools::{ContextRetention, ToolExecutionEvidence, ToolExecutionStatus};
    let tools = Retention::from([("read".into(), ContextRetention::Recomputable)]);
    let config = CompactConfig::default();
    for status in [
        ToolExecutionStatus::Unknown,
        ToolExecutionStatus::Running,
        ToolExecutionStatus::RunningAfterTimeout,
        ToolExecutionStatus::Failed,
        ToolExecutionStatus::Cancelled,
        ToolExecutionStatus::TimedOut,
        ToolExecutionStatus::Completed,
    ] {
        let mut history = crate::session::MessageTranscript::new();
        history.append(BaseMessage::ai_with_tool_calls(
            "",
            vec![crate::messages::ToolCallRequest::new(
                "old",
                "Read",
                serde_json::json!({}),
            )],
        ));
        history.append(BaseMessage::tool_result_with_execution(
            "old",
            "historical data ".repeat(500),
            false,
            Some(ToolExecutionEvidence {
                status,
                exit_code: None,
                output_ref: None,
                output_truncated: false,
                task_id: None,
            }),
        ));
        let receipt = history
            .request_receipt(&history.visible_model_messages().unwrap())
            .unwrap();
        let mut ai = BaseMessage::ai("inspected");
        receipt.bind(&mut ai);
        history.append(ai);
        let candidate = Segment::capture(&history, &config, &tools, u64::MAX, 0, 0).unwrap();
        assert_eq!(
            candidate.is_some(),
            status == ToolExecutionStatus::Completed,
            "{status:?}"
        );
    }
}

#[test]
fn folder_creation_receipt_protects_the_whole_read_batch() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    use crate::messages::ToolCallRequest;
    use peri_acp_types::tools::ContextRetention;
    use serde_json::json;

    let tools: Retention = peri_acp_types::builtin_mcp::capability("workspace")
        .unwrap()
        .tools
        .iter()
        .map(|tool| (tool.model_name.to_lowercase(), tool.context_retention))
        .collect();
    let mut config = CompactConfig::default();
    // Configuration cannot weaken the binding's protection.
    config
        .tool_retention_map
        .insert("folder_operations".into(), ContextRetention::Recomputable);
    let mut history = crate::session::MessageTranscript::new();
    history.append(BaseMessage::ai_with_tool_calls(
        "",
        vec![
            ToolCallRequest::new(
                "a",
                "folder_operations",
                json!({"operation":"create", "folder_path":"/work/new"}),
            ),
            ToolCallRequest::new("b", "Read", json!({"file_path":"/work/file"})),
        ],
    ));
    let folder = history.append(BaseMessage::tool_result("a", "created /work/new"));
    let read = history.append(BaseMessage::tool_result("b", "file contents ".repeat(500)));
    let receipt = history
        .request_receipt(&history.visible_model_messages().unwrap())
        .unwrap();
    let mut ai = BaseMessage::ai("inspected");
    receipt.bind(&mut ai);
    history.append(ai);
    let protected = history.compact_protected_ids();
    assert!(!protected.contains(&folder) && !protected.contains(&read));
    assert!(Segment::capture(&history, &config, &tools, u64::MAX, 0, 0)
        .unwrap()
        .is_none());
}

#[test]
fn summary_must_shrink_the_exact_segment_and_cannot_cross_a_barrier() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    let mut history = crate::session::transcript::MessageTranscript::new();
    let config = CompactConfig::default();
    let tools = Retention::new();
    let first = history.append(BaseMessage::ai("x".repeat(8000)));
    let barrier = history.append(BaseMessage::human("active constraint"));
    history.append(BaseMessage::ai("y".repeat(5000)));
    let (segment, messages) = Segment::capture(&history, &config, &tools, u64::MAX, 0, 0)
        .unwrap()
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id(), first);
    for invalid in ["", "  ", &"z".repeat(8000)] {
        assert!(segment.prepare(&history, &config, &tools, invalid).is_err());
    }
    assert!(segment
        .prepare(&history, &config, &tools, "shorter")
        .is_ok());
    history.replace_by_id(BaseMessage::human("revised constraint").with_message_id(barrier));
    assert!(segment
        .prepare(&history, &config, &tools, "shorter")
        .is_err());
    assert_eq!(history.visible_messages().len(), 3);
}

#[test]
fn reasoning_blocks_do_not_exclude_a_recomputable_exchange_from_selection() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    use crate::messages::{ContentBlock, MessageContent, ToolCallRequest};
    let mut history = crate::session::transcript::MessageTranscript::new();
    let config = CompactConfig::default();
    let mut tools = Retention::new();
    tools.insert("work".into(), crate::tools::ContextRetention::Recomputable);
    let ai = history.append(BaseMessage::ai_with_tool_calls(
        MessageContent::Blocks(vec![ContentBlock::Reasoning {
            text: "consider the workspace before calling the tool".into(),
            signature: Some("signed-thinking".into()),
        }]),
        vec![ToolCallRequest::new("call", "Work", serde_json::json!({}))],
    ));
    let result = history.append(BaseMessage::tool_result(
        "call",
        "historical data ".repeat(500),
    ));
    let receipt = history
        .request_receipt(&history.visible_model_messages().unwrap())
        .unwrap();
    let mut consumer = BaseMessage::ai_with_tool_calls(
        "inspected",
        vec![ToolCallRequest::new(
            "pending",
            "Work",
            serde_json::json!({}),
        )],
    );
    receipt.bind(&mut consumer);
    history.append(consumer);
    let (_, messages) = Segment::capture(&history, &config, &tools, u64::MAX, 0, 0)
        .unwrap()
        .expect("a completed recomputable exchange with thinking content is selectable");
    assert_eq!(
        messages.iter().map(BaseMessage::id).collect::<Vec<_>>(),
        [ai, result]
    );
}

#[test]
fn side_effect_receipts_require_typed_terminal_evidence() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    use crate::messages::ToolCallRequest;
    use crate::tools::{ContextRetention, ToolExecutionEvidence, ToolExecutionStatus};
    for (execution, selectable) in [
        (None, false),
        (Some(ToolExecutionStatus::Running), false),
        (Some(ToolExecutionStatus::RunningAfterTimeout), false),
        (Some(ToolExecutionStatus::Completed), true),
        (Some(ToolExecutionStatus::Failed), true),
    ] {
        let mut history = crate::session::transcript::MessageTranscript::new();
        let config = CompactConfig::default();
        let tools = Retention::from([("bash".into(), ContextRetention::SideEffectReceipt)]);
        history.append(BaseMessage::ai_with_tool_calls(
            "",
            vec![ToolCallRequest::new("call", "Bash", serde_json::json!({}))],
        ));
        let evidence = execution.map(|status| ToolExecutionEvidence {
            status,
            exit_code: None,
            output_ref: None,
            output_truncated: false,
            task_id: None,
        });
        history.append(BaseMessage::tool_result_with_execution(
            "call",
            "historical output ".repeat(500),
            false,
            evidence,
        ));
        let receipt = history
            .request_receipt(&history.visible_model_messages().unwrap())
            .unwrap();
        let mut consumer = BaseMessage::ai_with_tool_calls(
            "inspected",
            vec![ToolCallRequest::new(
                "pending",
                "Bash",
                serde_json::json!({}),
            )],
        );
        receipt.bind(&mut consumer);
        history.append(consumer);
        let captured = Segment::capture(&history, &config, &tools, u64::MAX, 0, 0).unwrap();
        assert_eq!(
            captured.is_some(),
            selectable,
            "execution status {execution:?}"
        );
    }
}

#[test]
fn configured_retention_only_adds_protection() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    use crate::messages::ToolCallRequest;
    use crate::tools::{ContextRetention, ToolExecutionEvidence, ToolExecutionStatus};
    let mut history = crate::session::transcript::MessageTranscript::new();
    let tools = Retention::from([("bash".into(), ContextRetention::SideEffectReceipt)]);
    history.append(BaseMessage::ai_with_tool_calls(
        "",
        vec![ToolCallRequest::new("call", "Bash", serde_json::json!({}))],
    ));
    history.append(BaseMessage::tool_result_with_execution(
        "call",
        "historical output ".repeat(500),
        false,
        Some(ToolExecutionEvidence {
            status: ToolExecutionStatus::Completed,
            exit_code: Some(0),
            output_ref: None,
            output_truncated: false,
            task_id: None,
        }),
    ));
    let receipt = history
        .request_receipt(&history.visible_model_messages().unwrap())
        .unwrap();
    let mut consumer = BaseMessage::ai_with_tool_calls(
        "inspected",
        vec![ToolCallRequest::new(
            "pending",
            "Bash",
            serde_json::json!({}),
        )],
    );
    receipt.bind(&mut consumer);
    history.append(consumer);
    let retained = |config: CompactConfig| {
        Segment::capture(&history, &config, &tools, u64::MAX, 0, 0)
            .unwrap()
            .is_some()
    };
    assert!(retained(CompactConfig::default()));
    let excluded = CompactConfig {
        excluded_tools: vec!["bash".into()],
        ..CompactConfig::default()
    };
    assert!(!retained(excluded));
    for policy in [
        ContextRetention::PreviewOnly,
        ContextRetention::Preserve,
        ContextRetention::Recomputable,
    ] {
        let mut configured = CompactConfig::default();
        configured.tool_retention_map.insert("bash".into(), policy);
        assert!(!retained(configured), "{policy:?}");
    }
    let mut same = CompactConfig::default();
    same.tool_retention_map
        .insert("bash".into(), ContextRetention::SideEffectReceipt);
    assert!(retained(same));
}

#[test]
fn proactive_gain_gate_and_later_window_protect_the_prompt_prefix() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    let config = CompactConfig::default();
    let tools = Retention::new();
    let mut history = crate::session::transcript::MessageTranscript::new();
    let early = history.append(BaseMessage::ai("a".repeat(4_000)));
    let barrier = history.append(BaseMessage::human("active constraint"));
    let late = history.append(BaseMessage::ai("b".repeat(4_000)));
    let (_, messages) = Segment::capture(&history, &config, &tools, u64::MAX, 0, 0)
        .unwrap()
        .unwrap();
    // Equal candidates keep the longer prefix byte-identical.
    assert_eq!(
        messages.iter().map(BaseMessage::id).collect::<Vec<_>>(),
        [late]
    );
    assert!(
        Segment::capture(&history, &config, &tools, u64::MAX, 0, u64::MAX)
            .unwrap()
            .is_none()
    );
    assert!(history.get(early).is_some());
    assert!(history.get(barrier).is_some());
}

#[tokio::test]
async fn an_append_at_the_commit_ack_boundary_survives_publication() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    use crate::session::test_resources::mock::MockSessionResources;
    use crate::session::MessageTranscript;
    use crate::thread::ThreadMeta;
    let store = MockSessionResources::new();
    let id = store
        .create_thread(ThreadMeta::new_at("/tmp", peri_time::now_wall()))
        .await
        .unwrap();
    let mut transcript = MessageTranscript::new().with_persistence(store.clone(), id.clone());
    let old = transcript.append(BaseMessage::ai("working notes ".repeat(300)));
    let config = CompactConfig::default();
    let tools = Retention::new();
    let (segment, _) = Segment::capture(&transcript, &config, &tools, u64::MAX, 0, 0)
        .unwrap()
        .unwrap();
    let shared = Arc::new(parking_lot::RwLock::new(transcript));
    let during_commit = Arc::clone(&shared);
    let appended = BaseMessage::human("keep the tail");
    let tail_id = appended.id();
    store.on_compaction_applied(move || {
        // Before the durable acknowledgement, the live view still exposes
        // the original segment and permits unrelated appends.
        let mut live = during_commit
            .try_write()
            .expect("no history lock across commit");
        assert!(live.get(old).is_some());
        live.append(appended.clone());
    });
    MessageTranscript::commit_async_compaction_lifecycle(&shared, |current| {
        segment.prepare(current, &config, &tools, "recovered notes")
    })
    .await
    .unwrap();
    let tx = shared.read().persist_tx_handle().unwrap();
    MessageTranscript::flush_via_tx(&tx).await.unwrap();
    let flags = store.load_message_flags(&id).await.unwrap();
    let all = store.load_payloads(&id).await.unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].id(), old);
    let live = shared.read();
    let active = live.visible_messages();
    assert_eq!(active.len(), 2);
    assert_eq!(flags[&old].superseded_by(), Some(active[0].id()));
    assert_eq!(active[1].id(), tail_id);
}

#[tokio::test]
async fn over_window_prefix_compaction_fits_without_another_step() {
    let (_bound, ctx, main, worker, _events) = make_scenario(0, false).await;
    {
        let mut history = ctx.session.transcript.write();
        history.append(BaseMessage::ai("x".repeat(20_000)));
        history.append(BaseMessage::human("do not cross"));
        history.append(BaseMessage::ai("y".repeat(20_000)));
    }
    let result = crate::agent::stages::run_react_loop(ctx, 2).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[0]
        .iter()
        .any(|message| message.content().contains("RECOVERED")));
}

#[tokio::test]
async fn prefix_boundary_keeps_tool_call_and_result_paired() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(100_000));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .compact_user_message_max_tokens = 50;
    let old_user = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("old prefix"));
    let call = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai_with_tool_calls(
            "",
            vec![crate::messages::ToolCallRequest::new(
                "c1",
                "Work",
                serde_json::json!({"arg": "a".repeat(400)}),
            )],
        ));
    let result = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::tool_result("c1", "ok"));
    let done = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("done"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 95_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let history = ctx.session.transcript.read();
    let visible = history.visible_messages();
    // The oversized exchange cannot fit the tail budget; the split advances
    // past the result so call and result leave the view together.
    assert_eq!(visible.len(), 2, "{visible:?}");
    assert!(visible[0].content().contains("RECOVERED"));
    assert_eq!(visible[1].id(), done);
    assert!(!visible.iter().any(|message| {
        message.id() == old_user || message.id() == call || message.id() == result
    }));
    assert!(history.get(call).is_none());
    assert!(history.get(result).is_none());
}

#[tokio::test]
async fn tool_exchange_within_tail_budget_stays_paired_in_tail() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(100_000));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .compact_user_message_max_tokens = 300;
    let old_big = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("p".repeat(4_000)));
    let call = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai_with_tool_calls(
            "",
            vec![crate::messages::ToolCallRequest::new(
                "c1",
                "Work",
                serde_json::json!({"arg": "a".repeat(400)}),
            )],
        ));
    let result = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::tool_result("c1", "ok"));
    let done = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("done"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 95_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let history = ctx.session.transcript.read();
    let visible = history.visible_messages();
    assert_eq!(visible.len(), 4, "{visible:?}");
    assert!(visible[0].content().contains("RECOVERED"));
    assert_eq!(visible[1].id(), call);
    assert_eq!(visible[2].id(), result);
    assert_eq!(visible[3].id(), done);
    assert!(!visible.iter().any(|message| message.id() == old_big));
}

#[tokio::test]
async fn repeated_final_projection_overflow_reuses_the_same_job_and_rejects_failed_retry() {
    let (_bound, ctx, main, worker, _) = make_scenario(usize::MAX, false).await;
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("notes ".repeat(800)));
    worker.paused.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        assert!(matches!(
            super::admit_final_request(&ctx, 4_100),
            Err(AgentError::CompactPending)
        ));
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    worker.paused.store(false, Ordering::SeqCst);
    complete(&ctx, &worker).await;
    assert!(
        matches!(
            step(&ctx).await,
            Err(AgentError::CompactRecoveryExhausted { .. })
        ),
        "over-window summary failure must surface an explicit error"
    );
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        2,
        "one initial generation and one bounded regeneration"
    );
    // Failure does not permanently reject the snapshot: a later overflow may retry once.
    assert!(matches!(
        super::admit_final_request(&ctx, 4_100),
        Err(AgentError::CompactPending)
    ));
    ctx.compact.pending_compact.cancel();
    assert!(main.requests.lock().is_empty());
}

#[tokio::test]
async fn over_window_without_compactable_history_is_explicit_error() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(512));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 1_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    assert!(matches!(
        step(&ctx).await,
        Err(AgentError::CompactBudgetUnrecovered { .. })
    ));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn failed_ranges_are_versioned_and_never_count_toward_required_savings() {
    use crate::agent::compact_v2::selection::{RejectedRanges, Retention, Segment};
    use crate::session::MessageTranscript;
    let mut history = MessageTranscript::new();
    let first = history.append(BaseMessage::ai("a".repeat(8_000)));
    history.append(BaseMessage::human("keep this barrier"));
    let second = history.append(BaseMessage::ai("b".repeat(4_000)));
    let mut rejected = RejectedRanges::default();
    let config = CompactConfig::default();
    let tools = Retention::new();
    let select = |history: &MessageTranscript, rejected: &RejectedRanges, saving| {
        Segment::capture_excluding(history, &config, &tools, u64::MAX, saving, rejected, 0).unwrap()
    };
    let (segment, messages) = select(&history, &rejected, 0).unwrap();
    assert_eq!(messages[0].id(), first);
    rejected.insert(&segment);
    assert!(select(&history, &rejected, 1_500).is_none());
    let (segment, messages) = select(&history, &rejected, 0).unwrap();
    assert_eq!(messages[0].id(), second);
    rejected.insert(&segment);
    assert!(select(&history, &rejected, 0).is_none());
    history.replace_by_id(BaseMessage::ai("c".repeat(8_000)).with_message_id(first));
    let (_, messages) = select(&history, &rejected, 1_500).unwrap();
    assert_eq!(messages[0].id(), first);
}

#[test]
fn proactive_gain_gate_counts_total_reclaimable_across_safe_runs() {
    use crate::agent::compact_v2::selection::{Retention, Segment};
    let config = CompactConfig::default();
    let tools = Retention::new();
    let mut history = crate::session::transcript::MessageTranscript::new();
    history.append(BaseMessage::ai("a".repeat(6_000)));
    history.append(BaseMessage::human("barrier"));
    let later = history.append(BaseMessage::ai("b".repeat(6_000)));
    let (_, messages) = Segment::capture(&history, &config, &tools, u64::MAX, 2_000, 0)
        .unwrap()
        .expect("separate safe runs collectively meet the work gain floor");
    assert_eq!(messages[0].id(), later);
    assert!(
        Segment::capture(&history, &config, &tools, u64::MAX, 4_000, 0)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn whole_prefix_replacement_drops_large_context_below_sixty_percent() {
    const WINDOW: u32 = 200_000;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    let old_user = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    let mut old_ai = Vec::new();
    for _ in 0..3 {
        old_ai.push(
            ctx.session
                .transcript
                .write()
                .append(BaseMessage::ai("p".repeat(80_000))),
        );
    }
    let tail = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("t".repeat(80_000)));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 190_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    let summary_request = serde_json::to_string(&worker.requests.lock()[0]).unwrap();
    assert!(summary_request.contains("pppppppp"));
    assert!(!summary_request.contains("tttttttt"));
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(after <= 120_000, "after={after}");
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 2, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert_eq!(visible[1].id(), tail);
        assert!(!visible
            .iter()
            .any(|message| message.id() == old_user || old_ai.contains(&message.id())));
    }
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn legacy_compact_keys_are_readable_and_prefix_compaction_replaces_history() {
    const WINDOW: u32 = 20_000;
    let config: CompactConfig = serde_json::from_str(
        r#"{"auto_compact_threshold":0.95,"auto_compact_target":0.40,"compact_user_message_max_tokens":100}"#,
    )
    .expect("legacy compact keys must stay readable");
    assert!((config.async_compact_threshold - 0.95).abs() < 0.001);
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    ctx.compact.compact_config = Some(config);
    let old = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("x".repeat(19_100)));
    let tail = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("tail"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 19_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 2, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert_eq!(visible[1].id(), tail);
        assert!(!visible.iter().any(|message| message.id() == old));
    }
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(after < 1_000, "after={after}");
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn tiny_history_compacts_without_minimum_gain_gate() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(4_000));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .async_compact_threshold = 0.0;
    let old = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("work"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 100,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let history = ctx.session.transcript.read();
    let visible = history.visible_messages();
    assert_eq!(visible.len(), 1, "{visible:?}");
    assert!(visible[0].content().contains("RECOVERED"));
    assert!(history.get(old).is_none());
}

#[tokio::test]
async fn async_compact_threshold_triggers_at_sixty_five_percent_and_caps_at_ninety_five() {
    const WINDOW: u32 = 200_000;
    for (input_tokens, configured_threshold, expect_job) in [
        (129_999u32, None, false),
        (130_000u32, None, true),
        (179_999u32, Some(0.9f64), false),
        (180_000u32, Some(0.9f64), true),
        (189_999u32, Some(1.0f64), false),
        (190_000u32, Some(1.0f64), true),
    ] {
        let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
        ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
        if let Some(threshold) = configured_threshold {
            ctx.compact
                .compact_config
                .as_mut()
                .unwrap()
                .async_compact_threshold = threshold;
        }
        ctx.session
            .transcript
            .write()
            .append(BaseMessage::ai("x".repeat(600_000)));
        ctx.compact
            .token_tracker
            .write()
            .accumulate(&peri_model::TokenUsage {
                input_tokens,
                output_tokens: 0,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
            });
        worker.paused.store(true, Ordering::SeqCst);
        assert!(!step(&ctx).await.unwrap());
        if expect_job {
            tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
                .await
                .expect("threshold crossing must schedule Async Compact");
            assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
            ctx.compact.pending_compact.cancel();
        } else {
            assert_eq!(worker.calls.load(Ordering::SeqCst), 0);
            assert!(!ctx.compact.pending_compact.is_running());
        }
    }
}

#[tokio::test]
async fn fragmented_history_prefix_compaction_drops_context_without_cascade() {
    const WINDOW: u32 = 20_000;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    {
        let mut history = ctx.session.transcript.write();
        for i in 0..7 {
            if i > 0 {
                history.append(BaseMessage::human(format!("barrier {i}")));
            }
            history.append(BaseMessage::ai("x".repeat(9_000)));
        }
    }
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 19_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(after < 12_000, "after={after}");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    for _ in 0..3 {
        assert!(!step(&ctx).await.unwrap());
        assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn resident_budget_replaces_prefix_without_chaining() {
    const WINDOW: u32 = 30_000;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    {
        let config = ctx.compact.compact_config.as_mut().unwrap();
        config.async_compact_threshold = 1.0;
        config.max_resident_history_bytes = 1;
    }
    let mut history_ids = Vec::new();
    {
        let mut history = ctx.session.transcript.write();
        for i in 0..5 {
            if i > 0 {
                history.append(BaseMessage::human(format!("barrier {i}")));
            }
            history_ids.push(history.append(BaseMessage::ai(format!("{i}").repeat(19_100))));
        }
    }
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 3, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert_eq!(visible[2].id(), history_ids[4]);
        assert!(!visible.iter().any(|message| message.id() == history_ids[0]));
    }
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(after < 9_000, "after={after}");
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn previous_summary_is_included_and_replaced_by_later_compaction() {
    let (bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(2_000));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .compact_user_message_max_tokens = 50;
    let old_summary = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human(format!(
            "{}\n\n<summary>old handoff</summary>",
            crate::agent::compact_v2::CONTINUATION_HINT,
        )));
    let work = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("work ".repeat(500)));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 1_900,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let first_summary_id = {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 1, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert!(history.get(old_summary).is_none());
        assert!(history.get(work).is_none());
        visible[0].id()
    };
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("next work ".repeat(500)));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 1_850,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    let second_request = serde_json::to_string(&worker.requests.lock()[1]).unwrap();
    assert!(second_request.contains("RECOVERED"));
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 1, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert_ne!(visible[0].id(), first_summary_id);
        assert!(history.get(first_summary_id).is_none());
    }
    let all = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .unwrap();
    let second_summary_id = all.flags.iter().find_map(|(id, flags)| {
        (flags.superseded_by().is_none() && !flags.excluded && *id != old_summary).then_some(*id)
    });
    assert!(second_summary_id.is_some());
    assert_eq!(
        all.flags[&first_summary_id].superseded_by(),
        second_summary_id
    );
}

#[tokio::test]
async fn fork_remaps_compact_references_and_keeps_original_bodies() {
    let (bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(3_000));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .compact_user_message_max_tokens = 200;
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old instruction"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("x".repeat(8_000)));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("keep this tail"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 2_700,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let snapshot = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .unwrap();
    let target = uuid::Uuid::now_v7().to_string();
    let remapped = peri_acp_types::store::history::remap_fork_history(
        &target,
        &snapshot.payloads,
        &snapshot.flags,
        crate::messages::MessageId::new,
    )
    .expect("fork remap must succeed");
    assert_eq!(remapped.payloads.len(), snapshot.payloads.len());
    let archived =
        remapped
            .payloads
            .iter()
            .find_map(|payload| match payload {
                peri_acp_types::store::PersistedPayload::Message(
                    message @ BaseMessage::Ai { .. },
                ) if message.content().starts_with("xxxx") => Some(payload.id()),
                _ => None,
            })
            .expect("original archived body remains in the fork");
    let flags = &remapped.flags[&archived];
    assert!(flags.excluded);
    let mapped_summary = flags.superseded_by().expect("superseded_by is remapped");
    assert!(remapped
        .payloads
        .iter()
        .any(|payload| payload.id() == mapped_summary));
    let summary_flags = remapped
        .flags
        .get(&mapped_summary)
        .expect("summary flags exist");
    let range = summary_flags
        .projection
        .as_ref()
        .and_then(|directive| directive.compact_range.as_ref())
        .expect("compact range is preserved");
    let (first, last) = range.source.expect("source endpoints are preserved");
    assert!(remapped
        .payloads
        .iter()
        .any(|payload| payload.id() == first));
    assert!(remapped.payloads.iter().any(|payload| payload.id() == last));
    assert!(range.after.is_none());
    let active = remapped.active_payloads();
    assert_eq!(active.len(), 2);
    assert_eq!(active[0].id(), mapped_summary);
    match &active[1] {
        peri_acp_types::store::PersistedPayload::Message(message) => {
            assert_eq!(message.content(), "keep this tail");
        }
        other => panic!("expected retained tail message, got {other:?}"),
    }
}

struct WindowLimitedSummaryModel {
    max_messages: usize,
    calls: AtomicUsize,
    seen_lengths: parking_lot::Mutex<Vec<usize>>,
    seen_texts: parking_lot::Mutex<Vec<String>>,
    always_overflow: bool,
}

#[async_trait::async_trait]
impl peri_model::Model for WindowLimitedSummaryModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    fn context_window(&self) -> Option<u32> {
        Some(100_000)
    }

    async fn stream(
        &self,
        _: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelStream> {
        unreachable!("summary only uses complete")
    }

    async fn complete(
        &self,
        request: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen_lengths.lock().push(request.messages.len());
        self.seen_texts
            .lock()
            .push(serde_json::to_string(&request.messages).unwrap_or_default());
        if self.always_overflow || request.messages.len() > self.max_messages {
            return Err(
                peri_model::ModelError::protocol(peri_model::ProtocolErrorKind::Provider)
                    .with_message("context window exceeded"),
            );
        }
        ModelResponse::try_new(
            ModelMessage::assistant_text("<summary>trimmed summary</summary>"),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )
    }
}

#[tokio::test]
async fn summary_request_trims_oldest_history_until_it_fits() {
    let model = WindowLimitedSummaryModel {
        max_messages: 4,
        calls: AtomicUsize::new(0),
        seen_lengths: parking_lot::Mutex::new(Vec::new()),
        seen_texts: parking_lot::Mutex::new(Vec::new()),
        always_overflow: false,
    };
    let messages = vec![
        BaseMessage::human("oldest message"),
        BaseMessage::ai("middle message"),
        BaseMessage::human("newest message"),
    ];
    let summary = crate::agent::compact_v2::generation::generate(
        messages,
        &model,
        &CompactConfig::default(),
        crate::agent::compact_v2::generation::SummaryWindow::default(),
    )
    .await
    .expect("trimming must let the summary request fit");
    assert!(summary.contains("trimmed summary"));
    let lengths = model.seen_lengths.lock().clone();
    assert!(lengths.len() > 1, "{lengths:?}");
    assert!(
        lengths.windows(2).all(|pair| pair[0] > pair[1]),
        "{lengths:?}"
    );
    assert_eq!(*lengths.last().unwrap(), 4);
    let texts = model.seen_texts.lock().clone();
    assert!(texts[0].contains("oldest message"));
    let last = texts.last().unwrap();
    assert!(last.contains("newest message"));
    assert!(!last.contains("oldest message"));
    assert_eq!(model.calls.load(Ordering::SeqCst), texts.len());
}

#[tokio::test]
async fn summary_request_returns_provider_error_when_trimming_exhausts_history() {
    let model = WindowLimitedSummaryModel {
        max_messages: 2,
        calls: AtomicUsize::new(0),
        seen_lengths: parking_lot::Mutex::new(Vec::new()),
        seen_texts: parking_lot::Mutex::new(Vec::new()),
        always_overflow: true,
    };
    let error = crate::agent::compact_v2::generation::generate(
        vec![BaseMessage::human("only history")],
        &model,
        &CompactConfig::default(),
        crate::agent::compact_v2::generation::SummaryWindow::default(),
    )
    .await
    .expect_err("no history remains after trimming");
    assert!(matches!(error, AgentError::ModelError(_)), "{error:?}");
    assert!(
        error.to_string().contains("context window exceeded"),
        "{error}"
    );
    let lengths = model.seen_lengths.lock().clone();
    assert!(lengths.len() >= 2, "{lengths:?}");
    assert!(
        lengths.windows(2).all(|pair| pair[0] > pair[1]),
        "{lengths:?}"
    );
    assert_eq!(*lengths.last().unwrap(), 3);
}

#[tokio::test]
async fn version_mismatch_discards_background_summary() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(3_000));
    let old = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("versioned"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 2_700,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    ctx.session
        .transcript
        .write()
        .replace_by_id(BaseMessage::human("versioned changed").with_message_id(old));
    complete(&ctx, &worker).await;
    assert!(!step(&ctx).await.unwrap());
    let history = ctx.session.transcript.read();
    assert!(history.get(old).is_some());
    assert!(!history.is_excluded(old));
    assert_eq!(history.visible_messages().len(), 1);
}

#[test]
fn active_own_reserved_bytes_excludes_inherited_and_excluded_entries() {
    use crate::session::MessageTranscript;
    let mut transcript =
        MessageTranscript::new().with_ancestor(vec![BaseMessage::ai("inherited ".repeat(2_000))]);
    let excluded = transcript.append(BaseMessage::ai("old ".repeat(2_000)));
    transcript.append(BaseMessage::human("active"));
    transcript.set_excluded(excluded, true);
    let active = transcript.active_own_reserved_bytes();
    assert!(active > 0);
    assert!(active < transcript.memory_snapshot().own_bytes.reserved);
    assert!(active < transcript.memory_snapshot().inherited_bytes.reserved);
}

#[tokio::test]
async fn version_mismatch_while_over_window_retries_once_from_current_snapshot() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(3_000));
    let old = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("versioned"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 2_900,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    ctx.session
        .transcript
        .write()
        .replace_by_id(BaseMessage::human("versioned changed").with_message_id(old));
    complete(&ctx, &worker).await;
    assert!(
        matches!(step(&ctx).await, Err(AgentError::CompactPending)),
        "a changed replaced prefix under over-window may reschedule once from the current snapshot"
    );
    wait_entered(&worker).await;
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let history = ctx.session.transcript.read();
    let visible = history.visible_messages();
    assert_eq!(visible.len(), 1, "{visible:?}");
    assert!(visible[0].content().contains("RECOVERED"));
    assert!(
        history.get(old).is_none(),
        "committed retry must release the replaced prefix payload"
    );
}

#[tokio::test]
async fn resident_budget_ignores_inherited_history_and_tracks_active_own_bytes() {
    use crate::session::MessageTranscript;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(200_000));
    {
        let config = ctx.compact.compact_config.as_mut().unwrap();
        config.async_compact_threshold = 0.95;
        config.max_resident_history_bytes = 1_024;
    }
    let mut transcript =
        MessageTranscript::new().with_ancestor(vec![BaseMessage::ai("inherited ".repeat(2_000))]);
    let excluded = transcript.append(BaseMessage::ai("old volatile ".repeat(2_000)));
    transcript.set_excluded(excluded, true);
    transcript.append(BaseMessage::human("active small"));
    assert!(transcript.active_own_reserved_bytes() < 1_024);
    assert!(
        transcript.active_own_reserved_bytes() < transcript.memory_snapshot().own_bytes.reserved
    );
    assert!(
        transcript.active_own_reserved_bytes()
            < transcript.memory_snapshot().inherited_bytes.reserved
    );
    *ctx.session.transcript.write() = transcript;
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 0);
    assert!(!ctx.compact.pending_compact.is_running());
}

fn append_parallel_tool_batch(
    ctx: &StageContext,
    calls: usize,
    payload: &str,
    prefix: &str,
) -> Vec<crate::messages::MessageId> {
    let requests = (0..calls)
        .map(|index| {
            crate::messages::ToolCallRequest::new(
                format!("{prefix}-{index}"),
                "Work",
                serde_json::json!({"index": index}),
            )
        })
        .collect();
    let mut ids = vec![ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai_with_tool_calls("", requests))];
    for index in 0..calls {
        ids.push(
            ctx.session
                .transcript
                .write()
                .append(BaseMessage::tool_result(
                    format!("{prefix}-{index}"),
                    payload,
                )),
        );
    }
    ids
}

#[tokio::test]
async fn single_turn_parallel_tool_batch_compacts_whole_prefix_on_32k() {
    let (_bound, mut ctx, _main, worker, mut events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(32_000));
    let user = ctx.session.transcript.write().append(BaseMessage::human(
        "read project files and fix inconsistencies",
    ));
    let mut ids = append_parallel_tool_batch(&ctx, 9, &"x".repeat(14_000), "read");
    ids.push(user);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let compacted = std::iter::from_fn(|| events.try_observe()).find_map(|event| match event {
        ObserveEvent::MessagesCompacted {
            affected_count,
            estimated_tokens_saved,
            ..
        } => Some((affected_count, estimated_tokens_saved)),
        _ => None,
    });
    let (affected, saved) = compacted.expect("compaction must publish MessagesCompacted");
    assert!(
        affected > 2,
        "affected={affected} must cover the whole prefix"
    );
    assert!(
        saved > 5_000,
        "saved={saved} must reclaim the large tool batch"
    );
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after < 32_000 * 65 / 100,
        "after={after} must fall below the 65% trigger"
    );
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 1, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert!(ids.iter().all(|id| history.get(*id).is_none()));
    }
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);

    // Only new growth above the threshold schedules the next compaction.
    let call = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai_with_tool_calls(
            "",
            vec![crate::messages::ToolCallRequest::new(
                "grow",
                "Work",
                serde_json::json!({"index": 0}),
            )],
        ));
    let result = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::tool_result("grow", "y".repeat(120_000)));
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 1, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert!(!visible
            .iter()
            .any(|message| message.id() == call || message.id() == result));
    }
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn single_turn_large_tool_batch_resumes_main_loop_on_32k() {
    let (_bound, mut ctx, main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(32_000));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("read project files"));
    append_parallel_tool_batch(&ctx, 9, &"x".repeat(14_000), "read");
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("compaction must converge without rescheduling forever");
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[0]
        .iter()
        .any(|message| message.content().contains("RECOVERED")));
    assert!(requests[0]
        .iter()
        .all(|message| !message.content().contains("xxxx")));
    assert!(requests[1]
        .iter()
        .any(|message| message.content().contains("work completed")));
}

#[tokio::test]
async fn settled_compaction_blocks_repeated_over_budget_scheduling() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(140));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .async_compact_threshold = 0.0;
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("keep"));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    assert!(matches!(
        step(&ctx).await,
        Err(AgentError::CompactBudgetUnrecovered { .. })
    ));
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after > 140 - 140 / 25,
        "after={after} should exceed available"
    );
    assert!(matches!(
        step(&ctx).await,
        Err(AgentError::CompactBudgetUnrecovered { .. })
    ));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    assert!(!ctx.compact.pending_compact.is_running());
    let estimate = ctx
        .compact
        .token_tracker
        .read()
        .local_request_estimate()
        .unwrap_or(after);
    assert!(matches!(
        super::admit_final_request(&ctx, estimate),
        Err(AgentError::CompactBudgetUnrecovered { .. })
    ));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn over_publish_still_over_with_strict_decline_schedules_one_more_reduction() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(3_000));
    worker.summary_chars.store(12_000, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old ".repeat(4_000)));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("big ".repeat(4_000)));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("tail note"));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    complete(&ctx, &worker).await;
    assert!(
        matches!(step(&ctx).await, Err(AgentError::CompactPending)),
        "strict token decline while still over budget may schedule one more reduction"
    );
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 2, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert_eq!(visible[1].content(), "tail note");
    }
    worker.summary_chars.store(2_000, Ordering::SeqCst);
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    let history = ctx.session.transcript.read();
    let visible = history.visible_messages();
    assert_eq!(visible.len(), 1, "{visible:?}");
    assert!(visible[0].content().contains("RECOVERED"));
}

#[tokio::test]
async fn over_window_stale_history_retry_is_bounded_to_one_reschedule() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(3_000));
    let old = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("versioned"));
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 2_900,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    wait_entered(&worker).await;
    ctx.session
        .transcript
        .write()
        .replace_by_id(BaseMessage::human("versioned one").with_message_id(old));
    complete(&ctx, &worker).await;
    assert!(
        matches!(step(&ctx).await, Err(AgentError::CompactPending)),
        "first stale over summary may reschedule once"
    );
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    ctx.session
        .transcript
        .write()
        .replace_by_id(BaseMessage::human("versioned two").with_message_id(old));
    complete(&ctx, &worker).await;
    assert!(
        matches!(step(&ctx).await, Err(AgentError::LlmError(message)) if message.contains("original history")),
        "second stale over summary must surface an explicit error"
    );
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    assert!(!ctx.compact.pending_compact.has_job());
    let history = ctx.session.transcript.read();
    assert!(history.get(old).is_some());
    assert!(!history.is_excluded(old));
    assert_eq!(history.visible_messages().len(), 1);
}

#[tokio::test]
async fn reserved_slot_id_collision_rejects_publication_without_touching_history() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(3_000));
    let old = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("old ".repeat(4_000)));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    wait_entered(&worker).await;
    let slot_id = ctx
        .compact
        .pending_compact
        .job_slot_id()
        .expect("background job reserves a slot id");
    let intruder = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("collision").with_message_id(slot_id));
    assert_eq!(intruder, slot_id);
    complete(&ctx, &worker).await;
    assert!(
        matches!(step(&ctx).await, Err(AgentError::LlmError(message)) if message.contains("already in use")),
        "an occupied slot id must reject the summary before commit"
    );
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    let history = ctx.session.transcript.read();
    assert!(history.get(old).is_some());
    assert!(!history.is_excluded(old));
    let visible = history.visible_messages();
    assert_eq!(visible.len(), 2, "{visible:?}");
    assert!(visible
        .iter()
        .all(|message| !message.content().contains("RECOVERED")));
}

#[tokio::test]
async fn multi_turn_history_on_200k_keeps_recent_exchange_and_compacts_prefix() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(200_000));
    let mut ids = Vec::new();
    for index in 0..6 {
        let call_id = format!("turn-{index}");
        let payload = char::from(b'a' + index as u8).to_string().repeat(60_000);
        ids.push(
            ctx.session
                .transcript
                .write()
                .append(BaseMessage::ai_with_tool_calls(
                    "",
                    vec![crate::messages::ToolCallRequest::new(
                        call_id.clone(),
                        "Work",
                        serde_json::json!({"index": index}),
                    )],
                )),
        );
        ids.push(
            ctx.session
                .transcript
                .write()
                .append(BaseMessage::tool_result(call_id, payload)),
        );
    }
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 185_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    let summary_request = serde_json::to_string(&worker.requests.lock()[0]).unwrap();
    assert!(summary_request.contains(&"a".repeat(100)));
    assert!(!summary_request.contains(&"f".repeat(100)));
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 3, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert_eq!(visible[1].id(), ids[10]);
        assert_eq!(visible[2].id(), ids[11]);
        assert!(history.get(ids[0]).is_none());
    }
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn lone_previous_summary_is_not_scheduled_for_compaction() {
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(32_000));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .async_compact_threshold = 0.0;
    let summary = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("previous summary body"));
    ctx.session.transcript.write().set_flags_projection(
        summary,
        crate::agent::compact_v2::MessageProjectionDirective {
            policy_version: crate::agent::compact_v2::PROJECTION_POLICY_VERSION,
            compact_range: Some(Box::new(peri_acp_types::projection::CompactRange {
                source: None,
                after: None,
                prior_receipts: Vec::new(),
            })),
            ..Default::default()
        },
    );
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 0);
    assert!(!ctx.compact.pending_compact.is_running());
}

#[tokio::test]
async fn default_threshold_compacts_at_sixty_five_percent_and_rearms_only_after_growth() {
    const WINDOW: u32 = 200_000;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    for _ in 0..4 {
        ctx.session
            .transcript
            .write()
            .append(BaseMessage::ai("a".repeat(120_000)));
    }
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 129_999,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        0,
        "129_999/200_000 is below the 65% trigger"
    );
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 130_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .expect("130_000/200_000 must trigger Async Compact at 65%");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after < 65_000,
        "after={after} must drop well below the 65% trigger (130_000)"
    );
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);

    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("z".repeat(600_000)));
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .expect("new growth back to 65% must re-arm compaction");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn small_window_fixed_prompt_above_threshold_compacts_at_ratio_threshold() {
    const WINDOW: u32 = 32_000;
    const FIXED_PROMPT: u64 = 22_000; // ~69% of 32k: frozen system prompt + tool definitions
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED_PROMPT).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    assert!(
        (CompactConfig::default().async_compact_threshold - 0.65).abs() < 0.001,
        "regression assumes the 65% default trigger"
    );
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("original task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("work ".repeat(400)));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    wait_entered(&worker).await;
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        1,
        "fixed prompt already exceeds the 65% threshold; ratio trigger must still fire"
    );
    assert!(
        !step(&ctx).await.unwrap(),
        "in-flight proportional compaction must not backpressure another check"
    );
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after >= 22_000,
        "after={after} includes the immutable fixed prompt"
    );
    assert!(
        after < 25_000,
        "after={after} must leave headroom under the hard budget instead of keeping a 6.4k tail"
    );
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 2, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
    }

    // 新增正增长重新激活比例触发，并再次压回阈值以下。
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("small follow-up"));
    assert!(!step(&ctx).await.unwrap());
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    assert!(
        !step(&ctx).await.unwrap(),
        "in-flight proportional compaction must not backpressure another check"
    );
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after < 25_000,
        "after={after} must drop below the ratio budget"
    );

    // Hard input budget: 32_000 - 32_000/25 = 30_720.
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("w".repeat(40_000)));
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 3);
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
}

#[tokio::test]
async fn small_window_fixed_prompt_main_turn_compacts_and_completes() {
    let (_bound, mut ctx, main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, 22_000).await;
    ctx.compact.context_budget = Some(ContextBudget::new(32_000));
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("32k fixed-prompt turn must not loop");
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        1,
        "one background slot covers the turn's fixed-prompt pressure sample"
    );
    assert_eq!(main.requests.lock().len(), 2);
}

#[tokio::test]
async fn parallel_tool_batch_on_32k_with_fixed_prompt_compacts_and_resumes() {
    let (_bound, mut ctx, main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, 22_000).await;
    ctx.compact.context_budget = Some(ContextBudget::new(32_000));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("read project files"));
    append_parallel_tool_batch(&ctx, 9, &"x".repeat(14_000), "read");
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("32k fixed-prompt compaction must converge without rescheduling forever");
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        2,
        "hard-cap compaction plus one ratio re-trigger from the new usage and tool growth"
    );
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after < 32_000 - 32_000 / 25,
        "after={after} must sit below the hard input budget"
    );
    assert!(
        after < 25_000,
        "after={after} must not retain a tail that immediately re-enters the hard budget"
    );
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[0]
        .iter()
        .any(|message| message.content().contains("RECOVERED")));
    assert!(requests[0]
        .iter()
        .all(|message| !message.content().contains("xxxx")));
    assert!(requests[1]
        .iter()
        .any(|message| message.content().contains("work completed")));
}

#[test]
fn sixty_four_k_tail_budget_reserves_summary_below_threshold() {
    let config = CompactConfig::default();
    let window = 64_000u32;
    let threshold = (f64::from(window) * config.effective_async_compact_threshold()).ceil() as u64;
    assert_eq!(threshold, 41_600);
    let tail_budget = crate::agent::compact_v2::handoff::tail_budget_tokens;
    // T49：摘要目标受窗口十分之一收紧（min(9,868, 6,400)=6,400），尾部预算
    // 再保留一个满额单步工具批（6,400）。available = 41,600 - 21,967 - 6,400 = 13,233；
    // tail = min(原公式 12,800, 13,233 - 6,400 = 6,833) = 6,833。
    assert_eq!(
        tail_budget(&config, Some(window), Some(61_440), 21_967),
        6_833
    );
    // fixed 22,000 → target 6,400，available 13,200，tail = 6,800。
    assert_eq!(
        tail_budget(&config, Some(window), Some(61_440), 22_000),
        6_800
    );
    assert_eq!(
        tail_budget(&config, Some(window), None, 21_967),
        6_833,
        "缺省 hard_cap 与摘要目标使用同一 window - window/25 口径"
    );
    assert_eq!(
        crate::agent::compact_v2::budget::single_step_tool_budget_tokens(Some(window)),
        6_400
    );
    for fixed in [21_967u64, 22_000, 25_000] {
        let tail = tail_budget(&config, Some(window), Some(61_440), fixed);
        let target = crate::agent::compact_v2::budget::SummaryWindow {
            context_window: Some(window),
            hard_cap_tokens: Some(61_440),
            fixed_prefix_tokens: fixed,
        }
        .summary_target_tokens(config.summary_max_tokens);
        let step = 6_400u64.min((threshold - fixed - u64::from(target)) / 2);
        assert!(
            (5_000..=6_833).contains(&tail),
            "fixed={fixed} tail={tail} must fit a bounded 6.4k single-step read batch"
        );
        assert!(tail >= step, "fixed={fixed} tail={tail} step={step}");
        assert!(
            fixed + u64::from(target) + tail <= threshold - step,
            "fixed={fixed} target={target} tail={tail} must satisfy after <= threshold - step"
        );
        // 实际摘要约 4k：基础估算距阈值仍 >=5k。
        let baseline = fixed + tail + 4_000;
        assert!(
            baseline <= threshold - 5_000,
            "fixed={fixed} tail={tail} baseline={baseline} must leave >=5k margin below {threshold}"
        );
    }
    assert_eq!(
        tail_budget(&config, Some(200_000), Some(192_000), 0),
        20_000,
        "200k window keeps the configured 20k tail budget"
    );
    assert_eq!(
        tail_budget(&config, Some(200_000), Some(192_000), 21_967),
        20_000,
        "200k fixed prefix still leaves the configured 20k tail budget"
    );
    // 32k: 硬顶 30,720 - 固定前缀 22,000 - 摘要目标 2,180 = available 6,540；
    // 单步 3,200；max 尾 = 3,340（原公式 4,540 被收紧）。
    let tail = tail_budget(&config, Some(32_000), Some(30_720), 22_000);
    assert_eq!(tail, 3_340);
    assert!(tail >= 3_200);
    assert_eq!(22_000 + 2_180 + tail, 30_720 - 3_200);
    // hard_cap 缺省时回落到 window - window/25。
    assert_eq!(tail_budget(&config, Some(32_000), None, 22_000), 3_340);
    // e2e 量级固定前缀 21,967：余量 8,753 / 4 = 2,188，available 6,565，
    // 尾预算 3,365（距硬顶 3,200 = 单步预算）。
    assert_eq!(
        tail_budget(&config, Some(32_000), Some(30_720), 21_967),
        3_365
    );
    assert_eq!(21_967 + 2_188 + 3_365, 30_720 - 3_200);
    assert_eq!(
        crate::agent::compact_v2::budget::single_step_tool_budget_tokens(Some(32_000)),
        3_200
    );
    assert_eq!(
        tail_budget(&config, Some(32_000), Some(30_720), 30_720),
        0,
        "fixed prefix + summary + work margin exceeding the hard cap saturates to zero"
    );
    // 极端不足：fixed 27,000 → target 930，原尾公式 790 < 单步 3,200；
    // 两者按上限收缩到 790，保持 tail >= step 且不溢出硬顶。
    let tight = tail_budget(&config, Some(32_000), Some(30_720), 27_000);
    assert_eq!(tight, 790);
    assert!(27_000 + 930 + tight <= 30_720 - tight);
}

#[tokio::test]
async fn sixty_four_k_compaction_lands_below_threshold_with_margin_and_rearms() {
    const WINDOW: u32 = 64_000;
    const FIXED: u64 = 22_000;
    const THRESHOLD: u64 = 41_600;
    let (_bound, mut ctx, _main, worker, mut events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    worker.summary_chars.store(18_000, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    let big = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("p".repeat(80_000)));
    let tail = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("keep tail"));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    {
        let requests = worker.requests.lock();
        assert_eq!(
            summary_request_target(&requests[0]),
            3_200,
            "64k 首轮目标 = target 6,400 / 2（窗口 1/10 收紧）"
        );
        assert_eq!(
            requests[0].max_tokens,
            Some(12_800),
            "64k summary request ceiling = max(target*2=12,800, reasoning floor 12,288)"
        );
    }
    let summary_request = serde_json::to_string(&worker.requests.lock()[0]).unwrap();
    assert!(summary_request.contains("pppppppp"));
    assert!(
        !summary_request.contains("keep tail"),
        "retained tail must stay out of the summary input"
    );
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let event = std::iter::from_fn(|| events.try_observe())
        .find_map(|event| match event {
            ObserveEvent::MessagesCompacted {
                estimated_tokens_before,
                estimated_tokens_after,
                estimated_tokens_saved,
                ..
            } => Some((
                estimated_tokens_before,
                estimated_tokens_after,
                estimated_tokens_saved,
            )),
            _ => None,
        })
        .expect("compaction must publish MessagesCompacted");
    let tracker_after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert_eq!(
        event.1, tracker_after,
        "event estimated_tokens_after must equal the refreshed tracker estimate"
    );
    assert!(event.0 > event.1, "before={} after={}", event.0, event.1);
    assert_eq!(
        event.2,
        event.0 - event.1,
        "estimated_tokens_saved must be before - after"
    );
    assert!(
        tracker_after <= THRESHOLD - 8_000,
        "after={tracker_after} must leave >=8k margin below the {THRESHOLD} 65% threshold"
    );
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 2, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert_eq!(visible[1].id(), tail);
        assert!(history.get(big).is_none());
    }
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        1,
        "compaction that fell below the threshold must stay settled"
    );

    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("g".repeat(80_000)));
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        2,
        "growth back above 65% must re-arm proportional compaction"
    );
}

#[tokio::test]
async fn sixty_four_k_generation_growth_reports_refreshed_after_and_retriggers() {
    const WINDOW: u32 = 64_000;
    const FIXED: u64 = 24_000;
    const THRESHOLD: u64 = 41_600;
    let (_bound, mut ctx, _main, worker, mut events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    worker.summary_chars.store(14_000, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("p".repeat(80_000)));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);

    // 摘要生成期间主循环继续工作：新增约 16k tokens，并用 provider usage 记账。
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("g".repeat(64_000)));
    super::context_pressure::refresh(&ctx).unwrap();
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 68_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    assert_eq!(
        ctx.compact
            .token_tracker
            .read()
            .estimated_context_tokens()
            .unwrap(),
        68_000
    );
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let event = std::iter::from_fn(|| events.try_observe())
        .find_map(|event| match event {
            ObserveEvent::MessagesCompacted {
                estimated_tokens_before,
                estimated_tokens_after,
                estimated_tokens_saved,
                ..
            } => Some((
                estimated_tokens_before,
                estimated_tokens_after,
                estimated_tokens_saved,
            )),
            _ => None,
        })
        .expect("compaction must publish MessagesCompacted");
    let tracker_after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert_eq!(
        event.1, tracker_after,
        "event after must be the refreshed post-compaction estimate"
    );
    assert_eq!(
        event.0, 68_000,
        "before is the publish-time tracker estimate"
    );
    assert_eq!(event.2, 68_000 - tracker_after);
    assert!(
        tracker_after >= THRESHOLD,
        "after={tracker_after} must honestly include generation-time growth above the 65% threshold"
    );

    // 去掉按上次压缩估算暂停后：仍有压力时新的正增长可按比例再次触发。
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("post publish work"));
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        2,
        "growth above 41,600 must re-trigger proportional compaction instead of waiting for the hard limit"
    );
}

#[tokio::test]
async fn sixty_four_k_parallel_read_batch_stays_in_tail_and_allows_edit() {
    const WINDOW: u32 = 64_000;
    const FIXED: u64 = 21_967;
    const THRESHOLD: u64 = 41_600;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    // 摘要 14,000 chars ≈ 3,500 tokens；压后基础估算 ≈ 32k，距 41,600 留出 >9k。
    worker.summary_chars.store(14_000, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    let old_work = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(56_000)));
    // 8 个并行 Read 各 4,500 chars；单步预算先截断到 ≤6,400 tokens，交换整体落入
    // 6,833 的尾部预算（调用参数约 50 tokens）。
    let payloads: Vec<String> = (0..8)
        .map(|index| read_payload("t43", index, 4_500))
        .collect();
    let batch = append_parallel_read_batch(&ctx, "t43", &payloads);
    let before = ctx.compact.token_tracker.read().estimated_context_tokens();
    assert!(before.is_none(), "no provider usage yet");
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    {
        let requests = worker.requests.lock();
        let request_text = serde_json::to_string(&requests[0]).unwrap();
        assert!(request_text.contains(&"o".repeat(100)));
        assert!(
            !request_text.contains("RECENT_READ t43"),
            "retained read batch must stay out of the summary input"
        );
        // 64k fixed 21,967：target=min(9,868, 6,400)=6,400，首轮 3,200，max_tokens 12,800。
        assert_eq!(summary_request_target(&requests[0]), 3_200);
        assert_eq!(requests[0].max_tokens, Some(12_800));
    }
    let current = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        !step(&ctx).await.unwrap(),
        "a pending proportional compact must not backpressure the next request"
    );
    assert!(
        super::admit_final_request(&ctx, current).is_ok(),
        "final request admission must not block on a pending proportional compact"
    );
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after < THRESHOLD - 5_000,
        "after={after} must leave >=5k margin below the 41,600 threshold"
    );
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 10, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert!(!visible.iter().any(|message| message.id() == old_work));
        let visible_ids: std::collections::HashSet<_> =
            visible.iter().map(|message| message.id()).collect();
        for id in &batch {
            assert!(
                visible_ids.contains(id),
                "paired call and every read result must stay in the retained tail"
            );
            assert!(
                !history.is_excluded(*id),
                "retained read batch must not be excluded by compaction"
            );
        }
        let text = serde_json::to_string(&visible).unwrap();
        for index in 0..8 {
            assert!(text.contains(&format!("RECENT_READ t43 #{index}")));
        }
        assert!(
            text.contains("truncated"),
            "truncation marker must reach the model"
        );
        let result_tokens: u64 = visible
            .iter()
            .filter(|message| matches!(message, BaseMessage::Tool { .. }))
            .map(|message| (message.content().chars().count() as u64).div_ceil(4))
            .sum();
        assert!(
            result_tokens <= 6_400,
            "retained read outputs={result_tokens} must stay within the single-step budget"
        );
    }
    super::admit_final_request(&ctx, after)
        .expect("request carrying the retained read tail must be admitted");

    // 下一请求直接看到保留的 Read 结果并执行 Edit，不重读也不再次压缩。
    let edit_calls = Arc::new(AtomicUsize::new(0));
    ctx.runtime.tools.write().insert(
        "Edit".into(),
        Arc::new(EditTool(edit_calls.clone())) as Arc<dyn BaseTool>,
    );
    ctx.runtime.tool_catalog = Arc::new(
        crate::session::tool_catalog::SessionToolCatalog::try_new(
            ctx.runtime.tools.read().clone(),
            None,
        )
        .expect("catalog with Edit"),
    );
    let edit_model = Arc::new(EditScriptModel {
        fixed_prompt_tokens: FIXED,
        requests: Default::default(),
        edited: AtomicUsize::new(0),
        saw_recent_read: std::sync::atomic::AtomicBool::new(false),
    });
    ctx.runtime.llm = edit_model.clone();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("64k turn with retained read tail must converge");
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(
        edit_calls.load(Ordering::SeqCst),
        1,
        "model must perform an Edit after seeing the retained read results"
    );
    assert!(edit_model.saw_recent_read.load(Ordering::SeqCst));
    {
        let requests = edit_model.requests.lock();
        let first = serde_json::to_string(&requests[0]).unwrap();
        for index in 0..8 {
            assert!(
                first.contains(&format!("RECENT_READ t43 #{index}")),
                "next model request must carry the retained read result #{index}"
            );
        }
    }
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        1,
        "turn after compaction must not re-enter a compact loop"
    );
}

#[tokio::test]
async fn sixty_four_k_proportional_generation_keeps_loop_running_then_activates_next_loop() {
    const WINDOW: u32 = 64_000;
    const FIXED: u64 = 21_967;
    const THRESHOLD: u64 = 41_600;
    let (_bound, mut ctx, main, worker, mut events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    worker.summary_chars.store(14_000, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(56_000)));
    let payloads: Vec<String> = (0..8)
        .map(|index| read_payload("t43b", index, 4_500))
        .collect();
    let batch = append_parallel_read_batch(&ctx, "t43b", &payloads);
    worker.paused.store(true, Ordering::SeqCst);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("proportional summary generation must not block the loop");
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    wait_entered(&worker).await;
    let slot_id = ctx
        .compact
        .pending_compact
        .job_slot_id()
        .expect("background job reserves a slot id");
    assert!(
        ctx.compact.pending_compact.has_job(),
        "the background summary slot survives the turn"
    );
    assert!(
        ctx.session.transcript.read().get(slot_id).is_none(),
        "a reserved slot is memory-only and must not persist an empty row"
    );
    {
        let requests = main.requests.lock();
        assert_eq!(requests.len(), 2);
        let first = serde_json::to_string(&requests[0]).unwrap();
        assert!(!first.contains("RECOVERED"), "summary is not published yet");
        for index in 0..8 {
            assert!(
                first.contains(&format!("RECENT_READ t43b #{index}")),
                "non-blocking request must carry retained read result #{index}"
            );
        }
    }
    // 生成期间到达的用户消息留到下一轮；后台摘要完成后由下一轮 Compact 激活。
    ctx.session
        .queue
        .push_async(QueuedMessage::prompt(
            MessageSource::UserInput,
            BaseMessage::human("message during summary"),
        ))
        .await;
    complete(&ctx, &worker).await;
    assert!(ctx.compact.pending_compact.has_ready());
    assert!(
        ctx.session.transcript.read().get(slot_id).is_none(),
        "ready result stays in the memory slot until activation"
    );
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("next loop must activate the ready slot and finish");
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    {
        let requests = main.requests.lock();
        assert_eq!(requests.len(), 3);
        let third = serde_json::to_string(&requests[2]).unwrap();
        assert!(third.contains("RECOVERED"));
        assert!(third.contains("message during summary"));
        for index in 0..8 {
            assert!(
                third.contains(&format!("RECENT_READ t43b #{index}")),
                "activated request must carry retained read result #{index}"
            );
        }
    }
    let after = std::iter::from_fn(|| events.try_observe()).find_map(|event| match event {
        ObserveEvent::MessagesCompacted {
            estimated_tokens_after,
            ..
        } => Some(estimated_tokens_after),
        _ => None,
    });
    let after = after.expect("compaction must publish MessagesCompacted");
    assert!(
        after < THRESHOLD - 5_000,
        "published after={after} must leave >=5k margin below {THRESHOLD}"
    );
    {
        let history = ctx.session.transcript.read();
        let visible: Vec<_> = history.visible_messages();
        assert_eq!(
            visible[0].id(),
            slot_id,
            "activation must write the summary into the reserved slot id"
        );
        let visible: std::collections::HashSet<_> = visible.iter().map(|m| m.id()).collect();
        for id in &batch {
            assert!(
                visible.contains(id),
                "retained read batch must stay visible"
            );
        }
    }
}

#[tokio::test]
async fn sixty_four_k_proportional_summary_failure_resumes_request() {
    const WINDOW: u32 = 64_000;
    const FIXED: u64 = 21_967;
    let (_bound, mut ctx, main, worker, _events) =
        make_scenario_with_fixed_prompt(usize::MAX, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(56_000)));
    let payloads: Vec<String> = (0..8)
        .map(|index| read_payload("t43f", index, 4_500))
        .collect();
    let batch = append_parallel_read_batch(&ctx, "t43f", &payloads);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("failed proportional summary must not block the turn forever");
    assert!(
        matches!(result, LoopResult::Completed),
        "proportional summary failure must resume with original history: {result:?}"
    );
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    {
        let requests = main.requests.lock();
        assert_eq!(requests.len(), 2);
        let first = serde_json::to_string(&requests[0]).unwrap();
        assert!(!first.contains("RECOVERED"));
        for index in 0..8 {
            assert!(first.contains(&format!("RECENT_READ t43f #{index}")));
        }
    }
    {
        let history = ctx.session.transcript.read();
        let visible: std::collections::HashSet<_> =
            history.visible_messages().iter().map(|m| m.id()).collect();
        for id in &batch {
            assert!(
                visible.contains(id),
                "original read batch must be preserved"
            );
        }
    }
}

#[tokio::test]
async fn sixty_four_k_proportional_discarded_summary_resumes_request() {
    const WINDOW: u32 = 64_000;
    const FIXED: u64 = 21_967;
    let (_bound, mut ctx, main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    let old_work = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(56_000)));
    let payloads: Vec<String> = (0..8)
        .map(|index| read_payload("t43d", index, 4_500))
        .collect();
    let batch = append_parallel_read_batch(&ctx, "t43d", &payloads);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    wait_entered(&worker).await;
    // 摘要生成期间前缀内容被改写，发布时版本失配只能丢弃本次摘要。
    ctx.session
        .transcript
        .write()
        .replace_by_id(BaseMessage::ai("x".repeat(56_000)).with_message_id(old_work));
    complete(&ctx, &worker).await;
    assert!(
        !step(&ctx).await.unwrap(),
        "discarded proportional summary must not block or compact"
    );
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("discarded proportional summary must let the loop finish");
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    {
        let requests = main.requests.lock();
        assert_eq!(requests.len(), 2);
        let first = serde_json::to_string(&requests[0]).unwrap();
        assert!(!first.contains("RECOVERED"));
        assert!(first.contains("xxxxxxxxxx"));
        for index in 0..8 {
            assert!(first.contains(&format!("RECENT_READ t43d #{index}")));
        }
    }
    {
        let history = ctx.session.transcript.read();
        let visible: std::collections::HashSet<_> =
            history.visible_messages().iter().map(|m| m.id()).collect();
        for id in &batch {
            assert!(
                visible.contains(id),
                "original read batch must be preserved"
            );
        }
        assert!(!history.is_excluded(old_work));
    }
    ctx.compact.pending_compact.cancel();
}

async fn wait_entered(model: &SummaryModel) {
    tokio::time::timeout(std::time::Duration::from_secs(3), model.entered.notified())
        .await
        .expect("summary request must start");
}

fn summary_request_target(request: &ModelRequest) -> u32 {
    let text: String = request
        .messages
        .iter()
        .filter_map(|message| message.text_content())
        .collect::<Vec<_>>()
        .join("\n");
    let marker = "Target at most ";
    let start = text
        .find(marker)
        .expect("summary prompt declares a token target")
        + marker.len();
    let end = text[start..]
        .find(' ')
        .expect("target token count is followed by text");
    text[start..start + end]
        .parse()
        .expect("summary target must be an integer")
}

#[tokio::test]
async fn pinned_prompt_suffix_above_threshold_still_triggers_ratio_compaction() {
    const WINDOW: u32 = 32_000;
    const FIXED_BASE: u64 = 19_000;
    const PINNED_SUFFIX: u64 = 2_000;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED_BASE).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    // 首次 reason 检查前上一轮 pin 已绑定动态 system 贡献补差。
    ctx.compact
        .token_tracker
        .write()
        .bind_prompt_suffix(PINNED_SUFFIX);
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 24_411,
            output_tokens: 100,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    let threshold = (f64::from(WINDOW) * 0.65_f64).ceil() as u64;
    assert_eq!(threshold, 20_800);
    let fixed = super::context_pressure::fixed_prefix_tokens(&ctx);
    assert!(
        fixed >= threshold,
        "fixed prefix {fixed} must include base {FIXED_BASE} + pinned suffix {PINNED_SUFFIX}"
    );
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("original task"));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    wait_entered(&worker).await;
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        1,
        "fixed prefix 19k + pinned suffix 2k >= 20,800 must trigger proportional compaction"
    );
    assert!(ctx.compact.pending_compact.has_job());

    // 硬顶仍触发压缩：超过 30,720 的输入不会被比例暂停挡掉。
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("z".repeat(40_000)));
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn small_window_32k_adaptive_summary_budget_converges_with_headroom() {
    const WINDOW: u32 = 32_000;
    const FIXED: u64 = 22_000;
    const HARD_CAP: u64 = 30_720;
    // ~2.2k tokens（接近按余量推导出的 2.2k 目标）的真实量级摘要。
    const SUMMARY_CHARS: usize = 8_800;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    worker.output_limit.store(32_000, Ordering::SeqCst);
    worker.summary_chars.store(SUMMARY_CHARS, Ordering::SeqCst);

    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("p".repeat(80_000)));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    wait_entered(&worker).await;
    {
        let requests = worker.requests.lock();
        let request = &requests[0];
        assert_eq!(
            summary_request_target(request),
            1_090,
            "首轮目标 = target 2,180 / 2"
        );
        assert_eq!(
            request.max_tokens,
            Some(12_288),
            "max_tokens = min(32,000, max(target*2, reasoning floor 12,288))"
        );
    }
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let first_after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        first_after <= 25_000 && f64::from(WINDOW) * 0.78 >= first_after as f64,
        "after={first_after} must drop to <= ~78% of 32k"
    );
    assert!(
        HARD_CAP - first_after >= 5_000,
        "after={first_after} must leave >=5k headroom below hard cap {HARD_CAP}"
    );

    let mut last_after = first_after;
    for round in 1..=2 {
        ctx.session
            .transcript
            .write()
            .append(BaseMessage::ai("q".repeat(40_000)));
        assert!(
            matches!(step(&ctx).await, Err(AgentError::CompactPending)),
            "round {round} must schedule another over-window compact"
        );
        wait_entered(&worker).await;
        {
            let requests = worker.requests.lock();
            let request = &requests[round];
            assert_eq!(
                summary_request_target(request),
                1_090,
                "round {round} target prompt must stay stable"
            );
            assert_eq!(
                request.max_tokens,
                Some(12_288),
                "round {round} request ceiling must stay bounded"
            );
        }
        complete(&ctx, &worker).await;
        assert!(step(&ctx).await.unwrap());
        let after = ctx
            .compact
            .token_tracker
            .read()
            .estimated_context_tokens()
            .unwrap();
        assert!(
            after <= 25_000,
            "round {round} after={after} must stay <= ~78% of 32k"
        );
        assert!(
            after <= last_after + 64,
            "round {round} after={after} must not creep back toward the hard cap (prev {last_after})"
        );
        last_after = after;
    }
    assert_eq!(worker.calls.load(Ordering::SeqCst), 3);

    // 新增 4.5k 工具增长仍低于硬顶，但越过 65% 比例阈值，会调度比例压缩。
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("tool growth ".repeat(1_500)));
    assert!(
        !step(&ctx).await.unwrap(),
        "growth above the ratio threshold must schedule proportional compaction"
    );
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 4);
    let grown = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(grown < HARD_CAP, "grown={grown} must stay below {HARD_CAP}");
    assert!(
        super::admit_final_request(&ctx, grown).is_ok(),
        "pending proportional compaction must not block the grown request"
    );
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let settled = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        settled <= 25_000,
        "settled={settled} must return to <= ~78% of 32k"
    );
    super::admit_final_request(&ctx, settled)
        .expect("settled request below the hard cap must be admitted");
}

#[tokio::test]
async fn small_window_32k_max_tokens_truncation_recovers_within_bounded_requests() {
    const WINDOW: u32 = 32_000;
    const FIXED: u64 = 22_000;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    worker.output_limit.store(32_000, Ordering::SeqCst);
    worker.summary_chars.store(8_800, Ordering::SeqCst);
    worker.truncated_calls.store(2, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("p".repeat(80_000)));
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    let mut ready = ctx
        .compact
        .pending_compact
        .completion()
        .expect("pending summary");

    worker.release.notify_one();
    wait_entered(&worker).await;
    worker.release.notify_one();
    wait_entered(&worker).await;
    worker.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), ready.changed())
        .await
        .expect("summary job must finish within 3 attempts")
        .expect_err("job completion closes the ready channel");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 3);
    {
        let requests = worker.requests.lock();
        assert_eq!(requests.len(), 3);
        assert!(
            requests
                .iter()
                .all(|request| request.max_tokens == Some(12_288)),
            "every recovery request must keep the bounded output ceiling"
        );
        let second = serde_json::to_string(&requests[1]).unwrap();
        assert!(second.contains("cut off"), "second request is a recovery");
        let third = serde_json::to_string(&requests[2]).unwrap();
        assert!(
            third.contains("final response"),
            "third request is the final recovery"
        );
    }
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after <= 25_000,
        "after={after} must stay <= ~78% of 32k after MaxTokens recovery"
    );
}

#[tokio::test]
async fn two_hundred_k_summary_budget_keeps_target_and_provider_max_tokens() {
    const WINDOW: u32 = 200_000;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    worker.output_limit.store(32_000, Ordering::SeqCst);
    for _ in 0..4 {
        ctx.session
            .transcript
            .write()
            .append(BaseMessage::ai("a".repeat(120_000)));
    }
    ctx.compact
        .token_tracker
        .write()
        .accumulate(&peri_model::TokenUsage {
            input_tokens: 130_000,
            output_tokens: 0,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    wait_entered(&worker).await;
    {
        let requests = worker.requests.lock();
        let request = &requests[0];
        assert_eq!(
            summary_request_target(request),
            8_000,
            "200k first-round target stays 8,000"
        );
        assert_eq!(
            request.max_tokens,
            Some(32_000),
            "200k provider max_tokens stays 32,000"
        );
    }
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after < 65_000,
        "after={after} must still drop well below the 200k 65% trigger"
    );
}

fn read_payload(prefix: &str, index: usize, chars: usize) -> String {
    let marker = format!("RECENT_READ {prefix} #{index}: ");
    let padding = chars.saturating_sub(marker.chars().count());
    format!("{marker}{}", "r".repeat(padding))
}

fn append_parallel_read_batch(
    ctx: &StageContext,
    prefix: &str,
    payloads: &[String],
) -> Vec<crate::messages::MessageId> {
    let calls: Vec<(String, serde_json::Value)> = (0..payloads.len())
        .map(|index| {
            (
                "Read".to_string(),
                serde_json::json!({"path": format!("file-{index}.rs")}),
            )
        })
        .collect();
    // 模拟生产 dispatch 的单步工具预算：同一批并行 Read 在写入 transcript 前
    // 已按当前窗口预算截断，压缩尾部需要容纳的是截断后的交换。
    let window = ctx
        .compact
        .context_budget
        .as_ref()
        .filter(|budget| budget.context_window > 0)
        .map(|budget| budget.context_window);
    let mut bounded = payloads.to_vec();
    crate::agent::stages::tool_dispatch::tool_output_budget::apply_single_step_tool_budget(
        &calls,
        &mut bounded,
        window,
    );
    let requests = calls
        .iter()
        .enumerate()
        .map(|(index, (_, input))| {
            crate::messages::ToolCallRequest::new(
                format!("{prefix}-{index}"),
                "Read",
                input.clone(),
            )
        })
        .collect();
    let mut ids = vec![ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai_with_tool_calls("", requests))];
    for (index, payload) in bounded.iter().enumerate() {
        ids.push(
            ctx.session
                .transcript
                .write()
                .append(BaseMessage::tool_result(
                    format!("{prefix}-{index}"),
                    payload.clone(),
                )),
        );
    }
    ids
}

struct EditTool(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl BaseTool for EditTool {
    fn name(&self) -> &str {
        "Edit"
    }
    fn description(&self) -> &str {
        "Apply one edit to a file"
    }
    fn context_retention(&self) -> crate::tools::ContextRetention {
        crate::tools::ContextRetention::Recomputable
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"]
        })
    }
    async fn invoke(
        &self,
        _: serde_json::Value,
        _: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("edit applied".into())
    }
}

struct EditScriptModel {
    fixed_prompt_tokens: u64,
    requests: parking_lot::Mutex<Vec<Vec<BaseMessage>>>,
    edited: AtomicUsize,
    saw_recent_read: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl ReactLLM for EditScriptModel {
    fn estimate_request_tokens(&self, messages: &[BaseMessage], tools: &[&dyn BaseTool]) -> u64 {
        crate::agent::token::estimate_request_tokens(messages, tools)
            .saturating_add(self.fixed_prompt_tokens)
    }

    async fn generate_reasoning(
        &self,
        messages: &[BaseMessage],
        _: &[&dyn BaseTool],
        _: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        self.requests.lock().push(messages.to_vec());
        let text = serde_json::to_string(messages).unwrap_or_default();
        let saw = text.contains("RECENT_READ ");
        if saw {
            self.saw_recent_read.store(true, Ordering::SeqCst);
        }
        let mut response = if saw && self.edited.load(Ordering::SeqCst) == 0 {
            self.edited.fetch_add(1, Ordering::SeqCst);
            Reasoning::with_tools(
                "",
                vec![ToolCall::new(
                    "edit-1",
                    "Edit",
                    serde_json::json!({"path": "recent.rs"}),
                )],
            )
        } else {
            Reasoning::with_answer("", "done")
        };
        response.usage = Some(peri_model::TokenUsage {
            input_tokens: 1_000u32
                .saturating_add(u32::try_from(self.fixed_prompt_tokens).unwrap_or(u32::MAX)),
            output_tokens: 100,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
        Ok(response)
    }
}

struct ReadEditRoundModel {
    fixed_prompt_tokens: u64,
    marker: String,
    call_id: String,
    requests: parking_lot::Mutex<Vec<Vec<BaseMessage>>>,
    edited: AtomicUsize,
    saw_recent_read: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl ReactLLM for ReadEditRoundModel {
    fn estimate_request_tokens(&self, messages: &[BaseMessage], tools: &[&dyn BaseTool]) -> u64 {
        crate::agent::token::estimate_request_tokens(messages, tools)
            .saturating_add(self.fixed_prompt_tokens)
    }

    async fn generate_reasoning(
        &self,
        messages: &[BaseMessage],
        _: &[&dyn BaseTool],
        _: Option<StreamingContext>,
    ) -> crate::error::AgentResult<Reasoning> {
        self.requests.lock().push(messages.to_vec());
        let text = serde_json::to_string(messages).unwrap_or_default();
        let saw = text.contains(&self.marker);
        if saw {
            self.saw_recent_read.store(true, Ordering::SeqCst);
        }
        let mut response = if saw && self.edited.load(Ordering::SeqCst) == 0 {
            self.edited.fetch_add(1, Ordering::SeqCst);
            Reasoning::with_tools(
                "",
                vec![ToolCall::new(
                    self.call_id.clone(),
                    "Edit",
                    serde_json::json!({"path": "recent.rs"}),
                )],
            )
        } else {
            Reasoning::with_answer("", "done")
        };
        let estimate = crate::agent::token::estimate_request_tokens(messages, &[])
            .saturating_add(self.fixed_prompt_tokens);
        response.usage = Some(peri_model::TokenUsage {
            input_tokens: u32::try_from(estimate).unwrap_or(u32::MAX),
            output_tokens: 10,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
        });
        Ok(response)
    }
}

#[tokio::test]
async fn sixty_four_k_read_compact_edit_rounds_keep_latest_batch_visible() {
    const WINDOW: u32 = 64_000;
    const FIXED: u64 = 21_967;
    const THRESHOLD: u64 = 41_600;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    worker.summary_chars.store(14_000, Ordering::SeqCst);
    let edit_calls = Arc::new(AtomicUsize::new(0));
    ctx.runtime.tools.write().insert(
        "Edit".into(),
        Arc::new(EditTool(edit_calls.clone())) as Arc<dyn BaseTool>,
    );
    ctx.runtime.tool_catalog = Arc::new(
        crate::session::tool_catalog::SessionToolCatalog::try_new(
            ctx.runtime.tools.read().clone(),
            None,
        )
        .expect("catalog with Edit"),
    );
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    let old_work = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(56_000)));
    for round in 0..3usize {
        if round > 0 {
            // 模拟前序工作累积，保持每轮都会触发压缩；新读批仍是最新交换。
            ctx.session
                .transcript
                .write()
                .append(BaseMessage::ai("o".repeat(56_000)));
        }
        let prefix = format!("r{round}");
        let payloads: Vec<String> = (0..8)
            .map(|index| read_payload(&prefix, index, 4_500))
            .collect();
        let batch = append_parallel_read_batch(&ctx, &prefix, &payloads);
        if round > 0 {
            ctx.session
                .queue
                .push_async(QueuedMessage::prompt(
                    MessageSource::UserInput,
                    BaseMessage::human(format!("continue round {round}")),
                ))
                .await;
        }
        let model = Arc::new(ReadEditRoundModel {
            fixed_prompt_tokens: FIXED,
            marker: format!("RECENT_READ {prefix} #"),
            call_id: format!("edit-{prefix}"),
            requests: Default::default(),
            edited: AtomicUsize::new(0),
            saw_recent_read: std::sync::atomic::AtomicBool::new(false),
        });
        ctx.runtime.llm = model.clone();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            crate::agent::stages::run_react_loop(ctx.clone(), 12),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round} must converge without blocking"));
        assert!(
            matches!(result, LoopResult::Completed),
            "round {round}: {result:?}"
        );
        assert_eq!(
            worker.calls.load(Ordering::SeqCst),
            round + 1,
            "round {round} must compact exactly once"
        );
        assert_eq!(
            edit_calls.load(Ordering::SeqCst),
            round + 1,
            "round {round} must execute Edit without re-reading"
        );
        assert!(
            model.saw_recent_read.load(Ordering::SeqCst),
            "round {round} must see its retained read batch"
        );
        {
            let requests = model.requests.lock();
            let first = serde_json::to_string(&requests[0]).unwrap();
            for index in 0..8 {
                assert!(
                    first.contains(&format!("RECENT_READ {prefix} #{index}")),
                    "round {round} first request missing read result #{index}"
                );
            }
        }
        {
            let summary_requests = worker.requests.lock();
            let request = serde_json::to_string(
                summary_requests
                    .last()
                    .expect("summary request must be recorded"),
            )
            .unwrap();
            assert!(
                !request.contains(&format!("RECENT_READ {prefix} #")),
                "round {round}: retained read batch must stay out of the summary input"
            );
        }
        let after = ctx
            .compact
            .token_tracker
            .read()
            .estimated_context_tokens()
            .unwrap();
        assert!(
            after <= THRESHOLD - 6_400,
            "round {round} after={after} must satisfy after <= 41,600 - 6,400"
        );
        {
            let history = ctx.session.transcript.read();
            let visible_ids: std::collections::HashSet<_> = history
                .visible_messages()
                .iter()
                .map(|message| message.id())
                .collect();
            for id in &batch {
                assert!(
                    visible_ids.contains(id) && !history.is_excluded(*id),
                    "round {round}: latest read batch must stay in the retained tail"
                );
            }
        }
    }
    assert!(
        !ctx.session
            .transcript
            .read()
            .visible_messages()
            .iter()
            .any(|message| message.id() == old_work),
        "older work must be replaced by the prefix summary"
    );
}

#[tokio::test]
async fn sixty_four_k_summary_at_window_target_stays_below_threshold_minus_step() {
    const WINDOW: u32 = 64_000;
    const FIXED: u64 = 21_967;
    const THRESHOLD: u64 = 41_600;
    const STEP: u64 = 6_400;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    let hint_chars = crate::agent::compact_v2::CONTINUATION_HINT.chars().count() + 2;
    let summary_prefix_chars =
        "This session continues from a previous conversation. Below is a summary of the prior dialogue.\n\n"
            .chars()
            .count();
    // 让完整摘要消息（CONTINUATION_HINT + 摘要前缀 + 正文）恰好达到 6,400 tokens。
    worker.summary_chars.store(
        (STEP as usize) * 4 - hint_chars - summary_prefix_chars,
        Ordering::SeqCst,
    );
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(56_000)));
    let payloads: Vec<String> = (0..8)
        .map(|index| read_payload("t49", index, 4_500))
        .collect();
    let batch = append_parallel_read_batch(&ctx, "t49", &payloads);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    wait_entered(&worker).await;
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after <= THRESHOLD - STEP,
        "after={after} must satisfy after <= 41,600 - 6,400 when the summary reaches its target"
    );
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 10, "{visible:?}");
        let content = visible[0].content();
        let summary_tokens = (content.chars().count() as u64).div_ceil(4);
        assert!(
            summary_tokens <= STEP,
            "simulated summary={summary_tokens} chars={} must hit the 6,400 target",
            content.chars().count()
        );
        let visible_ids: std::collections::HashSet<_> =
            visible.iter().map(|message| message.id()).collect();
        for id in &batch {
            assert!(
                visible_ids.contains(id),
                "latest read batch must stay in the retained tail"
            );
        }
    }
}

#[tokio::test]
async fn thirty_two_k_large_parallel_batch_keeps_latest_exchange_in_tail_under_hard_cap() {
    const WINDOW: u32 = 32_000;
    const FIXED: u64 = 21_967;
    const HARD_CAP: u64 = 30_720;
    const STEP: u64 = 3_200;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    worker.output_limit.store(32_000, Ordering::SeqCst);
    worker.summary_chars.store(5_270, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(32_000)));
    let payloads: Vec<String> = (0..20)
        .map(|index| read_payload("t49b", index, 4_500))
        .collect();
    let batch = append_parallel_read_batch(&ctx, "t49b", &payloads);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    wait_entered(&worker).await;
    {
        let requests = worker.requests.lock();
        assert_eq!(summary_request_target(&requests[0]), 1_094);
        assert_eq!(requests[0].max_tokens, Some(12_288));
    }
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after <= HARD_CAP - STEP,
        "after={after} must satisfy after <= 30,720 - 3,200"
    );
    assert!(
        HARD_CAP - after >= STEP,
        "hard-cap headroom={} must keep at least one full single-step batch",
        HARD_CAP - after
    );
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 22, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        let visible_ids: std::collections::HashSet<_> =
            visible.iter().map(|message| message.id()).collect();
        for id in &batch {
            assert!(
                visible_ids.contains(id) && !history.is_excluded(*id),
                "20-call read exchange must stay paired in the retained tail (no tail=0)"
            );
        }
        let tool_messages: Vec<_> = visible
            .iter()
            .filter(|message| matches!(message, BaseMessage::Tool { .. }))
            .collect();
        assert_eq!(
            tool_messages.len(),
            20,
            "every tool call must keep its result message"
        );
        let result_tokens: u64 = tool_messages
            .iter()
            .map(|message| (message.content().chars().count() as u64).div_ceil(4))
            .sum();
        assert!(
            result_tokens <= STEP,
            "result_tokens={result_tokens} must stay within 3,200"
        );
        let text = serde_json::to_string(&visible).unwrap();
        for index in 0..20 {
            assert!(
                text.contains(&format!("RECENT_READ t49b #{index}")),
                "visible tail missing read result #{index}"
            );
        }
    }
    super::admit_final_request(&ctx, after)
        .expect("request carrying the bounded tail must fit below the hard cap");
}

struct ThinkingSummaryModel {
    output_limit: Option<u32>,
    reasoning_tokens: u32,
    summary_chars: usize,
    requests: parking_lot::Mutex<Vec<ModelRequest>>,
    truncated: AtomicUsize,
}

#[async_trait::async_trait]
impl peri_model::Model for ThinkingSummaryModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    fn output_token_limit(&self) -> Option<u32> {
        self.output_limit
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
        let max_tokens = request.max_tokens.unwrap_or(u32::MAX);
        self.requests.lock().push(request);
        let summary_text = recovered_summary(self.summary_chars);
        let summary_tokens = u32::try_from(self.summary_chars.div_ceil(4)).unwrap_or(u32::MAX);
        let required = self.reasoning_tokens.saturating_add(summary_tokens);
        if max_tokens < required {
            self.truncated.fetch_add(1, Ordering::SeqCst);
            return ModelResponse::try_new(
                ModelMessage::assistant_text(""),
                peri_model::StopReason::MaxTokens,
                Some(peri_model::TokenUsage {
                    input_tokens: 1_000,
                    output_tokens: max_tokens,
                    cache_creation_input_tokens: None,
                    cache_read_input_tokens: None,
                }),
                None,
            );
        }
        ModelResponse::try_new(
            ModelMessage::assistant_text(summary_text),
            peri_model::StopReason::EndTurn,
            Some(peri_model::TokenUsage {
                input_tokens: 1_000,
                output_tokens: required,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
            }),
            None,
        )
    }
}

#[tokio::test]
async fn small_window_32k_parallel_read_batch_survives_hard_cap_compaction_and_allows_edit() {
    const WINDOW: u32 = 32_000;
    const FIXED: u64 = 22_000;
    const HARD_CAP: u64 = 30_720;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    // 固定前缀已超过 65% 阈值；关闭比例重触发，只验证硬顶压缩后的尾部保留与 Edit 恢复。
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .async_compact_threshold = 1.0;
    worker.output_limit.store(32_000, Ordering::SeqCst);
    // e2e 量级摘要：5,270 chars ≈ 1,318 tokens。
    worker.summary_chars.store(5_270, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    let old_work = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(32_000)));
    // 4 个并行 Read 结果共 9,200 chars ≈ 2,300 tokens，整段交换应留在尾部预算内。
    let payloads: Vec<String> = (0..4)
        .map(|index| read_payload("t40", index, 2_300))
        .collect();
    let batch = append_parallel_read_batch(&ctx, "t40", &payloads);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    wait_entered(&worker).await;
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    {
        let requests = worker.requests.lock();
        let request = serde_json::to_string(&requests[0]).unwrap();
        assert!(request.contains(&"o".repeat(100)));
        assert!(
            !request.contains("RECENT_READ t40"),
            "retained read batch must stay out of the summary input"
        );
        assert_eq!(summary_request_target(&requests[0]), 1_090);
        assert_eq!(requests[0].max_tokens, Some(12_288));
    }
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after < HARD_CAP - 1_500,
        "after={after} must keep >=1.5k headroom below {HARD_CAP}"
    );
    assert!(after <= 29_000, "after={after} must stay <= ~29k");
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 6, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
        assert!(!visible.iter().any(|message| message.id() == old_work));
        let visible_ids: std::collections::HashSet<_> =
            visible.iter().map(|message| message.id()).collect();
        for id in &batch {
            assert!(
                visible_ids.contains(id),
                "paired call and every read result must stay in the retained tail"
            );
        }
        let text = serde_json::to_string(&visible).unwrap();
        for index in 0..4 {
            assert!(text.contains(&format!("RECENT_READ t40 #{index}")));
        }
    }
    super::admit_final_request(&ctx, after)
        .expect("request carrying the retained read tail must be admitted");

    // 模型看到保留的 Read 结果后直接调用 Edit，而不是再次重读。
    let edit_calls = Arc::new(AtomicUsize::new(0));
    ctx.runtime.tools.write().insert(
        "Edit".into(),
        Arc::new(EditTool(edit_calls.clone())) as Arc<dyn BaseTool>,
    );
    ctx.runtime.tool_catalog = Arc::new(
        crate::session::tool_catalog::SessionToolCatalog::try_new(
            ctx.runtime.tools.read().clone(),
            None,
        )
        .expect("catalog with Edit"),
    );
    let edit_model = Arc::new(EditScriptModel {
        fixed_prompt_tokens: FIXED,
        requests: Default::default(),
        edited: AtomicUsize::new(0),
        saw_recent_read: std::sync::atomic::AtomicBool::new(false),
    });
    ctx.runtime.llm = edit_model.clone();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::agent::stages::run_react_loop(ctx.clone(), 8),
    )
    .await
    .expect("32k turn with retained tail must converge");
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(
        edit_calls.load(Ordering::SeqCst),
        1,
        "model must perform an Edit after seeing the retained read results"
    );
    assert!(edit_model.saw_recent_read.load(Ordering::SeqCst));
    {
        let requests = edit_model.requests.lock();
        let first = serde_json::to_string(&requests[0]).unwrap();
        for index in 0..4 {
            assert!(
                first.contains(&format!("RECENT_READ t40 #{index}")),
                "next model request must carry the retained read result #{index}"
            );
        }
    }
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        1,
        "turn after compaction must not re-enter a compact loop"
    );
}

#[tokio::test]
async fn small_window_32k_read_compact_rounds_keep_recent_tail_under_hard_cap() {
    const WINDOW: u32 = 32_000;
    const FIXED: u64 = 22_000;
    const HARD_CAP: u64 = 30_720;
    let (_bound, mut ctx, _main, worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    // 固定前缀已超过 65% 阈值；关闭比例重触发，只验证逐轮硬顶压缩保留最近读取尾部。
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .async_compact_threshold = 1.0;
    worker.output_limit.store(32_000, Ordering::SeqCst);
    worker.summary_chars.store(5_270, Ordering::SeqCst);
    worker.paused.store(true, Ordering::SeqCst);
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("o".repeat(32_000)));
    for round in 0..3usize {
        let mut appended = 0usize;
        let mut latest_batch: Vec<crate::messages::MessageId>;
        let mut latest_prefix: String;
        loop {
            let prefix = format!("r{round}b{appended}");
            let payloads: Vec<String> = (0..4)
                .map(|index| read_payload(&prefix, index, 2_000))
                .collect();
            latest_batch = append_parallel_read_batch(&ctx, &prefix, &payloads);
            latest_prefix = format!("RECENT_READ {prefix} #");
            appended += 1;
            match step(&ctx).await {
                Ok(false) => assert!(
                    appended < 6,
                    "round {round} must reach the hard cap within bounded reads"
                ),
                Err(AgentError::CompactPending) => break,
                other => panic!("round {round}: unexpected step result {other:?}"),
            }
        }
        wait_entered(&worker).await;
        assert_eq!(worker.calls.load(Ordering::SeqCst), round + 1);
        {
            let requests = worker.requests.lock();
            let request = serde_json::to_string(requests.last().unwrap()).unwrap();
            assert!(
                !request.contains(&format!("{latest_prefix}0")),
                "round {round}: retained read batch must stay out of the summary input"
            );
        }
        complete(&ctx, &worker).await;
        assert!(step(&ctx).await.unwrap());
        let after = ctx
            .compact
            .token_tracker
            .read()
            .estimated_context_tokens()
            .unwrap();
        assert!(
            after < HARD_CAP - 1_500,
            "round {round} after={after} must leave >=1.5k headroom below {HARD_CAP}"
        );
        assert!(after <= 29_000, "round {round} after={after} <= ~29k");
        {
            let history = ctx.session.transcript.read();
            let visible = history.visible_messages();
            let text = serde_json::to_string(&visible).unwrap();
            assert!(
                text.contains(&format!("{latest_prefix}0"))
                    && text.contains(&format!("{latest_prefix}3")),
                "round {round}: latest read results must remain in the retained tail"
            );
            let visible_ids: std::collections::HashSet<_> =
                visible.iter().map(|message| message.id()).collect();
            assert!(
                latest_batch.iter().all(|id| visible_ids.contains(id)),
                "round {round}: retained tail must keep the paired exchange"
            );
        }
        // 模型基于保留结果执行编辑写入；下一轮从这里继续读新文件。
        ctx.session
            .transcript
            .write()
            .append(BaseMessage::ai_with_tool_calls(
                "",
                vec![crate::messages::ToolCallRequest::new(
                    format!("edit-{round}"),
                    "Edit",
                    serde_json::json!({"path": "recent.rs"}),
                )],
            ));
        ctx.session
            .transcript
            .write()
            .append(BaseMessage::tool_result(
                format!("edit-{round}"),
                "edit applied",
            ));
        assert!(
            !step(&ctx).await.unwrap(),
            "round {round} must not reschedule immediately after publish"
        );
        assert_eq!(worker.calls.load(Ordering::SeqCst), round + 1);
    }
}

#[tokio::test]
async fn small_window_32k_summary_request_leaves_room_for_reasoning_tokens() {
    const WINDOW: u32 = 32_000;
    const FIXED: u64 = 22_000;
    let (_bound, mut ctx, _main, _worker, _events) =
        make_scenario_with_fixed_prompt(0, false, FIXED).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    let thinking = Arc::new(ThinkingSummaryModel {
        output_limit: Some(32_000),
        reasoning_tokens: 3_500,
        summary_chars: 5_270,
        requests: Default::default(),
        truncated: AtomicUsize::new(0),
    });
    ctx.compact.compact_llm = Some(thinking.clone());
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human("old task"));
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("p".repeat(80_000)));
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    let mut ready = ctx
        .compact
        .pending_compact
        .completion()
        .expect("pending summary");
    tokio::time::timeout(std::time::Duration::from_secs(3), ready.changed())
        .await
        .expect("summary job must finish in one request")
        .expect_err("job completion closes the ready channel");
    assert_eq!(
        thinking.truncated.load(Ordering::SeqCst),
        0,
        "3.5k reasoning + 1.3k summary must fit the request max_tokens"
    );
    {
        let requests = thinking.requests.lock();
        assert_eq!(requests.len(), 1, "summary must complete without recovery");
        let request = &requests[0];
        assert_eq!(summary_request_target(request), 1_090);
        assert_eq!(request.max_tokens, Some(12_288));
        let limit = request.max_tokens.unwrap();
        assert!(
            limit > 3_500 + 1_317,
            "limit={limit} must cover reasoning + summary"
        );
        assert!(limit >= 2 * 2_180, "limit={limit} must exceed 2x target");
        assert!(
            limit <= 32_000,
            "limit={limit} must respect provider output limit"
        );
    }
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after <= 25_000,
        "after={after} keeps the small summary target"
    );
    {
        let history = ctx.session.transcript.read();
        let visible = history.visible_messages();
        assert_eq!(visible.len(), 1, "{visible:?}");
        assert!(visible[0].content().contains("RECOVERED"));
    }
}
