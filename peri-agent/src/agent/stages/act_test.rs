//! 从 act.rs 分离的测试模块
use crate::agent::events_v2::{EventBus, EventHandles, RenderEvent};
use crate::agent::react::{AgentOutput, Reasoning, ToolCall};
use crate::agent::stages::ActInput;
use crate::agent::stages::{MiddlewareChain, StageContext};
use crate::error::{AgentError, AgentResult};
use crate::middleware::capabilities as hook_state;
use crate::middleware::Middleware;
use crate::session::store::FrozenContext;
use crate::session::Session;
use std::sync::Arc;

fn make_context() -> StageContext {
    let cwd: Arc<str> = Arc::from("/tmp/test");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    StageContext::new(turn, session.transcript(), session.queue().clone())
}

/// 构造带 EventHandles 的 StageContext（测试可订阅 render 事件断言 StepCommitted）
fn make_context_with_handles() -> (StageContext, EventHandles) {
    let cwd: Arc<str> = Arc::from("/tmp/test");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    let (bus, handles) = EventBus::new(Default::default());
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_event_bus(Arc::new(bus))
        .build();
    (ctx, handles)
}

/// after_agent 恒失败的测试中间件（S5.3：验证失败路径仍 emit StepCommitted）
struct FailingAfterAgentMiddleware;

#[async_trait::async_trait]
impl Middleware for FailingAfterAgentMiddleware {
    fn name(&self) -> &str {
        "failing-after-agent"
    }

    async fn after_agent(
        &self,
        _state: &mut dyn hook_state::AfterAgentState,
        _output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        Err(AgentError::MiddlewareError {
            middleware: "failing-after-agent".to_string(),
            reason: "test failure".to_string(),
        })
    }
}

#[tokio::test]
async fn test_act_no_tool_calls_writes_answer() {
    let ctx = make_context();
    let reasoning = Reasoning::with_answer("thinking", "final answer");
    let input = ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: None,
    };
    let output = crate::agent::stages::act::run_act(input)
        .await
        .expect("the run act fixture result is required for this assertion");
    assert!(!output.has_tool_calls);
    assert_eq!(output.final_answer.as_deref(), Some("final answer"));

    // transcript 应包含 final_answer 消息
    let messages: Vec<_> = {
        let guard = ctx.session.transcript.read();
        guard.visible_messages().into_iter().cloned().collect()
    };
    assert!(
        messages.iter().any(|m| m.content() == "final answer"),
        "transcript 应写入最终回答"
    );
}

#[tokio::test]
async fn test_act_with_tool_calls_dispatches() {
    let ctx = make_context();
    // 工具不存在，dispatch 会返回 not_found 错误结果
    let tool_call = ToolCall::new("call_1", "Read", serde_json::json!({"path": "/tmp"}));
    let reasoning = Reasoning::with_tools("need to read file", vec![tool_call]);
    let input = ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: None,
    };
    let output = crate::agent::stages::act::run_act(input)
        .await
        .expect("the run act fixture result is required for this assertion");
    assert!(output.has_tool_calls, "有 tool_calls 时应标记");
    assert!(output.final_answer.is_none());

    // transcript 应包含 AI 消息 + tool_result
    let messages: Vec<_> = {
        let guard = ctx.session.transcript.read();
        guard.visible_messages().into_iter().cloned().collect()
    };
    assert!(
        messages.len() >= 2,
        "应有 AI 消息 + tool_result，实际 {} 条",
        messages.len()
    );
}

/// S5.3：run_after_agent 失败时仍必须 emit StepCommitted——
/// 最终回答已 append 到 transcript，TUI committed 视图必须与 transcript 一致。
#[tokio::test]
async fn test_act_after_agent_failure_emits_turn_completed() {
    let cwd: Arc<str> = Arc::from("/tmp/test");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    let (bus, mut handles) = EventBus::new(Default::default());
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(FailingAfterAgentMiddleware));
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_event_bus(Arc::new(bus))
        .with_middleware_chain(Arc::new(chain))
        .build();

    let reasoning = Reasoning::with_answer("thinking", "final answer");
    let result = crate::agent::stages::act::run_act(ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: None,
    })
    .await;
    assert!(result.is_err(), "run_after_agent 失败应传播错误");

    // StepCommitted 必须已 emit，且快照包含已 append 的最终回答
    let mut turn_completed = None;
    while let Some(ev) = handles.try_render() {
        if let RenderEvent::StepCommitted {
            finalized_messages, ..
        } = ev
        {
            turn_completed = Some(finalized_messages);
        }
    }
    let msgs = turn_completed.expect("run_after_agent 失败路径必须 emit StepCommitted");
    assert!(
        msgs.iter().any(|m| m.content() == "final answer"),
        "StepCommitted 快照应包含已 append 的最终回答"
    );
}

/// S5.3 镜像：工具路径 cancel（dispatch_tools 失败）时仍必须 emit StepCommitted。
#[tokio::test]
async fn test_act_tool_path_cancel_emits_turn_completed() {
    let (ctx, mut handles) = make_context_with_handles();
    ctx.session.turn.cancel_token.cancel();

    let tool_call = ToolCall::new("call_1", "Read", serde_json::json!({"path": "/tmp"}));
    let reasoning = Reasoning::with_tools("need to read file", vec![tool_call]);
    let result = crate::agent::stages::act::run_act(ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: None,
    })
    .await;
    assert!(
        matches!(result, Err(AgentError::Interrupted)),
        "cancel 应返回 Interrupted"
    );

    let mut found = false;
    while let Some(ev) = handles.try_render() {
        if matches!(ev, RenderEvent::StepCommitted { .. }) {
            found = true;
        }
    }
    assert!(found, "工具路径 cancel 必须 emit StepCommitted");
}

#[tokio::test]
async fn turn_completed_waits_for_capacity_in_production_emitter() {
    let mut ctx = make_context();
    let (bus, mut handles) = EventBus::new(crate::agent::events_v2::EventBusConfig {
        render_capacity: 1,
        ..Default::default()
    });
    ctx.runtime.event_bus = Arc::new(bus);
    ctx.runtime
        .event_bus
        .emit_render(RenderEvent::AttemptSuspended {
            attempt_id: ctx.attempt_id().clone(),
            agent_id: ctx.session.agent_id,
        });
    let send = crate::agent::stages::act::emit_turn_completed(&ctx);
    tokio::pin!(send);
    assert!(
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(send.as_mut(), cx).is_pending())
        })
        .await
    );
    assert!(!ctx.runtime.event_bus.health().dirty);
    handles
        .render_rx
        .recv()
        .await
        .expect("handles render rx producer must deliver the expected test event before closing");
    tokio::time::timeout(std::time::Duration::from_secs(1), send)
        .await
        .expect("the timeout fixture result is required for this assertion");
    assert!(matches!(
        handles.try_render(),
        Some(RenderEvent::StepCommitted { .. })
    ));
    assert!(!ctx.runtime.event_bus.health().dirty);
}

// ─── 有效提交与后台结果覆盖（T01/T07）───────────────────────────────────────────

fn terminal_result(
    ctx: &StageContext,
) -> (
    crate::messages::MessageId,
    crate::session::transcript::RequestReceipt,
) {
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Task,
            source: ReminderSource("shell".into()),
            kind: "terminal".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Required,
            audiences: ReminderAudiences(vec![ReminderAudience::Model]),
            body: "task shell-act completed exit_code: 0".into(),
            summary: None,
            metadata: serde_json::json!({ "task_id": "shell-act" }),
        })
        .expect("the construct fixture result is required for this assertion");
    let mut transcript = ctx.session.transcript.write();
    let id = transcript.append_system_reminder(reminder);
    let msg = transcript
        .get(id)
        .unwrap()
        .project_message_ref()
        .unwrap()
        .into_owned();
    let receipt = transcript.request_receipt(&[msg]).unwrap();
    (id, receipt)
}

/// [T01] 最终回答有效写入并完成持久化 barrier 后，本次 receipt 才 Covered。
#[tokio::test]
async fn async_result_act_commit_covers_requested_result() {
    let ctx = make_context();
    let (id, receipt) = terminal_result(&ctx);
    let late = ctx
        .session
        .transcript
        .write()
        .append(crate::messages::BaseMessage::human("late B"));
    let reasoning = Reasoning::with_answer("thinking", "final answer");
    crate::agent::stages::act::run_act(ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: Some(receipt),
    })
    .await
    .expect("the run act fixture result is required for this assertion");

    let protected = ctx.session.transcript.read().compact_protected_ids();
    assert!(!protected.contains(&id));
    assert!(protected.contains(&late));
}

#[tokio::test]
async fn async_result_act_empty_response_keeps_responsibility() {
    let ctx = make_context();
    let (id, receipt) = terminal_result(&ctx);
    let reasoning = Reasoning::with_answer("thinking", "");
    crate::agent::stages::act::run_act(ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: Some(receipt),
    })
    .await
    .expect("the run act fixture result is required for this assertion");

    assert!(ctx
        .session
        .transcript
        .read()
        .compact_protected_ids()
        .contains(&id));
}

/// [T18] 工具调用回答按“AI 消息 + 工具结果配对提交”结算：配对提交后
/// 才算有效处理；工具执行中断时保留责任，恢复只能基于已提交历史。
#[tokio::test]
async fn async_result_act_tool_call_settles_after_pair_commit_or_keeps_on_failure() {
    // 1) 配对提交成功：工具结果已落盘，本次处理责任才算结清。
    let ctx = make_context();
    let (id, receipt) = terminal_result(&ctx);
    let tool_call = ToolCall::new("call_1", "Read", serde_json::json!({"path": "/tmp"}));
    let reasoning = Reasoning::with_tools("need to read file", vec![tool_call]);
    crate::agent::stages::act::run_act(ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: Some(receipt),
    })
    .await
    .expect("the run act fixture result is required for this assertion");

    let protected = ctx.session.transcript.read().compact_protected_ids();
    assert!(!protected.contains(&id));
    assert_eq!(
        protected.len(),
        1,
        "new tool result still requires a subsequent request"
    );
    let messages: Vec<_> = {
        let guard = ctx.session.transcript.read();
        guard.visible_messages().into_iter().cloned().collect()
    };
    assert!(
        messages.len() >= 2,
        "AI 工具调用消息与工具结果都必须保留，实际 {} 条",
        messages.len()
    );

    // 2) 工具执行中断：没有配对提交，责任保留且不伪造 Covered。
    let ctx = make_context();
    let (id, receipt) = terminal_result(&ctx);
    ctx.session.turn.cancel_token.cancel();
    let tool_call = ToolCall::new("call_2", "Read", serde_json::json!({"path": "/tmp"}));
    let reasoning = Reasoning::with_tools("need to read file", vec![tool_call]);
    let outcome = crate::agent::stages::act::run_act(ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: Some(receipt),
    })
    .await;
    assert!(outcome.is_err(), "中断必须向调用方传播");

    assert!(ctx
        .session
        .transcript
        .read()
        .compact_protected_ids()
        .contains(&id));
}

#[tokio::test]
async fn async_result_act_barrier_failure_keeps_input_protected() {
    use crate::session::test_resources::mock::MockSessionResources;
    use crate::session::transcript::MessageTranscript;

    let ctx = make_context();
    let store = MockSessionResources::new();
    store.register_bound_session("thread-barrier", "/tmp/test");
    // 后端拒绝写入：canonical append 进入 sticky 失败，barrier 必须报错。
    store.restrict_to_history_read_only();
    let (id, receipt) = terminal_result(&ctx);
    let mut transcript = MessageTranscript::new();
    transcript.append(
        ctx.session
            .transcript
            .read()
            .get(id)
            .unwrap()
            .project_message_ref()
            .unwrap()
            .into_owned(),
    );
    *ctx.session.transcript.write() =
        transcript.with_persistence(store, "thread-barrier".to_string());

    let reasoning = Reasoning::with_answer("thinking", "final answer");
    let outcome = crate::agent::stages::act::run_act(ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: Some(receipt),
    })
    .await;
    assert!(outcome.is_err(), "barrier 失败必须让本次执行失败");

    let transcript = ctx.session.transcript.read();
    assert_eq!(transcript.len(), 1);
    assert!(transcript.compact_protected_ids().contains(&id));
}

#[tokio::test]
async fn truncated_answer_keeps_protection() {
    let ctx = make_context();
    let (id, receipt) = terminal_result(&ctx);
    let mut reasoning = Reasoning::with_answer("", "partial");
    reasoning.stop_reason = peri_model::StopReason::MaxTokens;
    let out = crate::agent::stages::act::run_act(ActInput {
        context: ctx.clone(),
        reasoning,
        catalog: ctx.runtime.tool_catalog.snapshot(),
        receipt: Some(receipt),
    })
    .await
    .unwrap();
    assert!(out.final_answer.is_none());
    assert!(ctx
        .session
        .transcript
        .read()
        .compact_protected_ids()
        .contains(&id));
}

#[test]
fn partial_projection_cannot_confirm_a_same_id_original() {
    use crate::messages::BaseMessage;
    let ctx = make_context();
    let mut transcript = ctx.session.transcript.write();
    let id = transcript.append(BaseMessage::human("actual input"));
    let preview = BaseMessage::human("preview").with_message_id(id);
    let mut answer = BaseMessage::ai("done");
    transcript
        .request_receipt(&[preview])
        .unwrap()
        .bind(&mut answer);
    transcript.append(answer);
    assert!(transcript.compact_protected_ids().contains(&id));
}
