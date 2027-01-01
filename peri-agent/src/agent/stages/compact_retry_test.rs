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
            input_tokens: 1_000,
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
    order: Arc<parking_lot::Mutex<Vec<&'static str>>>,
    cancel: Option<Arc<CancellationToken>>,
    requests: parking_lot::Mutex<Vec<ModelRequest>>,
}

#[async_trait::async_trait]
impl peri_model::Model for SummaryModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    fn context_window(&self) -> Option<u32> {
        self.window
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
        let response = ModelResponse::try_new(
            ModelMessage::assistant_text(if call < self.failures {
                "<analysis>no usable summary</analysis>"
            } else {
                "<summary>RECOVERED: work completed; continue the task.</summary>"
            }),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )?;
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
    let bound = TestSession::open().await;
    let session = bound.session("/tmp/compact-retry", FrozenContext::builder().build());
    let order = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let model = Arc::new(LoopModel {
        requests: Default::default(),
        order: order.clone(),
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
async fn running_job_is_reused_and_published_between_constraints_and_protected_tail() {
    let (bound, mut ctx, main, worker, mut events) = make_scenario(0, false).await;
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .auto_compact_threshold = 0.1;
    let archived = exchange(&ctx);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert!(!step(&ctx).await.unwrap());
    let appended = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("arrived during summary"));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    assert!(ctx.session.transcript.read().get(archived).is_some());
    let request = serde_json::to_string(&worker.requests.lock()[0]).unwrap();
    assert!(request.contains("historical data"));
    assert!(!request.contains("read-only"));
    assert!(!request.contains("must be read first"));
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    assert!(main.requests.lock().is_empty());
    let hot = {
        let history = ctx.session.transcript.read();
        let messages = history.visible_messages();
        assert_eq!(messages.len(), 6);
        assert_eq!(messages[0].content(), "read-only");
        assert!(messages[1].content().contains("RECOVERED"));
        assert_eq!(messages[2].tool_calls()[0].id, "new");
        assert_eq!(messages[3].content(), "must be read first");
        assert_eq!(messages[4].content(), "new instruction");
        assert_eq!(messages[5].id(), appended);
        let protected = history.compact_protected_ids();
        assert!(protected.contains(&messages[3].id()));
        assert!(protected.contains(&appended));
        assert!(!protected.contains(&messages[0].id()));
        messages.iter().map(|m| m.id()).collect::<Vec<_>>()
    };
    let cold = bound
        .resources
        .load_active_snapshot(&bound.thread_id)
        .await
        .unwrap();
    assert_eq!(
        cold.payloads.iter().map(|m| m.id()).collect::<Vec<_>>(),
        hot
    );
    let all = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .unwrap();
    assert!(all.payloads.iter().any(|m| m.id() == archived));
    assert_eq!(all.flags[&archived].superseded_by(), Some(hot[1]));
    let mut history = std::mem::take(&mut *ctx.session.transcript.write());
    // A rewind through the last originally appended input removes the
    // physically later publication, restoring bodies no longer held in RAM.
    history.rewind_to(appended).await.unwrap();
    assert!(history.get(archived).is_some());
    assert!(!history.is_excluded(archived));
    assert!(history.get(hot[1]).is_none());
    let reloaded = bound
        .resources
        .load_active_snapshot(&bound.thread_id)
        .await
        .unwrap();
    assert_eq!(
        history
            .active_payloads()
            .iter()
            .map(|m| m.id())
            .collect::<Vec<_>>(),
        reloaded.payloads.iter().map(|m| m.id()).collect::<Vec<_>>()
    );
    *ctx.session.transcript.write() = history;
    assert_eq!(
        std::iter::from_fn(|| events.try_observe())
            .filter(|e| matches!(e, ObserveEvent::MessagesCompacted { .. }))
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
            .auto_compact_threshold = 0.;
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
async fn protected_overflow_admits_the_primary_request_without_starting_a_worker() {
    let (_bound, ctx, main, worker, _) = make_scenario(0, false).await;
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("eligible ".repeat(200)));
    let id = ctx
        .session
        .transcript
        .write()
        .append(BaseMessage::human("large constraint ".repeat(2000)));
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 8).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[0]
        .iter()
        .any(|message| message.content().contains("large constraint")));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 0);
    assert!(ctx.session.transcript.read().get(id).is_some());
}

#[tokio::test]
async fn failure_does_not_restart_the_same_generation() {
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
        "{result:?}"
    );
    assert!(step(&ctx).await.is_ok_and(|compacted| !compacted));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    assert!(main.requests.lock().is_empty());
    ctx.session
        .queue
        .push_async(QueuedMessage::prompt(
            MessageSource::UserInput,
            BaseMessage::human("continue after failed summary"),
        ))
        .await;
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 8).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[0]
        .iter()
        .any(|message| message.content().contains("large background")));
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    assert!(ctx.session.transcript.read().get(id).is_some());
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
async fn over_window_can_make_progress_on_distinct_ranges_without_spending_another_step() {
    let (_bound, ctx, main, worker, _) = make_scenario(0, false).await;
    {
        let mut history = ctx.session.transcript.write();
        history.append(BaseMessage::ai("x".repeat(20_000)));
        history.append(BaseMessage::human("do not cross"));
        history.append(BaseMessage::ai("y".repeat(20_000)));
    }
    // Exactly two primary calls fit the iteration budget, with no spare
    // iteration for a synthetic prompt or for either summary generation.
    let result = crate::agent::stages::run_react_loop(ctx, 2).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    let first = &requests[0];
    assert!(first[0].content().contains("RECOVERED"));
    assert_eq!(first[1].content(), "do not cross");
    assert!(first[2].content().contains("RECOVERED"));
    let inputs = worker.requests.lock();
    assert_eq!(inputs.len(), 2);
    let a = serde_json::to_string(&inputs[0]).unwrap();
    let b = serde_json::to_string(&inputs[1]).unwrap();
    let (x, y) = (
        |s: &str| s.contains("xxxxxxxxx") && !s.contains("yyyyyyyyy"),
        |s: &str| s.contains("yyyyyyyyy") && !s.contains("xxxxxxxxx"),
    );
    assert!((x(&a) && y(&b)) || (y(&a) && x(&b)));
}

#[tokio::test]
async fn adjacent_ranges_shrink_in_order_without_pinning_the_first_as_an_anchor() {
    let (_bound, mut ctx, main, _, _events) = make_scenario(0, false).await;
    let worker = Arc::new(SummaryModel {
        window: Some(8_000),
        ..Default::default()
    });
    ctx.compact.compact_llm = Some(worker.clone());
    // Either interval alone fits the worker. The primary needs both savings
    // to keep the user constraint and still fit its 3,840-token input budget.
    {
        let mut history = ctx.session.transcript.write();
        history.append(BaseMessage::human("keep".repeat(1_200)));
        history.append(BaseMessage::ai("x".repeat(11_600)));
        history.append(BaseMessage::ai("y".repeat(12_000)));
    }
    let result = crate::agent::stages::run_react_loop(ctx, 2).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    let inputs = worker.requests.lock();
    assert_eq!(inputs.len(), 2);
    assert!(serde_json::to_string(&inputs[0])
        .unwrap()
        .contains("xxxxxxxxx"));
    assert!(serde_json::to_string(&inputs[1])
        .unwrap()
        .contains("yyyyyyyyy"));
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0][0].content(), "keep".repeat(1_200));
    assert!(requests[0][1].content().contains("RECOVERED"));
    assert!(requests[0][2].content().contains("RECOVERED"));
    assert!(requests[0].iter().any(|m| m.content() == "original task"));
}

#[tokio::test]
async fn repeated_final_projection_overflow_reuses_the_same_job_and_admits_without_restarting_failed_retry(
) {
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
    assert!(!step(&ctx).await.unwrap());
    assert!(super::admit_final_request(&ctx, 4_100).is_ok());
    assert_eq!(
        worker.calls.load(Ordering::SeqCst),
        2,
        "one initial generation and one bounded regeneration"
    );
    assert!(main.requests.lock().is_empty());
}

#[tokio::test]
async fn failed_largest_range_does_not_block_a_different_safe_reduction() {
    let (_bound, ctx, main, worker, _) = make_scenario(2, false).await;
    {
        let mut history = ctx.session.transcript.write();
        history.append(BaseMessage::ai("x".repeat(10_000)));
        history.append(BaseMessage::human("do not cross"));
        history.append(BaseMessage::ai("y".repeat(9_000)));
    }
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    complete(&ctx, &worker).await;
    assert!(matches!(
        step(&ctx).await,
        Err(AgentError::CompactRecoveryExhausted { .. })
    ));

    // A later prompt still fits after summarizing only the second interval.
    let result = crate::agent::stages::run_react_loop(ctx, 2).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    let requests = main.requests.lock();
    assert_eq!(requests.len(), 2);
    let first = &requests[0];
    assert_eq!(first[0].content(), "x".repeat(10_000));
    assert_eq!(first[1].content(), "do not cross");
    assert!(first[2].content().contains("RECOVERED"));
    let jobs = worker.requests.lock();
    assert_eq!(jobs.len(), 3);
    let last = serde_json::to_string(&jobs[2]).unwrap();
    assert!(last.contains("yyyyyyyyy") && !last.contains("xxxxxxxxx"));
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
async fn compaction_work_reaches_target_watermark_and_widens_trigger_interval() {
    const WINDOW: u32 = 20_000;
    const THRESHOLD: u64 = 19_000;
    const TARGET: u64 = 12_000;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    {
        let mut history = ctx.session.transcript.write();
        for i in 0..4 {
            if i > 0 {
                history.append(BaseMessage::human(format!("barrier {i}")));
            }
            history.append(BaseMessage::ai(format!("{i}").repeat(19_100)));
        }
    }
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    let initial = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!((THRESHOLD..=19_200).contains(&initial), "initial={initial}");
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    complete(&ctx, &worker).await;

    // Publishing the first segment meets the target gap only partially, so
    // the same compaction work chains another distinct safe segment.
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after_target = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(
        after_target <= TARGET,
        "after_target={after_target} target={TARGET}"
    );

    // No immediate re-trigger without new pressure.
    assert!(!step(&ctx).await.unwrap());
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);

    // Ordinary per-turn growth below the threshold does not start another work.
    for _ in 0..3 {
        let before = ctx
            .compact
            .token_tracker
            .read()
            .estimated_context_tokens()
            .unwrap();
        ctx.session
            .transcript
            .write()
            .append(BaseMessage::ai("g".repeat(2_400)));
        assert!(!step(&ctx).await.unwrap());
        let after_growth = ctx
            .compact
            .token_tracker
            .read()
            .estimated_context_tokens()
            .unwrap();
        assert!(after_growth > before);
        assert!(after_growth < THRESHOLD);
        assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    }

    // Crossing the threshold again starts a new work only after that growth.
    let current = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    let need = THRESHOLD.saturating_sub(current) + 50;
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::ai("h".repeat(need as usize * 4)));
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 3);
    complete(&ctx, &worker).await;
}

#[tokio::test]
async fn configured_target_watermark_controls_chained_segment_count() {
    const WINDOW: u32 = 20_000;
    const TARGET: u64 = 8_000;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .auto_compact_target = 0.40;
    {
        let mut history = ctx.session.transcript.write();
        for i in 0..4 {
            if i > 0 {
                history.append(BaseMessage::human(format!("barrier {i}")));
            }
            history.append(BaseMessage::ai(format!("{i}").repeat(19_100)));
        }
    }
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    complete(&ctx, &worker).await;
    for expected in 2..=3 {
        assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
        tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
            .await
            .unwrap();
        assert_eq!(worker.calls.load(Ordering::SeqCst), expected);
        complete(&ctx, &worker).await;
    }
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(after <= TARGET, "after={after} target={TARGET}");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn threshold_trigger_accepts_fragmented_history_below_single_run_floor() {
    const WINDOW: u32 = 20_000;
    let (_bound, mut ctx, _main, worker, _events) = make_scenario(0, false).await;
    ctx.compact.context_budget = Some(ContextBudget::new(WINDOW));
    {
        let config = ctx.compact.compact_config.as_mut().unwrap();
        config.auto_compact_threshold = 0.5;
        config.auto_compact_target = 0.4;
    }
    {
        let mut history = ctx.session.transcript.write();
        for i in 0..7 {
            if i > 0 {
                history.append(BaseMessage::human(format!("barrier {i}")));
            }
            history.append(BaseMessage::ai("x".repeat(6_000)));
        }
    }
    worker.paused.store(true, Ordering::SeqCst);
    // Each run saves ~1,500 tokens (< 10% of the window), but their total
    // reclaimable history exceeds the 2,000-token proactive floor.
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .expect("fragmented reclaimable history must still start a work");
    assert_eq!(worker.calls.load(Ordering::SeqCst), 1);
    complete(&ctx, &worker).await;
    assert!(matches!(step(&ctx).await, Err(AgentError::CompactPending)));
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert_eq!(worker.calls.load(Ordering::SeqCst), 2);
    complete(&ctx, &worker).await;
    assert!(step(&ctx).await.unwrap());
    let after = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap();
    assert!(after <= 8_000, "after={after}");
}
