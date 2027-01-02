use async_trait::async_trait;
use peri_agent::middleware::capabilities as hook_state;

use peri_agent::agent::agent_context::AgentContext;
use peri_agent::agent::stages::StageContext;
use peri_agent::prelude::AgentOutput;
use peri_agent::prelude::AgentResult;
use peri_agent::prelude::LoggingMiddleware;
use peri_agent::prelude::Middleware;
use peri_agent::prelude::MiddlewareChain;
use peri_agent::prelude::NoopMiddleware;
use peri_agent::prelude::ToolCall;
use peri_agent::session::{FrozenContext, Session};

fn test_stage(cwd: &str) -> StageContext {
    let session = Session::new(
        std::sync::Arc::from(cwd),
        FrozenContext::builder().build(),
        None,
    );
    StageContext::builder(
        session.start_attempt(),
        session.transcript(),
        session.queue().clone(),
    )
    .build()
}

// ── 辅助 ──────────────────────────────────────────────────────────────────────

/// 记录调用顺序的测试中间件
struct OrderTracker {
    name: String,
    log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl OrderTracker {
    fn new(name: &str, log: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Self {
        Self {
            name: name.to_string(),
            log,
        }
    }
}

#[async_trait]
impl Middleware for OrderTracker {
    fn name(&self) -> &str {
        &self.name
    }

    async fn before_input(&self, _state: &mut dyn hook_state::BeforeInputState) -> AgentResult<()> {
        self.log
            .lock()
            .expect("self log mutex must remain unpoisoned throughout the test")
            .push(format!("{}.before_input", self.name));
        Ok(())
    }

    async fn after_agent(
        &self,
        _state: &mut dyn hook_state::AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        self.log
            .lock()
            .expect("self log mutex must remain unpoisoned throughout the test")
            .push(format!("{}.after_agent", self.name));
        Ok(output.clone())
    }
}

// ── 测试 ──────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_middleware_order() {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(OrderTracker::new("first", log.clone())));
    chain.add(Box::new(OrderTracker::new("second", log.clone())));

    let stage = test_stage("/test");
    let mut state = AgentContext::from_stage(&stage);

    chain
        .run_before_input(&mut state)
        .await
        .expect("the run before agent fixture result is required for this assertion");

    let calls = log
        .lock()
        .expect("log lock mutex must remain unpoisoned throughout the test")
        .clone();
    assert_eq!(calls, vec!["first.before_input", "second.before_input"]);
}

#[tokio::test]
async fn test_noop_middleware() {
    let noop = NoopMiddleware::new("test_noop");
    assert_eq!(<NoopMiddleware as Middleware>::name(&noop), "test_noop");

    let stage = test_stage("/test");
    let mut state = AgentContext::from_stage(&stage);
    let tool_call = ToolCall::new("id1", "my_tool", serde_json::json!({"key": "val"}));

    // before_tool 应透传 tool_call
    let result =
        <NoopMiddleware as Middleware>::before_tools_batch(&noop, &mut state, &[tool_call])
            .await
            .remove(0)
            .expect("the before tool fixture result is required for this assertion");
    assert_eq!(result.name, "my_tool");
}

#[tokio::test]
async fn test_logging_middleware() {
    let mw = LoggingMiddleware::new();
    let stage = test_stage("/workspace");
    let mut state = AgentContext::from_stage(&stage);

    // 不应 panic
    <LoggingMiddleware as Middleware>::before_input(&mw, &mut state)
        .await
        .expect("the before agent fixture result is required for this assertion");
}

#[tokio::test]
async fn test_chain_disallows_modified_call_identity() {
    struct PrefixMiddleware;

    #[async_trait::async_trait]
    impl Middleware for PrefixMiddleware {
        fn name(&self) -> &str {
            "prefix"
        }

        async fn before_tools_batch(
            &self,
            _state: &mut dyn hook_state::BeforeToolState,
            calls: &[ToolCall],
        ) -> Vec<AgentResult<ToolCall>> {
            calls
                .iter()
                .map(|tool_call| {
                    Ok(ToolCall::new(
                        format!("prefixed_{}", tool_call.id),
                        &tool_call.name,
                        tool_call.input.clone(),
                    ))
                })
                .collect()
        }
    }

    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(PrefixMiddleware));

    let stage = test_stage("/test");
    let mut state = AgentContext::from_stage(&stage);
    let call = ToolCall::new("orig", "tool", serde_json::json!({}));
    let result = chain
        .run_before_tools_batch(&mut state, vec![call])
        .await
        .remove(0);
    assert!(matches!(
        result,
        Err(peri_agent::error::AgentError::ToolRejected { .. })
    ));
}
