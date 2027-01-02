use crate::agent::react::{AgentOutput, ReactLLM, Reasoning};

use crate::agent::stages::ExecutionEntryOrigin;
use crate::agent::stages::InvocationContext;
use crate::agent::stages::LoopResult;
use crate::agent::stages::StageContext;
use crate::error::{AgentError, AgentResult};
use crate::messages::{BaseMessage, MessageContent};
use crate::middleware::capabilities as hook_state;
use crate::middleware::{Middleware, MiddlewareChain};
use crate::session::queue::{MessageSource, QueuedMessage};
use crate::session::store::FrozenContext;
use crate::session::tool_catalog::StartupToolUpdate;
use crate::session::Session;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Clone, Copy)]
enum PendingHook {
    BeforeInput,
    Startup,
    ReasonCatalog,
    AfterAgent,
    BeforeTool,
    AfterTool,
    AfterToolsBatch,
}

struct BlockingMiddleware {
    hook: PendingHook,
    entered: Arc<Notify>,
}

impl BlockingMiddleware {
    async fn block(&self) -> AgentResult<()> {
        self.entered.notify_one();
        std::future::pending().await
    }
}

#[async_trait::async_trait]
impl Middleware for BlockingMiddleware {
    fn name(&self) -> &str {
        "blocking-cancel-regression"
    }

    async fn before_input(&self, state: &mut dyn hook_state::BeforeInputState) -> AgentResult<()> {
        if matches!(self.hook, PendingHook::BeforeInput) {
            let original = state.messages()[0].clone();
            assert!(state.replace_message(
                original.clone_with_content(MessageContent::text("prepared input"))
            ));
            return self.block().await;
        }
        Ok(())
    }

    fn system_mcp(&self) -> Option<&dyn hook_state::SystemMcp> {
        Some(self)
    }

    async fn before_reason_catalog(
        &self,
        _state: &mut dyn hook_state::CatalogState,
    ) -> AgentResult<()> {
        if matches!(self.hook, PendingHook::ReasonCatalog) {
            return self.block().await;
        }
        Ok(())
    }

    async fn before_tools_batch(
        &self,
        _state: &mut dyn hook_state::BeforeToolState,
        calls: &[crate::agent::react::ToolCall],
    ) -> Vec<AgentResult<crate::agent::react::ToolCall>> {
        if matches!(self.hook, PendingHook::BeforeTool) {
            self.entered.notify_one();
            return std::future::pending().await;
        }
        calls.iter().cloned().map(Ok).collect()
    }

    async fn after_tool(
        &self,
        _state: &mut dyn hook_state::AfterToolState,
        _call: &crate::agent::react::ToolCall,
        _result: &crate::agent::react::ToolResult,
    ) -> AgentResult<()> {
        if matches!(self.hook, PendingHook::AfterTool) {
            return self.block().await;
        }
        Ok(())
    }

    async fn after_tools_batch(
        &self,
        _state: &mut dyn hook_state::AfterToolsBatchState,
        _results: &[(
            crate::agent::react::ToolCall,
            crate::agent::react::ToolResult,
        )],
    ) -> AgentResult<()> {
        if matches!(self.hook, PendingHook::AfterToolsBatch) {
            return self.block().await;
        }
        Ok(())
    }

    async fn after_agent(
        &self,
        _state: &mut dyn hook_state::AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        if matches!(self.hook, PendingHook::AfterAgent) {
            self.block().await?;
        }
        Ok(output.clone())
    }
}

struct FinalAnswer;

#[async_trait::async_trait]
impl ReactLLM for FinalAnswer {
    async fn generate_reasoning(
        &self,
        _messages: &[BaseMessage],
        _tools: &[&dyn crate::tools::BaseTool],
        _streaming: Option<crate::agent::react::StreamingContext>,
    ) -> AgentResult<Reasoning> {
        Ok(Reasoning::with_answer("", "done"))
    }
}

async fn cancel_pending_hook(hook: PendingHook) {
    let session = Session::new(
        Arc::from("/tmp/cancel-hooks"),
        FrozenContext::builder().build(),
        None,
    );
    let mut context = StageContext::new(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    );
    let entered = Arc::new(Notify::new());
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(BlockingMiddleware {
        hook,
        entered: entered.clone(),
    }));
    context.runtime.middleware_chain = Arc::new(chain);
    context.runtime.llm = Arc::new(FinalAnswer);
    context.session.queue.push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human(MessageContent::text("original input")),
    ));
    let cancel = context.session.turn.cancel_token.clone();
    let catalog = context.runtime.tool_catalog.clone();
    let before = catalog.snapshot();
    let mut execution = Box::pin(crate::agent::stages::run_react_loop(context, 10));
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            _ = entered.notified() => {},
            result = execution.as_mut() => panic!("hook never entered: {result:?}"),
        }
    })
    .await
    .expect("hook must be entered");
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_millis(200), execution)
        .await
        .expect("cancel must interrupt a pending middleware hook");
    assert!(matches!(result, LoopResult::Interrupted), "{result:?}");
    if matches!(hook, PendingHook::BeforeInput) {
        assert_eq!(
            session.transcript().read().visible_messages()[0]
                .content()
                .to_string(),
            "prepared input"
        );
    }
    if matches!(hook, PendingHook::Startup) {
        assert!(
            Arc::ptr_eq(&before, &catalog.snapshot()),
            "cancelled startup must discard staged tools"
        );
    }

    let next_turn = crate::session::attempt::AttemptContext::new(
        Arc::from("/tmp/cancel-hooks"),
        Arc::new(tokio_util::sync::CancellationToken::new()),
    );
    let mut next = StageContext::new(next_turn, session.transcript(), session.queue().clone());
    next.runtime.llm = Arc::new(FinalAnswer);
    next.session.queue.push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human(MessageContent::text("next prompt")),
    ));
    let result = crate::agent::stages::run_react_loop(next, 10).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
}

#[tokio::test]
async fn cancel_pending_before_input_preserves_prepared_input() {
    cancel_pending_hook(PendingHook::BeforeInput).await;
}

#[tokio::test]
async fn cancel_pending_startup_gate() {
    cancel_pending_hook(PendingHook::Startup).await;
}

#[tokio::test]
async fn cancel_pending_after_agent() {
    cancel_pending_hook(PendingHook::AfterAgent).await;
}

#[tokio::test]
async fn cancel_pending_reason_catalog() {
    cancel_pending_hook(PendingHook::ReasonCatalog).await;
}

#[tokio::test]
async fn cancel_pending_batch_approval_preserves_result_count() {
    let session = Session::new(
        Arc::from("/tmp/cancel-approval"),
        FrozenContext::builder().build(),
        None,
    );
    let mut context = StageContext::new(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    );
    let entered = Arc::new(Notify::new());
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(BlockingMiddleware {
        hook: PendingHook::BeforeTool,
        entered: entered.clone(),
    }));
    context.runtime.middleware_chain = Arc::new(chain);
    let calls = vec![
        crate::agent::react::ToolCall::new("first", "Read", serde_json::json!({})),
        crate::agent::react::ToolCall::new("second", "Read", serde_json::json!({})),
    ];
    let invocation = InvocationContext::from_stage(
        &context,
        ExecutionEntryOrigin::ModelBatch,
        context.session.turn.cancel_token.as_ref().clone(),
        None,
    );
    let no_bound_targets = std::collections::HashMap::new();
    let mut baselines = std::collections::HashMap::new();
    let mut approval = Box::pin(
        crate::agent::stages::middleware_runner::run_before_bound_tools_batch(
            &invocation,
            &calls,
            &no_bound_targets,
            &mut baselines,
        ),
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            _ = entered.notified() => {},
            _ = approval.as_mut() => panic!("approval must wait"),
        }
    })
    .await
    .expect("the timeout fixture result is required for this assertion");
    context.session.turn.cancel_token.cancel();
    let results = tokio::time::timeout(Duration::from_millis(200), approval)
        .await
        .expect("the timeout fixture result is required for this assertion");
    assert_eq!(results.len(), calls.len());
    assert!(results
        .iter()
        .all(|result| matches!(result, Err(AgentError::Interrupted))));
}

struct CompletedTool;

#[async_trait::async_trait]
impl crate::tools::BaseTool for CompletedTool {
    fn name(&self) -> &str {
        "CompletedTool"
    }

    fn description(&self) -> &str {
        "cancel regression"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({})
    }

    async fn invoke(
        &self,
        _input: serde_json::Value,
        _context: crate::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok("completed tool output".into())
    }
}

async fn cancel_pending_tool_postprocessing(hook: PendingHook) {
    let session = Session::new(
        Arc::from("/tmp/cancel-tool-postprocessing"),
        FrozenContext::builder().build(),
        None,
    );
    let mut context = StageContext::new(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    );
    let entered = Arc::new(Notify::new());
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(BlockingMiddleware {
        hook,
        entered: entered.clone(),
    }));
    context.runtime.middleware_chain = Arc::new(chain);
    context
        .runtime
        .tools
        .write()
        .insert("CompletedTool".into(), Arc::new(CompletedTool));
    let catalog = context
        .runtime
        .tool_catalog
        .pin_working_tools(&context.runtime.tools.read())
        .expect("the pin working tools fixture result is required for this assertion");
    let reasoning = Reasoning::with_tools(
        "",
        vec![crate::agent::react::ToolCall::new(
            "completed-call",
            "CompletedTool",
            serde_json::json!({}),
        )],
    );
    let mut dispatch = Box::pin(crate::agent::stages::tool_dispatch::dispatch_tools(
        &context,
        &reasoning,
        &catalog,
        &context.session.turn.cancel_token,
    ));
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::select! {
            _ = entered.notified() => {},
            result = dispatch.as_mut() => panic!("postprocessing must wait: {}", result.is_ok()),
        }
    })
    .await
    .expect("the timeout fixture result is required for this assertion");
    context.session.turn.cancel_token.cancel();
    let result = tokio::time::timeout(Duration::from_millis(200), dispatch)
        .await
        .expect("the timeout fixture result is required for this assertion");
    assert!(matches!(result, Err(AgentError::Interrupted)));
    assert!(
        session
            .transcript()
            .read()
            .visible_messages()
            .iter()
            .any(|message| {
                matches!(message, BaseMessage::Tool { .. })
                    && message.content() == "completed tool output"
            }),
        "cancel must preserve the tool result completed before the hook"
    );
}

#[tokio::test]
async fn cancel_pending_after_tool_preserves_completed_result() {
    cancel_pending_tool_postprocessing(PendingHook::AfterTool).await;
}

#[tokio::test]
async fn cancel_pending_after_tools_batch_preserves_completed_result() {
    cancel_pending_tool_postprocessing(PendingHook::AfterToolsBatch).await;
}

#[tokio::test]
async fn cancelled_startup_does_not_poll_or_commit_candidate() {
    let session = Session::new(
        Arc::from("/tmp/cancel-startup"),
        FrozenContext::builder().build(),
        None,
    );
    let context = StageContext::new(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    );
    let before = context.runtime.tool_catalog.snapshot();
    context.session.turn.cancel_token.cancel();
    let result = crate::agent::stages::middleware_runner::ensure_system_mcp(&context).await;
    assert!(matches!(result, Err(AgentError::Interrupted)));
    assert!(Arc::ptr_eq(
        &before,
        &context.runtime.tool_catalog.snapshot()
    ));
}

#[async_trait::async_trait]
impl hook_state::SystemMcp for BlockingMiddleware {
    async fn ensure_ready(&self, state: &mut dyn hook_state::StartupState) -> AgentResult<()> {
        if matches!(self.hook, PendingHook::Startup) {
            state.stage_startup_tools(StartupToolUpdate {
                tools: Vec::new(),
                required: Vec::new(),
            })?;
            return self.block().await;
        }
        Ok(())
    }
}
