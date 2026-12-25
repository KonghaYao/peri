use super::*;
use crate::tool_search::{ExecuteExtraTool, ExecuteExtraToolResolver, TOOL_INVOKE_NAME};
use parking_lot::RwLock;
use peri_acp_types::workspace_execution::WorkspaceRuntime;
use peri_agent::{
    agent::{
        react::{ReactLLM, Reasoning, StreamingContext},
        stages::{
            run_react_loop, tool_dispatch::dispatch_tools, LoopResult, SharedToolMap, StageContext,
        },
    },
    messages::BaseMessage,
    middleware::MiddlewareChain,
    session::{
        queue::{MessageSource, QueuedMessage},
        FrozenContext, Session,
    },
};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio_util::sync::CancellationToken;

fn middleware() -> WorkspaceSwitchMiddleware {
    WorkspaceSwitchMiddleware::new(
        "main".into(),
        WorkspaceSlot::new(
            WorkspaceRuntime {
                target_id: "local".into(),
                ..Default::default()
            },
            vec!["local".into(), "build".into()],
        ),
    )
}

fn propose() -> ToolCall {
    ToolCall::new("call", RESTART_WORKSPACE_TOOL, json!({"targetId":"build"}))
}

#[derive(Default)]
struct ProposeOnce(AtomicUsize);

#[async_trait]
impl ReactLLM for ProposeOnce {
    async fn generate_reasoning(
        &self,
        _messages: &[BaseMessage],
        _tools: &[&dyn BaseTool],
        _streaming: Option<StreamingContext>,
    ) -> AgentResult<Reasoning> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(Reasoning::with_tools("", vec![propose()]))
        } else {
            Ok(Reasoning::with_answer("", "unexpected second request"))
        }
    }
}

struct Peer;

#[async_trait]
impl BaseTool for Peer {
    fn name(&self) -> &str {
        "Peer"
    }
    fn description(&self) -> &str {
        "Must never run in a proposal batch"
    }
    fn parameters(&self) -> Value {
        json!({"type":"object"})
    }
    async fn invoke(
        &self,
        _input: Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        panic!("peer must be rejected before execution")
    }
}

fn context(mw: &WorkspaceSwitchMiddleware, id: &str, model: Arc<ProposeOnce>) -> StageContext {
    let session = Session::new(Arc::from("/tmp/ws"), FrozenContext::builder().build(), None);
    session.queue().push_sync(QueuedMessage::prompt(
        MessageSource::UserInput,
        BaseMessage::human("switch"),
    ));
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(WorkspaceSwitchMiddleware(mw.0.clone())));
    let tools: SharedToolMap = Arc::new(RwLock::new(
        chain
            .collect_tools("/tmp/ws")
            .into_iter()
            .map(|t| (t.name().to_owned(), Arc::<dyn BaseTool>::from(t)))
            .collect(),
    ));
    let registry = Arc::new(RwLock::new(tools.read().clone()));
    tools.write().insert(
        TOOL_INVOKE_NAME.into(),
        Arc::new(ExecuteExtraTool::new(registry)),
    );
    tools.write().insert("Peer".into(), Arc::new(Peer));

    StageContext::builder(
        session.start_turn(),
        session.transcript(),
        session.queue().clone(),
    )
    .with_llm(model)
    .with_tools(tools)
    .with_middleware_chain(Arc::new(chain))
    .with_session_context(Arc::new(RwLock::new(HashMap::from([(
        "session_id".into(),
        id.into(),
    )]))))
    .with_tool_invocation_resolver(Arc::new(ExecuteExtraToolResolver::default()))
    .build()
}

#[tokio::test]
async fn only_interactive_direct_main_turn_can_propose() {
    let mw = middleware();
    assert!(mw.collect_tools("/").is_empty());
    mw.0.slot.enable_interactive();
    let tool = mw.collect_tools("/").pop().unwrap();
    assert_eq!(
        tool.parameters()["properties"]["targetId"]["enum"],
        json!(["local", "build"])
    );
    assert!(tool
        .invoke(propose().input, ToolContext::new(&[], "/"))
        .await
        .is_err());

    let ctx = context(&mw, "child", Arc::default());
    let outcome = dispatch_tools(
        &ctx,
        &Reasoning::with_tools("", vec![propose()]),
        &ctx.runtime.tool_catalog.snapshot(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(outcome.results[0].1.is_error);
    assert!(mw.0.slot.proposal().is_none());
    assert!(mw.0.pending.lock().is_none());
}

#[test]
fn interactive_session_without_registered_targets_does_not_offer_switching() {
    let slot = WorkspaceSlot::new(WorkspaceRuntime::default(), Vec::new());
    slot.enable_interactive();
    let mw = WorkspaceSwitchMiddleware::new("main".into(), slot);
    assert!(mw.collect_tools("/").is_empty());
}

#[tokio::test]
async fn published_receipt_ends_the_turn_without_changing_workspace() {
    let mw = middleware();
    mw.0.slot.enable_interactive();
    let model = Arc::new(ProposeOnce::default());
    let ctx = context(&mw, "main", model.clone());
    let transcript = ctx.session.transcript.clone();
    let result = run_react_loop(ctx, 8).await;
    assert!(
        matches!(result, LoopResult::HookStopped { .. }),
        "{result:?}"
    );
    assert_eq!(model.0.load(Ordering::SeqCst), 1);
    let proposal = mw.0.slot.proposal().unwrap();
    assert_eq!(proposal.target_id, "build");
    let history = format!("{:?}", transcript.read().visible_messages());
    assert!(history.contains("proposed") && history.contains(&proposal.request_id));
    assert_eq!(mw.0.slot.try_acquire().unwrap().target_id, "local");
}

#[tokio::test]
async fn rejected_exchange_does_not_publish_or_block_the_next_turn() {
    let mw = middleware();
    mw.0.slot.enable_interactive();
    let ctx = context(&mw, "main", Arc::default());
    // Reuse a persisted message id so the transcript rejects the whole exchange
    // after the tool ran, before it can run after_tools_batch.
    let existing = BaseMessage::ai("already present");
    ctx.session.transcript.write().append(existing.clone());
    let mut reasoning = Reasoning::with_tools("", vec![propose()]);
    reasoning.source_message = Some(existing);
    let result = dispatch_tools(
        &ctx,
        &reasoning,
        &ctx.runtime.tool_catalog.snapshot(),
        &CancellationToken::new(),
    )
    .await;
    assert!(result.is_err());
    assert!(mw.0.pending.lock().is_some());
    assert!(mw.0.slot.proposal().is_none());
    let next = context(&mw, "main", Arc::default());
    assert!(matches!(
        run_react_loop(next, 8).await,
        LoopResult::HookStopped { .. }
    ));
    assert_eq!(mw.0.slot.proposal().unwrap().target_id, "build");
}

#[tokio::test]
async fn mixed_wrapped_and_invalid_requests_are_rejected_without_side_effects() {
    let mw = middleware();
    mw.0.slot.enable_interactive();
    for calls in [
        vec![ToolCall::new("peer", "Peer", json!({})), propose()],
        vec![ToolCall::new(
            "wrapped",
            TOOL_INVOKE_NAME,
            json!({"name": RESTART_WORKSPACE_TOOL, "arguments": propose().input}),
        )],
        vec![ToolCall::new(
            "unknown",
            RESTART_WORKSPACE_TOOL,
            json!({"targetId":"user@server"}),
        )],
        vec![ToolCall::new(
            "extra",
            RESTART_WORKSPACE_TOOL,
            json!({"targetId":"build","host":"user@server"}),
        )],
    ] {
        let ctx = context(&mw, "main", Arc::default());
        let count = calls.len();
        let outcome = dispatch_tools(
            &ctx,
            &Reasoning::with_tools("", calls),
            &ctx.runtime.tool_catalog.snapshot(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(outcome.results.len(), count);
        assert!(
            outcome.results.iter().all(|(_, r)| r.is_error),
            "{outcome:?}"
        );
        assert!(mw.0.slot.proposal().is_none());
    }
}
