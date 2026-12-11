//! 通过生产 runner 验证窄接口的消息、目录和队列能力。
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::session::{MessageKind, MessageSource, QueuedMessage, SessionInbox};

use crate::agent::react::AgentOutput;
use crate::agent::react::Reasoning;
use crate::agent::react::ToolCall;
use crate::agent::react::ToolResult;
use crate::agent::stages::middleware_runner;
use crate::agent::stages::ExecutionEntryOrigin;
use crate::agent::stages::InvocationContext;
use crate::agent::stages::SharedToolMap;
use crate::agent::stages::StageContext;
use crate::error::AgentResult;
use crate::messages::BaseMessage;
use crate::messages::MessageContent;
use crate::middleware::{capabilities as hook_state, Middleware, MiddlewareChain};
use crate::session::FrozenContext;
use crate::session::Session;
use crate::tools::BaseTool;
use crate::tools::ToolContext;

fn context_with(middleware: impl Middleware + 'static) -> StageContext {
    let session = Session::new(
        Arc::from("/tmp/capabilities"),
        FrozenContext::builder().build(),
        None,
    );
    let mut ctx = StageContext::new(
        session.start_turn(),
        session.transcript(),
        session.queue().clone(),
    );
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(middleware));
    ctx.runtime.middleware_chain = Arc::new(chain);
    ctx
}

struct BackgroundProbe(Arc<AtomicBool>);

#[async_trait]
impl Middleware for BackgroundProbe {
    fn name(&self) -> &str {
        "BackgroundProbe"
    }

    async fn after_agent(
        &self,
        state: &mut dyn hook_state::AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        self.0
            .store(state.has_active_background_tasks(), Ordering::SeqCst);
        Ok(output.clone())
    }
}

/// [回归测试] 完成回调尚未结算的任务仍应通过生产 runner 暴露为活跃。
#[tokio::test]
async fn test_after_agent_background_capability_keeps_completing_active() {
    use crate::agent::async_tasks::{
        BackgroundTask, BackgroundTaskStatus, BgCancelHandle, BgTaskKind, TaskManager,
    };
    use crate::agent::events::BackgroundTaskResult;
    let manager = Arc::new(TaskManager::new());
    let registration = manager
        .register_with_kind(BackgroundTask {
            id: "completing".into(),
            agent_name: "边界替身".into(),
            prompt_summary: String::new(),
            status: BackgroundTaskStatus::Completing,
            started_at: std::time::Instant::now(),
            chrono_started_at: chrono::Utc::now(),
            kind: BgTaskKind::Agent,
            cancel_handle: BgCancelHandle::Kill(None),
            cancel_token: None,
            pid: None,
            output_preview: None,
            agent_inbox: None,
            initiator_session_id: None,
            owner_session_id: None,
            owner_identity: None,
        })
        .expect("the register with kind fixture result is required for this assertion");
    let seen = Arc::new(AtomicBool::new(false));
    let mut ctx = context_with(BackgroundProbe(seen.clone()));
    ctx.async_ctx.idle_should_wait = Some({
        let manager = manager.clone();
        Arc::new(move || manager.active_count() > 0)
    });
    middleware_runner::run_after_agent(&ctx, AgentOutput::new("等待", 1))
        .await
        .expect("the run after agent fixture result is required for this assertion");
    assert!(seen.load(Ordering::SeqCst), "Completing 尚未提交终态");
    assert!(manager.complete(
        &registration,
        BackgroundTaskResult {
            task_id: "completing".into(),
            agent_name: "边界替身".into(),
            prompt_summary: String::new(),
            success: true,
            output: String::new(),
            tool_calls_count: 0,
            duration_ms: 0,
            child_thread_id: None,
            timed_out: false,
            subagent_failure: None,
            shell_output: None,
        }
    ));
    middleware_runner::run_after_agent(&ctx, AgentOutput::new("完成", 1))
        .await
        .expect("the run after agent fixture result is required for this assertion");
    assert!(!seen.load(Ordering::SeqCst), "同一适配器应读取实时终态");
}

/// [回归] coordinator 的 turn 退出探针忽略 detach 的 Agent，但完成提醒
/// 必须继续看到同一活动；两个事实不得来自同一个 closure。
#[tokio::test]
async fn test_completion_activity_is_independent_of_turn_wait_probe() {
    let seen = Arc::new(AtomicBool::new(false));
    let mut ctx = context_with(BackgroundProbe(seen.clone()));
    ctx.async_ctx.idle_should_wait = Some(Arc::new(|| false));
    ctx.async_ctx.background_activity = Some(Arc::new(|| true));
    middleware_runner::run_after_agent(&ctx, AgentOutput::new("等待", 1))
        .await
        .expect("the run after agent fixture result is required for this assertion");
    assert!(
        seen.load(Ordering::SeqCst),
        "Todo/Goal 不能因 turn 退出策略而误判无后台活动"
    );
}

struct ModelProbe(Arc<AtomicBool>);

#[async_trait]
impl Middleware for ModelProbe {
    fn name(&self) -> &str {
        "ModelProbe"
    }

    async fn before_model(&self, state: &mut dyn hook_state::BeforeModelState) -> AgentResult<()> {
        state.add_message(BaseMessage::human(MessageContent::text("model marker")));
        Ok(())
    }

    async fn after_model(
        &self,
        state: &mut dyn hook_state::StateView,
        _: &Reasoning,
    ) -> AgentResult<()> {
        assert!(state
            .messages()
            .iter()
            .any(|message| message.content() == "model marker"));
        self.0.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[tokio::test]
async fn model_append_is_visible_to_the_next_read_only_hook() {
    let seen = Arc::new(AtomicBool::new(false));
    let ctx = context_with(ModelProbe(Arc::clone(&seen)));
    middleware_runner::run_before_model(&ctx)
        .await
        .expect("the run before model fixture result is required for this assertion");
    let reasoning = Reasoning {
        thought: String::new(),
        final_answer: None,
        tool_calls: vec![],
        source_message: None,
        usage: None,
        request_id: None,
        model: String::new(),
        streamed: false,
        stream_interruption: None,
        stop_reason: peri_model::StopReason::EndTurn,
    };
    middleware_runner::run_after_model(&ctx, &reasoning)
        .await
        .expect("the run after model fixture result is required for this assertion");
    assert!(seen.load(Ordering::SeqCst));
    assert_eq!(ctx.session.transcript.read().len(), 1);
}

struct CatalogTool;

#[async_trait]
impl BaseTool for CatalogTool {
    fn name(&self) -> &str {
        "catalog_marker"
    }
    fn description(&self) -> &str {
        "catalog marker"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    async fn invoke(
        &self,
        _: serde_json::Value,
        _: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        unreachable!("catalog probe never invokes tools")
    }
}

struct CatalogProbe(SharedToolMap);

#[async_trait]
impl Middleware for CatalogProbe {
    fn name(&self) -> &str {
        "CatalogProbe"
    }
    async fn before_reason_catalog(
        &self,
        state: &mut dyn hook_state::CatalogState,
    ) -> AgentResult<()> {
        let tools = state
            .local_tools()
            .expect("production context has local tools");
        assert!(Arc::ptr_eq(tools, &self.0));
        tools
            .write()
            .insert("catalog_marker".to_string(), Arc::new(CatalogTool));
        state.push_recall("catalog changed".to_string());
        Ok(())
    }
}

#[tokio::test]
async fn catalog_capability_rebinds_the_working_map_and_drains_recall() {
    let tools: SharedToolMap = Arc::new(parking_lot::RwLock::new(Default::default()));
    let mut ctx = context_with(CatalogProbe(Arc::clone(&tools)));
    ctx.runtime.tools = Arc::clone(&tools);
    middleware_runner::run_before_reason_catalog(&ctx)
        .await
        .expect("the run before reason catalog fixture result is required for this assertion");
    assert!(tools.read().contains_key("catalog_marker"));
    assert!(
        !tools.read()["catalog_marker"].is_direct(),
        "capability migration must not change deferred visibility"
    );
    assert_eq!(*ctx.recall_buffer.read(), vec!["catalog changed"]);
}

struct QueueProbe;

fn enqueue(state: &dyn hook_state::QueueState, text: &str) {
    crate::middleware::enqueue_v2_message(
        state,
        QueuedMessage::new(
            MessageKind::Defer,
            MessageSource::GoalSteering,
            BaseMessage::human(MessageContent::text(text)),
        ),
    );
}

#[async_trait]
impl Middleware for QueueProbe {
    fn name(&self) -> &str {
        "QueueProbe"
    }
    async fn before_tool(
        &self,
        state: &mut dyn hook_state::BeforeToolState,
        call: &ToolCall,
    ) -> AgentResult<ToolCall> {
        assert_eq!(state.cwd(), "/tmp/capabilities");
        assert_eq!(state.current_step(), Some(0));
        let mut modified = call.clone();
        modified.input = serde_json::json!({ "approved": true });
        Ok(modified)
    }
    async fn after_tool(
        &self,
        state: &mut dyn hook_state::AfterToolState,
        _: &ToolCall,
        _: &ToolResult,
    ) -> AgentResult<()> {
        enqueue(state, "tool feedback");
        Ok(())
    }
    async fn after_agent(
        &self,
        state: &mut dyn hook_state::AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        enqueue(state, "agent feedback");
        let mut output = output.clone();
        output.block_continue = Some("queued feedback".to_string());
        Ok(output)
    }
}

#[tokio::test]
async fn tool_and_agent_feedback_use_queue_capability_without_writing_history() {
    let ctx = context_with(QueueProbe);
    let inbox = SessionInbox::new(Arc::new(ctx.session.queue.clone()));
    let call = ToolCall::new("call", "probe", serde_json::json!({}));
    let invocation = InvocationContext::from_stage(
        &ctx,
        ExecutionEntryOrigin::ModelBatch,
        ctx.session.turn.cancel_token.as_ref().clone(),
        None,
    );
    let mut approved =
        middleware_runner::run_before_bound_tools_batch(&invocation, &[call], &HashMap::new())
            .await;
    let approved = approved
        .remove(0)
        .expect("the remove fixture result is required for this assertion");
    assert_eq!(approved.input, serde_json::json!({ "approved": true }));
    let result = ToolResult::success("call", "probe", "done");
    middleware_runner::run_after_tool(&invocation, &approved, &result)
        .await
        .expect("the run after tool fixture result is required for this assertion");
    let output = middleware_runner::run_after_agent(&ctx, AgentOutput::new("done", 1))
        .await
        .expect("the run after agent fixture result is required for this assertion");
    assert_eq!(output.block_continue.as_deref(), Some("queued feedback"));
    assert!(ctx.session.queue.has_wake_up_sync());
    inbox.await_wake().await;
    assert_eq!(ctx.session.queue.len_sync(), 2);
    assert!(ctx.session.transcript.read().is_empty());
}
