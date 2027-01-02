//! `execute_with_tools` 协议工具注入与停止语义回归。

use std::sync::Arc;

use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::workflow::AgentRunResult;

use crate::agent::workflow::agent::settlement_tests::params;
use crate::agent::workflow::agent::settlement_tests::workflow_context;
use crate::agent::workflow::agent::settlement_tests::DoneModel;
use crate::agent::workflow::agent::settlement_tests::CWD;
use crate::agent::workflow::agent::settlement_tests::PARENT;
use crate::agent::workflow::agent::WorkflowAgentContext;

#[tokio::test]
async fn execute_with_tools_keeps_injected_protocol_tool_after_filters() {
    use peri_acp_types::tools::{BaseTool, ToolContext};
    use peri_acp_types::workflow::AgentExecutor;
    use std::sync::Mutex;

    struct NamedTool(&'static str);

    #[async_trait::async_trait]
    impl BaseTool for NamedTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "fixture tool"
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
            _ctx: ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            Ok("ok".into())
        }
    }

    struct ToolFactory;

    #[async_trait::async_trait]
    impl crate::agent::workflow::WorkflowAgentFactory for ToolFactory {
        async fn resolve_agent_definition(
            &self,
            agent_type: &str,
            _cwd: &str,
        ) -> Result<crate::agent::workflow::WorkflowAgentDefinition, String> {
            Err(format!("unexpected agent type: {agent_type}"))
        }

        fn build_tools(
            &self,
            _cwd: &str,
            _disabled: &std::collections::HashSet<String>,
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
            _mcp_skill_registry: Option<Arc<peri_acp_types::mcp_skills::McpSkillRegistry>>,
        ) -> Vec<Box<dyn BaseTool>> {
            vec![Box::new(NamedTool("Read")), Box::new(NamedTool("Write"))]
        }

        fn build_middlewares(
            &self,
            _ctx: &WorkflowAgentContext,
            _frozen: &crate::agent::workflow::WorkflowFrozenView,
            _model_name: &str,
            _skill_names: &[String],
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
        ) -> Vec<Box<dyn crate::middleware::r#trait::Middleware>> {
            Vec::new()
        }

        fn build_tool_resolver(&self) -> Arc<dyn crate::tools::ToolInvocationResolver> {
            Arc::new(crate::tools::DirectToolInvocationResolver)
        }
    }

    struct CapturingBuilder {
        names: Mutex<Vec<String>>,
    }

    impl crate::session::subagent::SubagentV2ContextBuilder for CapturingBuilder {
        #[allow(clippy::too_many_arguments)]
        fn build(
            &self,
            session: Option<Arc<crate::session::Session>>,
            llm: Box<dyn crate::agent::react::ReactLLM + Send + Sync>,
            chain: Arc<crate::middleware::chain::MiddlewareChain>,
            tools: Vec<Arc<dyn BaseTool>>,
            cwd: &str,
            cancel_token: tokio_util::sync::CancellationToken,
            tool_invocation_resolver: Option<Arc<dyn crate::tools::ToolInvocationResolver>>,
            compact_config: Option<peri_acp_types::compact::CompactConfig>,
            context_budget: Option<crate::agent::token::ContextBudget>,
            compact_llm: Option<Arc<dyn peri_model::Model>>,
            agent_id: Option<peri_acp_types::identity::AgentId>,
        ) -> crate::session::subagent::V2SubagentContext {
            *self
                .names
                .lock()
                .expect("self names mutex must remain unpoisoned throughout the test") =
                tools.iter().map(|tool| tool.name().to_string()).collect();
            crate::session::subagent::DefaultSubagentV2ContextBuilder.build(
                session,
                llm,
                chain,
                tools,
                cwd,
                cancel_token,
                tool_invocation_resolver,
                compact_config,
                context_budget,
                compact_llm,
                agent_id,
            )
        }
    }

    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let captured = Arc::new(CapturingBuilder {
        names: Mutex::new(Vec::new()),
    });
    let mut ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(DoneModel),
    );
    ctx.middleware_factory = Arc::new(ToolFactory);
    ctx.subagent_ctx_builder =
        Some(Arc::clone(&captured)
            as Arc<
                dyn crate::session::subagent::SubagentV2ContextBuilder,
            >);
    let mut params = params();
    params.allowed_tools = Some(vec!["Read".into()]);
    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute_with_tools(params, vec![Box::new(NamedTool("SubmitReport"))])
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    let names = captured
        .names
        .lock()
        .expect("self names mutex must remain unpoisoned throughout the test")
        .clone();
    assert!(names.contains(&"Read".to_string()), "{names:?}");
    assert!(names.contains(&"SubmitReport".to_string()), "{names:?}");
    assert!(!names.contains(&"Write".to_string()), "{names:?}");
}

#[tokio::test]
async fn execute_with_tools_stops_after_successful_protocol_tool_call() {
    use peri_acp_types::tools::{BaseTool, ToolContext};
    use peri_acp_types::workflow::AgentExecutor;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct CountingTool(Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl BaseTool for CountingTool {
        fn name(&self) -> &str {
            "SubmitReport"
        }
        fn description(&self) -> &str {
            "fixture protocol tool"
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
            _ctx: ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("{\"accepted\":true}".into())
        }
    }

    struct Factory;

    #[async_trait::async_trait]
    impl crate::agent::workflow::WorkflowAgentFactory for Factory {
        async fn resolve_agent_definition(
            &self,
            agent_type: &str,
            _cwd: &str,
        ) -> Result<crate::agent::workflow::WorkflowAgentDefinition, String> {
            Err(format!("unexpected agent type: {agent_type}"))
        }

        fn build_tools(
            &self,
            _cwd: &str,
            _disabled: &std::collections::HashSet<String>,
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
            _mcp_skill_registry: Option<Arc<peri_acp_types::mcp_skills::McpSkillRegistry>>,
        ) -> Vec<Box<dyn BaseTool>> {
            Vec::new()
        }

        fn build_middlewares(
            &self,
            _ctx: &WorkflowAgentContext,
            _frozen: &crate::agent::workflow::WorkflowFrozenView,
            _model_name: &str,
            _skill_names: &[String],
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
        ) -> Vec<Box<dyn crate::middleware::r#trait::Middleware>> {
            Vec::new()
        }

        fn build_tool_resolver(&self) -> Arc<dyn crate::tools::ToolInvocationResolver> {
            Arc::new(crate::tools::DirectToolInvocationResolver)
        }
    }

    struct SubmitOnceModel {
        requests: Arc<AtomicUsize>,
        tools: Arc<Mutex<Vec<Vec<String>>>>,
    }

    #[async_trait::async_trait]
    impl peri_model::Model for SubmitOnceModel {
        fn capabilities(&self) -> peri_model::ModelCapabilities {
            peri_model::ModelCapabilities {
                supports_streaming: true,
                ..Default::default()
            }
        }

        async fn stream(
            &self,
            request: peri_model::ModelRequest,
            cancellation: tokio_util::sync::CancellationToken,
        ) -> peri_model::ModelResult<peri_model::ModelStream> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            self.tools
                .lock()
                .expect("self tools mutex must remain unpoisoned throughout the test")
                .push(request.tools.iter().map(|tool| tool.name.clone()).collect());
            let saw_result = request
                .messages
                .iter()
                .any(|message| matches!(message, peri_model::ModelMessage::ToolResult { .. }));
            let (message, stop) = if saw_result {
                (
                    peri_model::ModelMessage::assistant_text("done"),
                    peri_model::StopReason::EndTurn,
                )
            } else {
                (
                    peri_model::ModelMessage::assistant(
                        Vec::new(),
                        vec![peri_model::ToolCall::new(
                            "call-1",
                            "SubmitReport",
                            peri_model::JsonObject::from_value(serde_json::json!({
                                "status": "completed",
                                "result": "evidence"
                            }))?,
                        )],
                    ),
                    peri_model::StopReason::ToolUse,
                )
            };
            let response = peri_model::ModelResponse::try_new(message, stop, None, None)?;
            Ok(peri_model::ModelStream::with_parent_cancellation(
                futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(response))]),
                cancellation,
            ))
        }
    }

    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let invocations = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let seen_tools = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(SubmitOnceModel {
        requests: Arc::clone(&requests),
        tools: Arc::clone(&seen_tools),
    });
    let mut ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        model,
    );
    ctx.middleware_factory = Arc::new(Factory);
    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute_with_tools(
            params(),
            vec![Box::new(CountingTool(Arc::clone(&invocations)))],
        )
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    assert_eq!(invocations.load(Ordering::SeqCst), 1);
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "successful submission must stop before another Reason"
    );
    let seen_tools = seen_tools
        .lock()
        .expect("self tools mutex must remain unpoisoned throughout the test")
        .clone();
    assert!(
        seen_tools
            .first()
            .is_some_and(|tools| tools.iter().any(|name| name == "SubmitReport")),
        "SubmitReport must reach the model tool list: {seen_tools:?}"
    );
}

/// [回归测试] workflow compact 预算必须来自解析后的模型窗口，而不是硬编码 200k。
#[tokio::test]
async fn workflow_context_budget_uses_resolved_model_window() {
    use std::sync::Mutex;

    use peri_acp_types::compact::CompactConfig;
    use peri_acp_types::workflow::AgentExecutor;

    use crate::agent::workflow::agent::settlement_tests::NoopFactory;

    struct WindowedDoneModel;

    #[async_trait::async_trait]
    impl peri_model::Model for WindowedDoneModel {
        fn capabilities(&self) -> peri_model::ModelCapabilities {
            peri_model::ModelCapabilities {
                supports_streaming: true,
                ..Default::default()
            }
        }

        fn context_window(&self) -> Option<u32> {
            Some(4_096)
        }

        async fn stream(
            &self,
            _request: peri_model::ModelRequest,
            cancellation: tokio_util::sync::CancellationToken,
        ) -> peri_model::ModelResult<peri_model::ModelStream> {
            let response = peri_model::ModelResponse::try_new(
                peri_model::ModelMessage::assistant_text("done"),
                peri_model::StopReason::EndTurn,
                None,
                None,
            )?;
            Ok(peri_model::ModelStream::with_parent_cancellation(
                futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(response))]),
                cancellation,
            ))
        }
    }

    struct CapturingBudgetBuilder {
        budget: Mutex<Option<(u32, f64)>>,
        compact_llm: Mutex<bool>,
    }

    impl crate::session::subagent::SubagentV2ContextBuilder for CapturingBudgetBuilder {
        #[allow(clippy::too_many_arguments)]
        fn build(
            &self,
            session: Option<Arc<crate::session::Session>>,
            llm: Box<dyn crate::agent::react::ReactLLM + Send + Sync>,
            chain: Arc<crate::middleware::chain::MiddlewareChain>,
            tools: Vec<Arc<dyn crate::tools::BaseTool>>,
            cwd: &str,
            cancel_token: tokio_util::sync::CancellationToken,
            tool_invocation_resolver: Option<Arc<dyn crate::tools::ToolInvocationResolver>>,
            compact_config: Option<peri_acp_types::compact::CompactConfig>,
            context_budget: Option<crate::agent::token::ContextBudget>,
            compact_llm: Option<Arc<dyn peri_model::Model>>,
            agent_id: Option<peri_acp_types::identity::AgentId>,
        ) -> crate::session::subagent::V2SubagentContext {
            *self.budget.lock().unwrap() = context_budget
                .as_ref()
                .map(|budget| (budget.context_window, budget.async_compact_threshold));
            *self.compact_llm.lock().unwrap() = compact_llm.is_some();
            crate::session::subagent::DefaultSubagentV2ContextBuilder.build(
                session,
                llm,
                chain,
                tools,
                cwd,
                cancel_token,
                tool_invocation_resolver,
                compact_config,
                context_budget,
                compact_llm,
                agent_id,
            )
        }
    }

    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let captured = Arc::new(CapturingBudgetBuilder {
        budget: Mutex::new(None),
        compact_llm: Mutex::new(false),
    });
    let mut ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        Arc::new(WindowedDoneModel),
    );
    ctx.compact_config = Some(CompactConfig {
        async_compact_threshold: 0.42,
        ..Default::default()
    });
    ctx.middleware_factory = Arc::new(NoopFactory(None));
    ctx.subagent_ctx_builder =
        Some(Arc::clone(&captured)
            as Arc<
                dyn crate::session::subagent::SubagentV2ContextBuilder,
            >);
    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute_with_tools(params(), vec![])
        .await;
    assert!(matches!(result, AgentRunResult::Ok { .. }), "{result:?}");
    assert_eq!(
        *captured.budget.lock().unwrap(),
        Some((4_096, 0.42)),
        "workflow compact 预算必须使用模型实际窗口与配置阈值"
    );
    assert!(*captured.compact_llm.lock().unwrap());
}
