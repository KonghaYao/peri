//! 输出截断必须继续或明确停止，不能提交为成功。

use crate::agent::react::ReactLLM;
use crate::agent::react::{AgentOutput, Reasoning, StreamingContext, ToolCall};
use crate::agent::stages::context::StageContext;
use crate::agent::stages::LoopResult;
use crate::error::AgentResult;
use crate::messages::BaseMessage;
use crate::middleware::capabilities::AfterAgentState;
use crate::middleware::chain::MiddlewareChain;
use crate::middleware::Middleware;
use crate::session::queue::MessageSource;
use crate::session::store::FrozenContext;
use crate::session::QueuedMessage;
use crate::session::Session;
use crate::tools::BaseTool;
use parking_lot::RwLock;
use peri_model::{
    ContentBlock as ModelContentBlock, ModelCapabilities, ModelMessage, ModelRequest,
    ModelResponse, ModelStream, ModelStreamEvent,
};
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;

struct ScriptedModel {
    responses: parking_lot::Mutex<VecDeque<Reasoning>>,
    requests: parking_lot::Mutex<Vec<Vec<BaseMessage>>>,
    cancel_on_call: Option<usize>,
    tool_executions: Arc<AtomicUsize>,
}

struct CountingTool(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl BaseTool for CountingTool {
    fn name(&self) -> &str {
        "Count"
    }
    fn description(&self) -> &str {
        "Record one execution"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    fn is_direct(&self) -> bool {
        true
    }
    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: crate::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok("executed".into())
    }
}

#[async_trait::async_trait]
impl ReactLLM for ScriptedModel {
    async fn generate_reasoning(
        &self,
        messages: &[BaseMessage],
        _tools: &[&dyn BaseTool],
        streaming: Option<StreamingContext>,
    ) -> AgentResult<Reasoning> {
        let call = {
            let mut requests = self.requests.lock();
            requests.push(messages.to_vec());
            requests.len()
        };
        if self.cancel_on_call == Some(call) {
            streaming
                .expect("the streaming fixture result is required for this assertion")
                .cancel
                .cancel();
        }
        Ok(self.responses.lock().pop_front().expect("不得额外请求模型"))
    }

    fn model_name(&self) -> String {
        "scripted-truncation-model".into()
    }
}

/// 内联日志捕获（本文件专用，不引入 workspace 级测试工具）。
///
/// 截断耗尽的 `warn!` 在 `run_react_loop` 内联执行、由测试线程轮询，
/// 因此线程局部 `set_default` 订阅即可捕获；`with_max_level(WARN)` 同时
/// 证明该记录在默认可见级别下出现。
#[derive(Clone, Default)]
struct LogCapture(Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogCapture {
    fn text(&self) -> String {
        String::from_utf8_lossy(self.0.lock().as_slice()).into_owned()
    }

    fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync {
        let sink = self.clone();
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || sink.clone())
            .finish()
    }
}

struct CompletionCounter(Arc<AtomicUsize>);

#[async_trait::async_trait]
impl Middleware for CompletionCounter {
    fn name(&self) -> &str {
        "completion_counter"
    }

    async fn after_agent(
        &self,
        _state: &mut dyn AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(output.clone())
    }
}

fn make_interrupted(text: &str, max_attempts: u32) -> Reasoning {
    let mut response = Reasoning::with_answer(text, text);
    response.source_message = Some(BaseMessage::ai(text));
    response.stream_interruption = Some(crate::agent::react::StreamInterruption {
        error: peri_model::ModelError::stream_interrupted(Some("anthropic"), Some("req-partial")),
        attempts: 1,
        max_attempts,
    });
    response
}

/// 配额耗尽等明确终态保留部分输出，不能触发自动续跑或成功 hook。
#[tokio::test]
async fn test_terminal_provider_failure_preserves_partial_without_continuation() {
    let mut partial = make_interrupted("partial before quota failure", 10);
    partial
        .stream_interruption
        .as_mut()
        .expect("the as mut fixture result is required for this assertion")
        .error = peri_model::ModelError::protocol(peri_model::ProtocolErrorKind::ProviderTerminal);
    let source = partial
        .source_message
        .clone()
        .expect("the clone fixture result is required for this assertion");
    let (ctx, model, completions) = make_context(vec![partial], None);
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
    assert!(
        matches!(result, LoopResult::Error(crate::error::AgentError::ModelError(ref error))
        if error.is_terminal_provider_failure()),
        "{result:?}"
    );
    assert_eq!(model.requests.lock().len(), 1);
    assert_eq!(model.tool_executions.load(Ordering::SeqCst), 0);
    assert_eq!(completions.load(Ordering::SeqCst), 0);
    assert!(ctx.session.queue.is_empty_sync());
    assert_eq!(
        ctx.session
            .transcript
            .read()
            .visible_messages()
            .iter()
            .filter(|message| message.id() == source.id() && message.content() == source.content())
            .count(),
        1
    );
}

/// [回归测试] 中断后的部分消息进入下一轮历史，完成 hook 只在恢复成功后运行。
#[tokio::test]
async fn test_stream_interruption_continues_from_saved_message() {
    let partial = make_interrupted("部分正文", 2);
    let source = partial
        .source_message
        .clone()
        .expect("the clone fixture result is required for this assertion");
    let (ctx, model, completions) =
        make_context(vec![partial, Reasoning::with_answer("", "done")], None);
    let result = crate::agent::stages::run_react_loop(ctx, 10).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    let requests = model.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[1]
        .iter()
        .any(|m| m.id() == source.id() && m.content() == source.content()));
    assert!(requests[1].iter().any(|m| m
        .content()
        .to_string()
        .contains("参数被截断的工具调用需要重新发起")));
    assert_eq!(completions.load(Ordering::SeqCst), 1);
}

/// [回归测试] 预算取事件而非另立常量，耗尽仍保留最后一条部分响应和错误事实。
///
/// 末尾的 0 次断言只是守卫：本用例的响应是 `EndTurn`，截断分支本就不可达；
/// "`failure=Some` 的耗尽终态不重复记录"由
/// `test_stream_recovery_exhaustion_preempts_truncation_record` 真正锁定。
#[tokio::test]
async fn test_stream_interruption_exhausts_event_budget() {
    let capture = LogCapture::default();
    let _subscriber = tracing::subscriber::set_default(capture.subscriber());
    for budget in [1, 2, 4] {
        let (ctx, model, completions) = make_context(
            (0..budget)
                .map(|_| make_interrupted("partial", budget))
                .collect(),
            None,
        );
        let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
        match result {
            LoopResult::Error(crate::error::AgentError::StreamRecoveryExhausted {
                attempts,
                source,
            }) => {
                assert_eq!(attempts, budget as usize);
                assert_eq!(source.diagnostic().category_name(), "stream_interrupted");
                assert_eq!(source.request_id(), Some("req-partial"));
            }
            other => panic!("预期恢复耗尽：{other:?}"),
        }
        assert_eq!(model.requests.lock().len(), budget as usize);
        assert_eq!(completions.load(Ordering::SeqCst), 0);
        assert!(ctx.session.queue.is_empty_sync());
        assert_eq!(
            ctx.session
                .transcript
                .read()
                .visible_messages()
                .iter()
                .filter(|m| matches!(m, BaseMessage::Ai { .. }))
                .count(),
            budget as usize
        );
    }
    let logs = capture.text();
    assert_eq!(
        logs.matches("连续无工具截断耗尽续跑预算").count(),
        0,
        "StreamRecoveryExhausted 不得产生第二条截断记录: {logs}"
    );
}

/// [回归测试] `failure=Some` 终态优先于截断分支：同一响应同时满足"流中断"与
/// "无工具 MaxTokens 截断"时，恢复预算耗尽必须返回 `StreamRecoveryExhausted`
/// （该终态经 v2_execute 的 fatal `error!` 记录），不得落到截断 `warn!`，
/// 否则同一终态会出现两条记录。
#[tokio::test]
async fn test_stream_recovery_exhaustion_preempts_truncation_record() {
    let capture = LogCapture::default();
    let _subscriber = tracing::subscriber::set_default(capture.subscriber());
    let mut response = make_interrupted("partial", 1);
    response.stop_reason = peri_model::StopReason::MaxTokens;
    let (ctx, model, completions) = make_context(vec![response], None);
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
    assert!(
        matches!(
            result,
            LoopResult::Error(crate::error::AgentError::StreamRecoveryExhausted {
                attempts: 1,
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(model.requests.lock().len(), 1, "耗尽后不得再请求模型");
    assert_eq!(completions.load(Ordering::SeqCst), 0);
    assert!(
        ctx.session.queue.is_empty_sync(),
        "耗尽后不能留下额外续跑请求"
    );
    let logs = capture.text();
    assert_eq!(
        logs.matches("连续无工具截断耗尽续跑预算").count(),
        0,
        "failure=Some 终态不得同时产生截断 warn: {logs}"
    );
}

#[tokio::test]
async fn test_stream_interruption_respects_cancel_and_iteration_limit() {
    let (ctx, _, completions) = make_context(vec![make_interrupted("partial", 4)], Some(1));
    assert!(matches!(
        crate::agent::stages::run_react_loop(ctx, 10).await,
        LoopResult::Interrupted
    ));
    assert_eq!(completions.load(Ordering::SeqCst), 0);
    let (ctx, model, completions) = make_context(vec![make_interrupted("partial", 4)], None);
    assert!(matches!(
        crate::agent::stages::run_react_loop(ctx, 1).await,
        LoopResult::Error(crate::error::AgentError::MaxIterationsExceeded(1))
    ));
    assert_eq!(model.requests.lock().len(), 1);
    assert_eq!(completions.load(Ordering::SeqCst), 0);
}

/// [回归测试] 续跑提醒必须是可信、必达的 Defer，而不是用户消息或 Info。
#[test]
fn test_stream_interruption_reminder_contract() {
    use crate::session::queue::{MessageKind, QueuedPayload};
    use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};
    let (ctx, _, _) = make_context(vec![], None);
    ctx.session.queue.drain_all_sync();
    futures::executor::block_on(
        crate::agent::stages::enqueue_stream_interruption_continuation(&ctx),
    )
    .expect("continuation must be accepted");
    let execution = ctx.session.turn.execution_binding();
    assert!(ctx.session.queue.has_required_for_run_sync(&execution));
    assert!(!ctx.session.queue.has_ensure_processing_sync());
    let queued = ctx.session.queue.drain_all_sync();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, MessageKind::Defer);
    assert_eq!(queued[0].source, MessageSource::SystemInjected);
    assert_eq!(
        queued[0].policy,
        peri_acp_types::session::MessagePolicy::continue_current_run(execution)
    );
    let QueuedPayload::SystemReminder(trusted) = &queued[0].payload else {
        panic!("必须保留可信来源")
    };
    let reminder = trusted.as_reminder();
    assert_eq!(reminder.category, ReminderCategory::Guidance);
    assert_eq!(reminder.source.0, "model_runtime");
    assert_eq!(reminder.kind, "stream_interrupted");
    assert_eq!(reminder.severity, ReminderSeverity::Warning);
    assert_eq!(reminder.delivery, ReminderDelivery::Required);
}

/// [回归测试] 完整工具仍执行一次，但不能重置本轮中断恢复预算。
#[tokio::test]
async fn test_stream_interruption_tool_progress_does_not_reset_budget() {
    let tool = Reasoning::with_tools(
        "",
        vec![ToolCall::new("call-1", "Count", serde_json::json!({}))],
    );
    let (ctx, model, completions) = make_context(
        vec![make_interrupted("a", 2), tool, make_interrupted("b", 2)],
        None,
    );
    assert!(matches!(
        crate::agent::stages::run_react_loop(ctx, 10).await,
        LoopResult::Error(crate::error::AgentError::StreamRecoveryExhausted { attempts: 2, .. })
    ));
    assert_eq!(model.requests.lock().len(), 3);
    assert_eq!(model.tool_executions.load(Ordering::SeqCst), 1);
    assert_eq!(completions.load(Ordering::SeqCst), 0);
}

/// 走真实 `AgentModelBridge`：第一次无正文中断（仅思考 + 半截工具），第二次正常完成。
struct InterruptedThenDone {
    requests: parking_lot::Mutex<Vec<ModelRequest>>,
}

#[async_trait::async_trait]
impl peri_model::Model for InterruptedThenDone {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<ModelStream> {
        let call = {
            let mut requests = self.requests.lock();
            requests.push(request);
            requests.len()
        };
        let events = if call == 1 {
            // cut_tool_use / 纯思考形态：可见标志已置位，但正文为空。
            vec![
                Ok(ModelStreamEvent::ReasoningDelta {
                    text: "先想一下".into(),
                }),
                Ok(ModelStreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call-partial".into()),
                    name: Some("Count".into()),
                    arguments_delta: "{\"".into(),
                }),
                Ok(ModelStreamEvent::Interrupted {
                    error: peri_model::ModelError::stream_interrupted(
                        Some("anthropic"),
                        Some("req-cut"),
                    ),
                    attempts: 1,
                    max_attempts: 2,
                }),
            ]
        } else {
            let response = ModelResponse::try_new(
                ModelMessage::assistant_text("done"),
                peri_model::StopReason::EndTurn,
                None,
                None,
            )
            .expect("valid response");
            vec![Ok(ModelStreamEvent::Completed(response))]
        };
        Ok(ModelStream::with_parent_cancellation(
            futures::stream::iter(events),
            cancellation,
        ))
    }
}

struct BridgeHarness {
    ctx: StageContext,
    model: Arc<InterruptedThenDone>,
    completions: Arc<AtomicUsize>,
    tool_executions: Arc<AtomicUsize>,
}

fn make_bridge_harness() -> BridgeHarness {
    let session = Session::new(
        Arc::from("/tmp/stream-interruption-test"),
        FrozenContext::builder().build(),
        None,
    );
    let model = Arc::new(InterruptedThenDone {
        requests: parking_lot::Mutex::new(Vec::new()),
    });
    let bridge = crate::agent::model_bridge::AgentModelBridge::new(model.clone());
    let tool_executions = Arc::new(AtomicUsize::new(0));
    let mut tools: BTreeMap<String, Arc<dyn BaseTool>> = BTreeMap::new();
    tools.insert(
        "Count".into(),
        Arc::new(CountingTool(tool_executions.clone())),
    );
    let completions = Arc::new(AtomicUsize::new(0));
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(CompletionCounter(completions.clone())));
    let ctx = StageContext::builder(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_llm(Arc::new(bridge))
    .with_tools(Arc::new(RwLock::new(tools)))
    .with_middleware_chain(Arc::new(chain))
    .build();
    ctx.session.queue.push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human("finish the task"),
    ));
    BridgeHarness {
        ctx,
        model,
        completions,
        tool_executions,
    }
}

fn assistant_texts(request: &ModelRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::Assistant { content, .. } => Some(
                content
                    .iter()
                    .filter_map(|block| match block {
                        ModelContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect()
}

/// [回归测试] 无正文中断（只收到思考或半截工具）不得把空 assistant 消息写进规范历史。
///
/// 历史背景：`Interrupted` 分支曾无条件挂 `source_message`，正文为空时会写入空
/// assistant 消息；provider 编码后得到空 text block，Anthropic 以 400
/// `text content blocks must be non-empty` 拒收，使本可续跑的断流变成下一轮硬失败。
#[tokio::test]
async fn test_stream_interruption_without_text_keeps_history_clean() {
    let harness = make_bridge_harness();
    let result = crate::agent::stages::run_react_loop(harness.ctx.clone(), 10).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    let requests = harness.model.requests.lock();
    assert_eq!(requests.len(), 2, "无正文中断仍必须有界续跑");
    let texts = assistant_texts(&requests[1]);
    assert!(
        texts.is_empty(),
        "下一轮请求不得包含空 assistant 消息：{texts:?}"
    );
    assert!(
        serde_json::to_string(&requests[1])
            .expect("request serializes")
            .contains("参数被截断的工具调用需要重新发起"),
        "续跑必须靠可信提醒驱动"
    );
    drop(requests);
    let transcript = harness.ctx.session.transcript.read();
    let visible = transcript.visible_messages();
    assert!(
        visible
            .iter()
            .all(|message| !matches!(message, BaseMessage::Ai { .. })
                || !message.message_content().is_empty()),
        "空 assistant 消息不得进入规范历史"
    );
    assert_eq!(
        harness.tool_executions.load(Ordering::SeqCst),
        0,
        "半截工具参数不得执行"
    );
    assert_eq!(
        harness.completions.load(Ordering::SeqCst),
        1,
        "只有恢复成功才触发完成 hook"
    );
}

fn make_truncated(answer: &str) -> Reasoning {
    let mut response = Reasoning::with_answer("unfinished thinking", answer);
    response.stop_reason = peri_model::StopReason::MaxTokens;
    response
}

#[tokio::test]
async fn unconfirmed_model_termination_cannot_finish_or_run_tools() {
    let mut filtered = Reasoning::with_answer("", "partial");
    filtered.stop_reason = peri_model::StopReason::Other {
        value: "content_filter".into(),
    };
    let mut filtered_tool = Reasoning::with_tools(
        "",
        vec![ToolCall::new("filtered", "Count", serde_json::json!({}))],
    );
    filtered_tool.stop_reason = filtered.stop_reason.clone();
    let empty_tools = Reasoning::with_tools("", Vec::new());
    let mut hidden = Reasoning::with_answer("thinking", "");
    hidden.source_message = Some(BaseMessage::ai(crate::messages::MessageContent::blocks(
        vec![crate::messages::ContentBlock::reasoning("thinking")],
    )));
    // 明确拒绝/过滤与不完整 ToolUse 仍是终态 Provider 错误。
    for response in [filtered, filtered_tool, empty_tools] {
        let (ctx, model, completions) = make_context(vec![response], None);
        let result = crate::agent::stages::run_react_loop(ctx.clone(), 2).await;
        assert!(
            matches!(result,
            LoopResult::Error(crate::error::AgentError::ModelError(ref error))
                if error.is_terminal_provider_failure()),
            "{result:?}"
        );
        assert_eq!(model.requests.lock().len(), 1);
        assert_eq!(model.tool_executions.load(Ordering::SeqCst), 0);
        assert_eq!(completions.load(Ordering::SeqCst), 0);
        let history = ctx.session.transcript.read();
        let messages = history.visible_messages();
        assert_eq!(messages.len(), 1);
        assert!(history.compact_protected_ids().contains(&messages[0].id()));
    }
    // 空/仅推理 EndTurn 仍拒绝伪装成功，但按可恢复模型错误交给 goal 恢复。
    for response in [hidden, Reasoning::with_answer("", "   \n")] {
        let (ctx, model, completions) = make_context(vec![response], None);
        let result = crate::agent::stages::run_react_loop(ctx.clone(), 2).await;
        let LoopResult::Error(error) = result else {
            panic!("empty end turn must not complete: {result:?}");
        };
        assert!(
            matches!(&error, crate::error::AgentError::ModelError(err) if !err.is_terminal_provider_failure()),
            "{error:?}"
        );
        assert_eq!(
            crate::goal::goal_recovery_reason(&error),
            Some("model_error")
        );
        assert_eq!(model.requests.lock().len(), 1);
        assert_eq!(model.tool_executions.load(Ordering::SeqCst), 0);
        assert_eq!(completions.load(Ordering::SeqCst), 0);
        let history = ctx.session.transcript.read();
        let messages = history.visible_messages();
        assert_eq!(messages.len(), 1);
        assert!(history.compact_protected_ids().contains(&messages[0].id()));
    }
}

#[tokio::test]
async fn media_only_answer_is_not_an_empty_end_turn() {
    let mut response = Reasoning::with_answer("", "");
    response.source_message = Some(BaseMessage::ai(crate::messages::MessageContent::blocks(
        vec![crate::messages::ContentBlock::image_url(
            "https://example.invalid/result.png",
        )],
    )));
    let (ctx, _, completions) = make_context(vec![response], None);
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 2).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(completions.load(Ordering::SeqCst), 1);
    assert!(ctx
        .session
        .transcript
        .read()
        .compact_protected_ids()
        .is_empty());
}

#[tokio::test]
async fn model_partial_turn_continues_without_completing_or_repeating_output() {
    let mut partial = Reasoning::with_answer("", "partial");
    partial.stop_reason = peri_model::StopReason::Continue;
    let (ctx, model, completions) =
        make_context(vec![partial, Reasoning::with_answer("", "done")], None);
    assert!(matches!(
        crate::agent::stages::run_react_loop(ctx, 10).await,
        LoopResult::Completed
    ));
    let requests = model.requests.lock();
    assert_eq!(requests.len(), 2);
    assert!(requests[1]
        .iter()
        .any(|message| message.content().to_string().contains("partial")));
    assert!(requests[1].iter().any(|message| message
        .content()
        .to_string()
        .contains("not the end of the turn")));
    assert_eq!(completions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn repeated_model_partial_turns_stop_at_the_continuation_budget() {
    let mut partial = Reasoning::with_answer("", "partial");
    partial.stop_reason = peri_model::StopReason::Continue;
    let (ctx, model, completions) = make_context(vec![partial; 3], None);
    assert!(matches!(
        crate::agent::stages::run_react_loop(ctx, 10).await,
        LoopResult::Error(crate::error::AgentError::OutputTruncated { attempts: 3 })
    ));
    assert_eq!(model.requests.lock().len(), 3);
    assert_eq!(completions.load(Ordering::SeqCst), 0);
}

fn make_context(
    responses: Vec<Reasoning>,
    cancel_on_call: Option<usize>,
) -> (StageContext, Arc<ScriptedModel>, Arc<AtomicUsize>) {
    let session = Session::new(
        Arc::from("/tmp/truncation-test"),
        FrozenContext::builder().build(),
        None,
    );
    let model = Arc::new(ScriptedModel {
        responses: parking_lot::Mutex::new(responses.into()),
        requests: parking_lot::Mutex::new(Vec::new()),
        cancel_on_call,
        tool_executions: Arc::new(AtomicUsize::new(0)),
    });
    let mut tools: BTreeMap<String, Arc<dyn BaseTool>> = BTreeMap::new();
    tools.insert(
        "Count".into(),
        Arc::new(CountingTool(model.tool_executions.clone())),
    );
    let completions = Arc::new(AtomicUsize::new(0));
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(CompletionCounter(completions.clone())));
    let ctx = StageContext::builder(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_llm(model.clone())
    .with_tools(Arc::new(RwLock::new(tools)))
    .with_middleware_chain(Arc::new(chain))
    .build();
    ctx.session.queue.push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human("finish the task"),
    ));
    (ctx, model, completions)
}

/// [回归测试] thinking-only 和半句正文截断都必须继续，只有完整回答触发 Stop hook。
#[tokio::test]
async fn test_truncation_continues_without_premature_completion() {
    for partial in ["", "I'll start exploring"] {
        let source = BaseMessage::ai(crate::messages::MessageContent::Blocks(vec![
            crate::messages::ContentBlock::reasoning_with_signature(
                "unfinished thinking",
                "fixture-signature",
            ),
            crate::messages::ContentBlock::text(partial),
        ]));
        let mut truncated = make_truncated(partial);
        truncated.source_message = Some(source.clone());
        let (ctx, model, completions) =
            make_context(vec![truncated, Reasoning::with_answer("", "done")], None);
        let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
        assert!(matches!(result, LoopResult::Completed), "{result:?}");
        let requests = model.requests.lock();
        assert_eq!(requests.len(), 2, "截断响应不能当作成功结束");
        let saved = requests[1]
            .iter()
            .find(|m| m.id() == source.id())
            .expect("续跑保留原始消息身份");
        assert_eq!(
            serde_json::to_value(saved)
                .expect("to_value must accept this test fixture representation"),
            serde_json::to_value(&source)
                .expect("to_value must accept this test fixture representation"),
            "正文、思考和签名块必须完整保留"
        );
        assert!(requests[1]
            .iter()
            .any(|m| m.content().to_string().contains("output token limit")));
        assert_eq!(completions.load(Ordering::SeqCst), 1);
        assert!(ctx
            .session
            .transcript
            .read()
            .visible_messages()
            .iter()
            .any(|m| m.content() == "done"));
    }
}

/// [回归测试] 连续截断只允许两次续跑，保留最后响应但不能调用完成 hook。
///
/// 耗尽终态经 v2_execute 分类为 `failure=None`（stop_reason=MaxTokens、
/// turn_status=Error），不会触发下游 fatal `error!`；本测试同时锁定
/// 循环出口恰好一条默认级别可见的 `warn!`（含 attempts / 模型名）。
#[tokio::test]
async fn test_truncation_repeated_responses_stop_with_bounded_attempts() {
    let capture = LogCapture::default();
    let _subscriber = tracing::subscriber::set_default(capture.subscriber());
    let (ctx, model, completions) = make_context(vec![make_truncated("partial"); 3], None);
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
    assert_eq!(model.requests.lock().len(), 3);
    assert!(
        matches!(
            result,
            LoopResult::Error(crate::error::AgentError::OutputTruncated { attempts: 3 })
        ),
        "{result:?}"
    );
    assert_eq!(completions.load(Ordering::SeqCst), 0);
    assert!(
        ctx.session.queue.is_empty_sync(),
        "耗尽后不能留下额外续跑请求"
    );
    assert_eq!(
        ctx.session
            .transcript
            .read()
            .visible_messages()
            .iter()
            .filter(|m| matches!(m, BaseMessage::Ai { .. }))
            .count(),
        3
    );
    let logs = capture.text();
    assert_eq!(
        logs.matches("连续无工具截断耗尽续跑预算").count(),
        1,
        "耗尽终态必须恰好产生一条记录: {logs}"
    );
    for expected in [
        "WARN",
        "attempts=3",
        "max_continuations=2",
        "model=scripted-truncation-model",
    ] {
        assert!(logs.contains(expected), "缺少 {expected}: {logs}");
    }
}

/// 完整工具结果是进展，必须继续且重置连续无工具截断预算。
#[tokio::test]
async fn test_truncation_complete_tool_call_continues_and_resets_budget() {
    let mut tool_response = Reasoning::with_tools(
        "",
        vec![ToolCall::new("call-1", "Count", serde_json::json!({}))],
    );
    tool_response.stop_reason = peri_model::StopReason::MaxTokens;
    let (ctx, model, completions) = make_context(
        vec![
            make_truncated("a"),
            make_truncated("b"),
            tool_response,
            make_truncated("c"),
            make_truncated("d"),
            Reasoning::with_answer("", "done"),
        ],
        None,
    );
    let result = crate::agent::stages::run_react_loop(ctx.clone(), 10).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(model.requests.lock().len(), 6);
    assert_eq!(completions.load(Ordering::SeqCst), 1);
    assert_eq!(
        model.tool_executions.load(Ordering::SeqCst),
        1,
        "真实分派只能执行一次工具副作用"
    );
    assert_eq!(
        ctx.session
            .transcript
            .read()
            .visible_messages()
            .iter()
            .filter(|m| matches!(m, BaseMessage::Tool { .. }))
            .count(),
        1,
        "工具调用不能在续跑时被重放"
    );
}

#[tokio::test]
async fn test_truncation_continuation_respects_cancel() {
    let (ctx, model, completions) = make_context(vec![make_truncated("partial"); 2], Some(2));
    let result = crate::agent::stages::run_react_loop(ctx, 10).await;
    assert!(matches!(result, LoopResult::Interrupted), "{result:?}");
    assert_eq!(model.requests.lock().len(), 2);
    assert_eq!(completions.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_truncation_continuation_respects_iteration_limit() {
    let (ctx, model, completions) = make_context(vec![make_truncated("partial")], None);
    let result = crate::agent::stages::run_react_loop(ctx, 1).await;
    assert!(
        matches!(
            result,
            LoopResult::Error(crate::error::AgentError::MaxIterationsExceeded(1))
        ),
        "{result:?}"
    );
    assert_eq!(model.requests.lock().len(), 1);
    assert_eq!(completions.load(Ordering::SeqCst), 0);
}
