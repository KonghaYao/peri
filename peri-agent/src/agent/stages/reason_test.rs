//! 从 reason.rs 分离的测试模块
use crate::agent::events_v2::{AttemptErrorReason, EventBus, EventBusConfig, ObserveEvent};
use crate::agent::stages::ReasonInput;
use crate::agent::stages::StageContext;
use crate::error::AgentError;

use crate::messages::BaseMessage;
#[cfg(test)]
use crate::messages::MessageContent;
use crate::middleware::capabilities as hook_state;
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

/// 验证 run_reason 在多步 turn 中 emit 的 LlmCallEnd.step 与 turn.current_step() 一致
///
/// Top 10 回归锁定：reason.rs:17 `let step = ctx.session.turn.current_step();`，
/// 错误路径（reason.rs:66）与成功路径（reason.rs:88）均必须 emit 此 step。
/// 使用 NullReactLLM（默认 fallback）触发错误路径。
#[tokio::test]
async fn test_run_reason_emits_llm_call_end_with_correct_step() {
    // Arrange：注入可观测的 EventBus，subscribe 后才能收到 broadcast 事件
    let (bus, mut handles) = EventBus::new(EventBusConfig::default());
    let event_bus = Arc::new(bus);

    let cwd: Arc<str> = Arc::from("/tmp/step");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_event_bus(event_bus)
        .build();

    // Act 1：step=0（turn 初始）→ NullReactLLM 触发错误路径 emit
    assert_eq!(ctx.session.turn.current_step(), 0);
    let _ = crate::agent::stages::reason::run_reason(ReasonInput {
        context: ctx.clone(),
        has_tool_calls: false,
    })
    .await;

    // Assert 1：收到 LlmCallStart 与 LlmCallEnd，且 step==0
    let ev_start0 = handles.try_observe().expect("step 0 应收到 LlmCallStart");
    assert!(
        matches!(ev_start0, ObserveEvent::LlmCallStart { step: 0, .. }),
        "LlmCallStart.step 应为 0，实际 {:?}",
        ev_start0
    );
    let ev_end0 = handles.try_observe().expect("step 0 应收到 LlmCallEnd");
    assert!(
        matches!(ev_end0, ObserveEvent::LlmCallEnd { step: 0, .. }),
        "LlmCallEnd.step 应为 0，实际 {:?}",
        ev_end0
    );

    // 排空 step 0 的 AttemptError 事件（新增的 AttemptError emit 会在同一步中产生 3 个事件）
    let _ = handles.try_observe();

    // Act 2：推进 step → step=1，再次 run_reason
    ctx.session.turn.advance_step();
    assert_eq!(ctx.session.turn.current_step(), 1);
    let _ = crate::agent::stages::reason::run_reason(ReasonInput {
        context: ctx,
        has_tool_calls: false,
    })
    .await;

    // Assert 2：收到 LlmCallEnd 且 step==1（与 step 0 不同）
    let _ev_start1 = handles.try_observe().expect("step 1 应收到 LlmCallStart");
    let ev_end1 = handles.try_observe().expect("step 1 应收到 LlmCallEnd");
    assert!(
        matches!(ev_end1, ObserveEvent::LlmCallEnd { step: 1, .. }),
        "LlmCallEnd.step 应为 1（推进后），实际 {:?}",
        ev_end1
    );
}

#[tokio::test]
async fn test_reason_with_null_llm_returns_interrupted() {
    // 默认 StageContext 用 NullReactLLM，调用返回 Interrupted
    let ctx = make_context();
    let input = ReasonInput {
        context: ctx,
        has_tool_calls: false,
    };
    let result = crate::agent::stages::reason::run_reason(input).await;
    assert!(
        matches!(result, Err(AgentError::Interrupted)),
        "NullReactLLM 应返回 Interrupted，实际 {:?}",
        result
    );
}

#[tokio::test]
async fn test_reason_captures_message_snapshot() {
    // 使用自定义 Mock LLM 测试 snapshot
    let ctx = make_context();
    ctx.session
        .transcript
        .write()
        .append(BaseMessage::human(MessageContent::text("user message")));

    // NullReactLLM 即使失败，messages_snapshot 也应该在错误返回前已被捕获
    // 但我们在错误路径中直接 return，所以这个测试只验证 NullReactLLM 行为
    let input = ReasonInput {
        context: ctx,
        has_tool_calls: false,
    };
    let result = crate::agent::stages::reason::run_reason(input).await;
    assert!(result.is_err());
}

/// 验证 LLM 返回 Interrupted 时 AttemptError 事件被 emit 为 Interrupted 原因
///
/// S1.3 回归锁定：NullReactLLM 直接返回 `Err(AgentError::Interrupted)`（cancel
/// 竞态窗口无法自然触发，用 mock 注入）；旧实现 match 两分支相同，把 Interrupted
/// 吞成 LlmFailure。覆盖：reason.rs 错误分支 → AttemptErrorReason::Interrupted。
#[tokio::test]
async fn test_run_reason_emits_turn_error_interrupted_on_null_llm() {
    let (bus, mut handles) = EventBus::new(EventBusConfig::default());
    let event_bus = Arc::new(bus);

    let cwd: Arc<str> = Arc::from("/tmp/interrupted");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_event_bus(event_bus)
        .build();

    let _ = crate::agent::stages::reason::run_reason(ReasonInput {
        context: ctx,
        has_tool_calls: false,
    })
    .await;

    // 收集所有 ObserveEvent，检查 AttemptError 是否存在且 reason 为 Interrupted
    let mut found_turn_error = false;
    let mut found_llm_call_end = false;
    while let Some(ev) = handles.try_observe() {
        match ev {
            ObserveEvent::AttemptError { reason, .. } => {
                assert_eq!(
                    reason,
                    AttemptErrorReason::Interrupted,
                    "LLM 自报取消必须映射为 Interrupted，不能吞成 LlmFailure"
                );
                found_turn_error = true;
            }
            ObserveEvent::LlmCallEnd { usage, .. } => {
                assert_eq!(usage, None, "失败路径没有 provider usage，不得伪造 0");
                found_llm_call_end = true;
            }
            _ => {}
        }
    }
    assert!(found_turn_error, "Interrupted 时应 emit AttemptError");
    assert!(found_llm_call_end, "应同时 emit LlmCallEnd（现有行为）");
}

// ── provider usage 缺失 vs 显式 0（v2 事件形状）─────────────────────────────

/// 成功返回固定 usage/request_id 的 LLM，用来区分「provider 未返回」与
/// 「provider 明确返回零」。两条路径的 `LlmCallEnd` 必须产生不同事件。
struct FixedUsageLlm {
    usage: Option<peri_model::TokenUsage>,
    request_id: Option<String>,
}

#[async_trait::async_trait]
impl crate::agent::react::ReactLLM for FixedUsageLlm {
    async fn generate_reasoning(
        &self,
        _messages: &[BaseMessage],
        _tools: &[&dyn crate::tools::BaseTool],
        _streaming: Option<crate::agent::react::StreamingContext>,
    ) -> crate::error::AgentResult<crate::agent::react::Reasoning> {
        let mut reasoning = crate::agent::react::Reasoning::with_answer("thinking", "answer");
        reasoning.usage = self.usage.clone();
        reasoning.request_id = self.request_id.clone();
        reasoning.model = "claude-test".to_string();
        Ok(reasoning)
    }

    fn model_name(&self) -> String {
        "claude-test".to_string()
    }
}

async fn run_success_reason(
    usage: Option<peri_model::TokenUsage>,
    request_id: Option<&str>,
) -> ObserveEvent {
    let (bus, mut handles) = EventBus::new(EventBusConfig::default());
    let cwd: Arc<str> = Arc::from("/tmp/usage-shape");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_event_bus(Arc::new(bus))
        .with_llm(Arc::new(FixedUsageLlm {
            usage,
            request_id: request_id.map(str::to_owned),
        }))
        .build();
    let result = crate::agent::stages::reason::run_reason(ReasonInput {
        context: ctx,
        has_tool_calls: false,
    })
    .await;
    assert!(result.is_ok(), "固定 usage LLM 应成功: {result:?}");
    while let Some(event) = handles.try_observe() {
        if matches!(event, ObserveEvent::LlmCallEnd { .. }) {
            return event;
        }
    }
    panic!("成功路径必须 emit LlmCallEnd");
}

#[tokio::test]
async fn a_successful_call_without_provider_usage_keeps_usage_none() {
    let event = run_success_reason(None, Some("req-no-usage")).await;
    let ObserveEvent::LlmCallEnd {
        usage, request_id, ..
    } = event
    else {
        panic!("expected LlmCallEnd");
    };
    assert_eq!(usage, None, "provider 未返回 usage 时必须保持 None");
    assert_eq!(
        request_id.as_deref(),
        Some("req-no-usage"),
        "request_id 与 usage 独立：无 usage 也必须保留 id"
    );
}

#[tokio::test]
async fn a_successful_call_with_explicit_zero_usage_stays_some_zero() {
    let event = run_success_reason(Some(peri_model::TokenUsage::new(0, 0)), None).await;
    let ObserveEvent::LlmCallEnd { usage, .. } = event else {
        panic!("expected LlmCallEnd");
    };
    assert_eq!(
        usage,
        Some(peri_model::TokenUsage::new(0, 0)),
        "显式 0 必须与缺失可区分"
    );
}

#[tokio::test]
async fn provider_usage_none_and_explicit_zero_emit_different_events() {
    let missing = run_success_reason(None, None).await;
    let zero = run_success_reason(Some(peri_model::TokenUsage::new(0, 0)), None).await;
    let usage_of = |event: &ObserveEvent| match event {
        ObserveEvent::LlmCallEnd { usage, .. } => usage.clone(),
        _ => panic!("expected LlmCallEnd"),
    };
    assert_ne!(
        usage_of(&missing),
        usage_of(&zero),
        "缺失与明确 0 不得折叠成同一事件"
    );
}

// ── run_on_error 行为断言（S1.3）──────────────────────────────────────────────

/// 记录 on_error 调用的测试中间件（验证 run_on_error 副作用与 LlmFailure 路径一致）。
struct RecordingErrorMiddleware {
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl RecordingErrorMiddleware {
    fn new() -> (Self, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Self {
                calls: calls.clone(),
            },
            calls,
        )
    }
}

#[async_trait::async_trait]
impl crate::middleware::Middleware for RecordingErrorMiddleware {
    fn name(&self) -> &str {
        "recording-error-middleware"
    }

    async fn on_error(
        &self,
        _state: &mut dyn hook_state::StateView,
        error: &crate::error::AgentError,
    ) -> crate::error::AgentResult<()> {
        self.calls
            .lock()
            .expect("self calls mutex must remain unpoisoned throughout the test")
            .push(error.to_string());
        Ok(())
    }
}

/// [S1.3] mock LLM 直接返回 `Err(Interrupted)`：
/// 1. AttemptError 的 reason 为 Interrupted（不误报 LlmFailure）；
/// 2. `run_on_error` 仍被调用（middleware on_error 收到 Interrupted，
///    副作用与现有 LlmFailure 路径一致，issue 声明可接受）。
#[tokio::test]
async fn test_run_reason_interrupted_runs_on_error_with_interrupted() {
    let (bus, mut handles) = EventBus::new(EventBusConfig::default());
    let event_bus = Arc::new(bus);

    let (mw, calls) = RecordingErrorMiddleware::new();
    let mut chain = crate::middleware::MiddlewareChain::new();
    chain.add(Box::new(mw));

    let cwd: Arc<str> = Arc::from("/tmp/interrupted-on-error");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_event_bus(event_bus)
        .with_middleware_chain(Arc::new(chain))
        .build();
    // builder 默认 NullReactLLM → generate_reasoning 直接返回 Err(AgentError::Interrupted)

    let result = crate::agent::stages::reason::run_reason(ReasonInput {
        context: ctx,
        has_tool_calls: false,
    })
    .await;
    assert!(
        matches!(result, Err(AgentError::Interrupted)),
        "NullReactLLM 应返回 Interrupted，实际 {:?}",
        result
    );

    // AttemptError reason == Interrupted
    let mut found_interrupted_reason = false;
    while let Some(ev) = handles.try_observe() {
        if let ObserveEvent::AttemptError { reason, .. } = ev {
            assert_eq!(reason, AttemptErrorReason::Interrupted);
            found_interrupted_reason = true;
        }
    }
    assert!(
        found_interrupted_reason,
        "应 emit AttemptError(Interrupted)"
    );

    // run_on_error 行为：middleware on_error 被调用且收到 Interrupted
    let recorded = calls
        .lock()
        .expect("calls lock mutex must remain unpoisoned throughout the test");
    assert_eq!(recorded.len(), 1, "on_error 应恰好被调用一次");
    assert!(
        recorded[0].contains("Interrupted"),
        "on_error 应收到 Interrupted 错误，实际: {}",
        recorded[0]
    );
}

/// [steer 阶段门] `run_on_error` 执行时模型请求窗口必须已关闭：
/// 错误处理期间的立即发送只移交 MQ，不得再被当作可中断窗口。
#[tokio::test]
async fn test_run_reason_error_hook_observes_closed_steer_gate() {
    use crate::session::user_input_mailbox::UserInputMailbox;
    use peri_acp_types::session::SessionInbox;

    struct GateProbeMiddleware {
        mailbox: Arc<UserInputMailbox>,
        observed: Arc<std::sync::Mutex<Vec<bool>>>,
    }

    #[async_trait::async_trait]
    impl crate::middleware::Middleware for GateProbeMiddleware {
        fn name(&self) -> &str {
            "gate-probe-middleware"
        }

        async fn on_error(
            &self,
            _state: &mut dyn hook_state::StateView,
            _error: &crate::error::AgentError,
        ) -> crate::error::AgentResult<()> {
            self.observed
                .lock()
                .expect("gate probe mutex must remain unpoisoned throughout the test")
                .push(self.mailbox.is_model_request_in_flight());
            Ok(())
        }
    }

    let (bus, _handles) = EventBus::new(EventBusConfig::default());
    let cwd: Arc<str> = Arc::from("/tmp/closed-steer-gate");
    let frozen = FrozenContext::builder().build();
    let session = Session::new(cwd, frozen, None);
    let turn = session.start_attempt();
    let inbox = Arc::new(SessionInbox::new(Arc::new(session.queue().clone())));
    let mailbox = UserInputMailbox::new("session".into(), inbox, Arc::new(|_| {}));
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut chain = crate::middleware::MiddlewareChain::new();
    chain.add(Box::new(GateProbeMiddleware {
        mailbox: mailbox.clone(),
        observed: observed.clone(),
    }));
    let mut ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_event_bus(Arc::new(bus))
        .with_middleware_chain(Arc::new(chain))
        .build();
    ctx.session.user_input_mailbox = Some(mailbox);

    let result = crate::agent::stages::reason::run_reason(ReasonInput {
        context: ctx,
        has_tool_calls: false,
    })
    .await;
    assert!(
        matches!(result, Err(AgentError::Interrupted)),
        "NullReactLLM 应返回 Interrupted，实际 {result:?}"
    );

    let observed = observed
        .lock()
        .expect("gate probe mutex must remain unpoisoned throughout the test");
    assert_eq!(observed.len(), 1, "on_error 应恰好被调用一次");
    assert!(!observed[0], "on_error 执行时实际 LLM 调用窗口必须已关闭");
}
