//! 公共执行编排辅助与 forwarder 收尾契约。

use crate::agent::workflow::WorkflowAgentDefinition;

#[test]
fn agent_type_tool_matching_is_case_insensitive() {
    assert!(crate::agent::workflow::agent::tool_name_in(
        &["Read".into(), "Grep".into()],
        "read"
    ));
    assert!(crate::agent::workflow::agent::tool_name_in(
        &["*".into()],
        "Write"
    ));
    assert!(!crate::agent::workflow::agent::tool_name_in(
        &["Read".into()],
        "Write"
    ));
}

/// [回归测试] MCP 迁移后，旧 agent.md / allowedTools 的允许和禁止列表
/// 必须仍匹配同一能力；否则允许列表丢工具、禁止列表放行写入和 shell。
#[test]
fn workflow_tool_policy_matches_builtin_names_in_both_directions() {
    for instance in peri_acp_types::builtin_mcp::BUILTIN_MCP_INSTANCES.iter() {
        for tool in instance.tools {
            assert!(
                crate::agent::workflow::agent::tool_name_in(
                    &[tool.original_name.into()],
                    tool.legacy_name
                ),
                "旧声明必须覆盖 MCP 工具：{}",
                tool.legacy_name
            );
            assert!(
                crate::agent::workflow::agent::tool_name_in(
                    &[tool.legacy_name.into()],
                    tool.original_name
                ),
                "MCP 声明必须覆盖原始工具：{}",
                tool.original_name
            );
            assert!(crate::agent::workflow::agent::tool_name_in(
                &[tool.original_name.to_lowercase()],
                tool.legacy_name
            ));
        }
    }
}

/// 外部服务同名工具不是 builtin 能力，禁止通过拆前缀扩大授权。
#[test]
fn workflow_tool_policy_preserves_external_names_and_wildcard_rules() {
    assert!(!crate::agent::workflow::agent::tool_name_in(
        &["Bash".into()],
        "mcp__external__Bash"
    ));
    assert!(!crate::agent::workflow::agent::tool_name_in(
        &["Read".into()],
        "mcp__workspace__Write"
    ));
    assert!(crate::agent::workflow::agent::tool_name_in(
        &["*".into()],
        "mcp__workspace__Write"
    ));
    assert!(!crate::agent::workflow::agent::tool_name_in(
        &["*".into(), "Read".into()],
        "mcp__workspace__Write"
    ));
    assert!(crate::agent::workflow::agent::tool_name_in(
        &["mcp__external__Bash".into()],
        "MCP__EXTERNAL__BASH"
    ));
    assert!(!crate::agent::workflow::agent::tool_name_in(
        &[],
        "mcp__workspace__Read"
    ));
}

#[test]
fn requested_model_prefers_workflow_value() {
    let definition = WorkflowAgentDefinition {
        model: Some("haiku".into()),
        ..Default::default()
    };

    assert_eq!(
        crate::agent::workflow::agent::requested_model(Some("sonnet"), Some(&definition)),
        Some("sonnet")
    );
}

#[test]
fn requested_model_inherit_overrides_agent_definition() {
    let definition = WorkflowAgentDefinition {
        model: Some("haiku".into()),
        ..Default::default()
    };

    assert_eq!(
        crate::agent::workflow::agent::requested_model(Some("inherit"), Some(&definition)),
        None
    );
}

#[test]
fn requested_model_trims_concrete_model_name() {
    assert_eq!(
        crate::agent::workflow::agent::requested_model(Some("  claude-sonnet-4-5  "), None),
        Some("claude-sonnet-4-5")
    );
}

#[test]
fn requested_model_uses_agent_definition_when_omitted() {
    let definition = WorkflowAgentDefinition {
        model: Some("haiku".into()),
        ..Default::default()
    };

    assert_eq!(
        crate::agent::workflow::agent::requested_model(None, Some(&definition)),
        Some("haiku")
    );
}

#[test]
fn result_model_falls_back_to_effective_model() {
    assert_eq!(
        crate::agent::workflow::agent::result::reported_model(None, "claude-haiku-4-5"),
        Some("claude-haiku-4-5".into())
    );
    assert_eq!(
        crate::agent::workflow::agent::result::reported_model(
            Some("provider-reported".into()),
            "claude-haiku-4-5"
        ),
        Some("provider-reported".into())
    );
}

#[tokio::test]
async fn workflow_drops_last_event_bus_owner_before_awaiting_forwarder() {
    let (bus, mut handles) =
        crate::agent::events_v2::EventBus::new(crate::agent::events_v2::EventBusConfig::default());
    let handle = tokio::spawn(async move {
        while handles.render_rx.recv().await.is_some() {}
        while handles.state_rx.recv().await.is_some() {}
        while handles.observe_rx.recv().await.is_ok() {}
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        crate::agent::workflow::agent::await_workflow_forwarder(bus.into(), handle),
    )
    .await
    .expect("dropping the separately-held EventBus must close all channels")
    .expect("normal forwarder completion");
}

#[tokio::test]
async fn workflow_forwarder_join_error_maps_to_dead_failure() {
    let (bus, _handles) =
        crate::agent::events_v2::EventBus::new(crate::agent::events_v2::EventBusConfig::default());
    let handle = tokio::spawn(std::future::pending());
    handle.abort();
    let failure = crate::agent::workflow::agent::await_workflow_forwarder(bus.into(), handle)
        .await
        .expect_err("aborted forwarder must fail the workflow run");
    assert_eq!(
        failure.kind,
        peri_acp_types::session::ExecutionFailureKind::Internal
    );
    assert!(matches!(
        crate::agent::workflow::agent::result::workflow_forwarder_dead_result(),
        peri_acp_types::workflow::AgentRunResult::Dead { reason: Some(reason), .. }
            if reason == "event-forwarder-failed"
    ));
}

// ─── M4：workflow 请求时贡献（生产 bridge 接线） ────────────────────────────

/// 贡献在 `before_agent` 之后填充（内部可变），模拟 Skills / ToolSearch 的
/// 真实时序：bridge 必须在每个 ModelRequest 读取当前值。
#[derive(Default)]
struct LateContributionMiddleware {
    contribution: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl crate::middleware::r#trait::Middleware for LateContributionMiddleware {
    fn name(&self) -> &str {
        "LateContributionMiddleware"
    }

    fn prompt_contribution(&self) -> Option<String> {
        self.contribution
            .lock()
            .expect("self contribution mutex must remain unpoisoned throughout the test")
            .clone()
    }
}

/// 捕获每个请求 system 的 mock 模型（无工具调用，单轮完成）。
struct WorkflowCaptureModel {
    requests: std::sync::Mutex<Vec<peri_model::ModelRequest>>,
}

#[async_trait::async_trait]
impl peri_model::Model for WorkflowCaptureModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities {
            supports_streaming: true,
            ..peri_model::ModelCapabilities::default()
        }
    }

    async fn stream(
        &self,
        request: peri_model::ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        self.requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test")
            .push(request);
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

impl WorkflowCaptureModel {
    fn last_system(&self) -> String {
        self.requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test")
            .last()
            .map(|request| {
                request
                    .messages
                    .iter()
                    .filter_map(|message| match message {
                        peri_model::ModelMessage::System { content } => Some(
                            content
                                .iter()
                                .filter_map(|block| match block {
                                    peri_model::ContentBlock::Text { text } => Some(text.as_str()),
                                    _ => None,
                                })
                                .collect::<String>(),
                        ),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }
}

/// M4 验收：workflow bridge 的 base system 冻结，动态贡献在**请求时**读取
/// （`before_agent` 之后）；组合走统一权威（空行分隔、恰一次）。
#[tokio::test]
async fn workflow_bridge_reads_contributions_at_request_time() {
    let contribution = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut chain = crate::middleware::chain::MiddlewareChain::new();
    chain.add(Box::new(LateContributionMiddleware {
        contribution: std::sync::Arc::clone(&contribution),
    }));
    let chain = std::sync::Arc::new(chain);
    let model = std::sync::Arc::new(WorkflowCaptureModel {
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let bridge = crate::agent::workflow::agent::workflow_model_bridge(
        std::sync::Arc::clone(&model) as std::sync::Arc<dyn peri_model::Model>,
        "BASE_SYSTEM".to_string(),
        None,
        None,
        false,
        std::sync::Arc::clone(&chain),
        "workflow-session",
    );

    // 1) before_agent 之前：只有 base（不提前拍贡献快照，也不产生空段）。
    bridge
        .generate_reasoning(&[crate::messages::BaseMessage::human("hi")], &[], None)
        .await
        .expect("the generate reasoning fixture result is required for this assertion");
    assert_eq!(model.last_system(), "BASE_SYSTEM");

    // 2) before_agent 填贡献后：同一个 bridge 的下一个请求带当前贡献。
    *contribution
        .lock()
        .expect("contribution lock mutex must remain unpoisoned throughout the test") =
        Some("LATE_SKILLS_SUMMARY".to_string());
    bridge
        .generate_reasoning(&[crate::messages::BaseMessage::human("again")], &[], None)
        .await
        .expect("the generate reasoning fixture result is required for this assertion");
    let system = model.last_system();
    // 统一权威组合：静态 base + reserved boundary + 动态贡献（M1）。
    assert_eq!(
        system,
        format!(
            "BASE_SYSTEM{}\n\nLATE_SKILLS_SUMMARY",
            peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY
        )
    );
    assert_eq!(
        system
            .matches(peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY)
            .count(),
        1,
        "boundary marker 恰一个: {system}"
    );
    assert_eq!(
        system.matches("LATE_SKILLS_SUMMARY").count(),
        1,
        "贡献恰一次: {system}"
    );
}

/// [回归测试] 默认、agentType 与 fallback 渲染出的内部身份共用模型桥接
/// 组合入口；外部冻结字段不在渲染器中拼接。
#[tokio::test]
async fn workflow_bridge_appends_external_after_each_internal_projection() {
    let builder: crate::agent::workflow::WorkflowAgentPromptBuilder =
        std::sync::Arc::new(|_, _, _, _| "AGENT_TYPE_INTERNAL".into());
    let fallback: crate::agent::workflow::WorkflowSystemPromptFallback =
        std::sync::Arc::new(|_, _, _| "FALLBACK_INTERNAL".into());
    let frozen_view = crate::agent::workflow::WorkflowFrozenView::from_snapshot(
        &crate::session::exec::executor::FrozenSessionData::from_frozen_parts(
            crate::session::FrozenContext::builder().build(),
            None,
        ),
    );
    let cases = [
        (None, Some("DEFAULT_INTERNAL"), "DEFAULT_INTERNAL"),
        (
            Some(WorkflowAgentDefinition::default()),
            Some("DEFAULT_INTERNAL"),
            "AGENT_TYPE_INTERNAL",
        ),
        (None, None, "FALLBACK_INTERNAL"),
    ];
    for (definition, frozen_default, expected_internal) in cases {
        let internal = crate::agent::workflow::agent::select_workflow_system_prompt(
            definition.as_ref(),
            frozen_default,
            &builder,
            &fallback,
            &frozen_view,
            "/tmp",
            peri_acp_types::skills::SkillToolAccess::Full,
        );
        assert_eq!(internal, expected_internal);
        let chain = std::sync::Arc::new(crate::middleware::chain::MiddlewareChain::new());
        let model = std::sync::Arc::new(WorkflowCaptureModel {
            requests: std::sync::Mutex::new(Vec::new()),
        });
        let bridge = crate::agent::workflow::agent::workflow_model_bridge(
            std::sync::Arc::clone(&model) as std::sync::Arc<dyn peri_model::Model>,
            internal,
            Some(std::sync::Arc::from("WORKFLOW_EXTERNAL")),
            Some(std::sync::Arc::from("Working directory: /workflow")),
            false,
            chain,
            "workflow-session",
        );
        bridge
            .generate_reasoning(&[crate::messages::BaseMessage::human("go")], &[], None)
            .await
            .expect("the generate reasoning fixture result is required for this assertion");
        let system = model.last_system();
        assert_eq!(system.matches("WORKFLOW_EXTERNAL").count(), 1);
        assert!(system.ends_with(
            "<env>\nWorking directory: /workflow\nSession ID: workflow-session\n</env>"
        ));
        assert!(system.starts_with(expected_internal));
        assert!(
            system
                .find(peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY)
                .expect("the find fixture result is required for this assertion")
                < system
                    .find("WORKFLOW_EXTERNAL")
                    .expect("the find fixture result is required for this assertion")
        );
    }
}

/// [回归] workflow agent 的初始指令未被 MQ 接纳时，`execute` 必须直接失败：
/// 返回 Dead、等 forwarder 收尾、关闭会话作用域，并把原始原因带进失败详情。
///
/// 把 `if let Err` 改回 `warn!` 后，执行体会继续跑空循环并返回非 Dead 结果。
#[tokio::test]
async fn workflow_initial_prompt_enqueue_failure_is_a_dead_task() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use peri_acp_types::workflow::{AgentExecutor, AgentRunParams, AgentRunResult};

    struct EnqueueFailingFactory;

    #[async_trait::async_trait]
    impl crate::agent::workflow::WorkflowAgentFactory for EnqueueFailingFactory {
        async fn resolve_agent_definition(
            &self,
            agent_type: &str,
            _cwd: &str,
        ) -> Result<WorkflowAgentDefinition, String> {
            Err(format!("unexpected agent type: {agent_type}"))
        }

        fn build_tools(
            &self,
            _cwd: &str,
            _disabled: &std::collections::HashSet<String>,
            _execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
            _mcp_skill_registry: Option<Arc<peri_acp_types::mcp_skills::McpSkillRegistry>>,
        ) -> Vec<Box<dyn crate::tools::BaseTool>> {
            Vec::new()
        }

        fn build_middlewares(
            &self,
            _ctx: &crate::agent::workflow::WorkflowAgentContext,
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

    /// 记录 `execute` 真正构建出的 v2 会话，供作用域关闭断言。
    struct CapturingV2Builder {
        session: std::sync::Mutex<Option<Arc<crate::session::Session>>>,
    }

    impl crate::session::subagent::SubagentV2ContextBuilder for CapturingV2Builder {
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
            compact_config: Option<crate::agent::CompactConfig>,
            context_budget: Option<crate::agent::ContextBudget>,
            compact_llm: Option<Arc<dyn peri_model::Model>>,
            agent_id: Option<peri_acp_types::identity::AgentId>,
        ) -> crate::session::subagent::V2SubagentContext {
            if let Some(session) = session.as_ref() {
                *self
                    .session
                    .lock()
                    .expect("self session mutex must remain unpoisoned throughout the test") =
                    Some(Arc::clone(session));
            }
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
    let cwd = "/workflow-enqueue";
    resources.register_bound_session("workflow-parent", cwd);
    resources.fail_mq_enqueues();

    let forwarder_done = Arc::new(AtomicBool::new(false));
    let done_for_launcher = Arc::clone(&forwarder_done);
    let captured_parent_events: Arc<
        std::sync::Mutex<Vec<(String, peri_acp_types::event::ExecutorEvent)>>,
    > = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured_for_hook = Arc::clone(&captured_parent_events);
    let captured = Arc::new(CapturingV2Builder {
        session: std::sync::Mutex::new(None),
    });
    let captured_for_ctx = Arc::clone(&captured);

    let ctx = crate::agent::workflow::WorkflowAgentContext {
        cwd: cwd.to_owned(),
        frozen_claude_md: None,
        frozen_claude_local_md: None,
        frozen_skill_summary: None,
        mcp_skill_registry: None,
        session_id: Some("workflow-parent".into()),
        session_resources: Some(
            resources.clone() as Arc<dyn peri_acp_types::session_resources::SessionResources>
        ),
        compact_config: None,
        beta_flags: Default::default(),
        profile: crate::agent::profile::ExecutionProfile {
            publication: Some(Arc::new(move |session_id, _source, event| {
                captured_for_hook
                    .lock()
                    .expect(
                        "captured parent events mutex must remain unpoisoned throughout the test",
                    )
                    .push((session_id.to_string(), event.clone()));
            })),
            ..Default::default()
        },
        system_prompt: Some("workflow system".into()),
        external_instructions: None,
        environment_prompt: None,
        legacy_embedded_instructions: false,
        broker: None,
        permission_mode: None,
        frozen_date: None,
        frozen_language: None,
        progress_tx: None,
        subagent_ctx_builder: Some(
            captured_for_ctx as Arc<dyn crate::session::subagent::SubagentV2ContextBuilder>,
        ),
        agent_prompt_builder: Arc::new(|_, _, _, _| String::new()),
        model_factory: Arc::new(|_, _, _| crate::agent::workflow::WorkflowModel {
            model: Arc::new(WorkflowCaptureModel {
                requests: std::sync::Mutex::new(Vec::new()),
            }),
            model_name: "workflow-test".into(),
            tier: None,
        }),
        middleware_factory: Arc::new(EnqueueFailingFactory),
        system_prompt_fallback: Arc::new(|_, _, _| "fallback".into()),
        forwarder_launcher: Arc::new(move |mut handles, _session_id, _on_event| {
            let done = Arc::clone(&done_for_launcher);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        Some(_) = handles.render_rx.recv() => {},
                        Some(_) = handles.state_rx.recv() => {},
                        Ok(_) = handles.observe_rx.recv() => {},
                        else => break,
                    }
                }
                done.store(true, Ordering::SeqCst);
            })
        }),
        langfuse_hooks: None,
        langfuse_event_handler: None,
        meta_harness_disabled: Default::default(),
        meta_harness: Default::default(),
        runtime_env: None,
        live_frozen: None,
    };

    let result = crate::agent::workflow::WorkflowAgentExecutor::new(ctx)
        .execute(AgentRunParams {
            run_id: "workflow-enqueue-run".into(),
            agent_id: 1,
            prompt: "task".into(),
            schema: None,
            model: None,
            max_tokens: None,
            agent_type: None,
            isolation: None,
            allowed_tools: None,
            label: None,
            phase: None,
        })
        .await;

    match result {
        AgentRunResult::Dead { reason, detail, .. } => {
            assert_eq!(reason.as_deref(), Some("initial-prompt-enqueue-failed"));
            let detail = detail.unwrap_or_default();
            assert!(
                detail.contains("could not be admitted"),
                "失败详情必须指认入队失败: {detail}"
            );
            assert!(
                detail.contains("injected MQ enqueue failure"),
                "失败详情必须带原始原因: {detail}"
            );
        }
        other => panic!("expected Dead, got {other:?}"),
    }
    assert!(
        forwarder_done.load(Ordering::SeqCst),
        "失败分支必须等 forwarder 结束"
    );
    let session = captured
        .session
        .lock()
        .expect("captured session mutex must remain unpoisoned throughout the test")
        .clone()
        .expect("execute 必须已构建 v2 会话");
    assert!(
        session.config().cancel_token.is_cancelled(),
        "失败分支必须关闭会话作用域"
    );
    let child = resources
        .threads()
        .into_iter()
        .find(|meta| meta.parent_thread_id.as_deref() == Some("workflow-parent") && meta.hidden)
        .expect("入队失败时 child 已落库");
    assert_eq!(
        child.agent_status,
        peri_acp_types::thread::AgentStatus::Error,
        "入队失败必须写失败终态"
    );
    assert_eq!(
        child.work_state,
        peri_acp_types::thread::WorkState::Idle,
        "入队失败后不得留下续跑意图"
    );

    let events = captured_parent_events
        .lock()
        .expect("captured parent events mutex must remain unpoisoned throughout the test");
    assert!(
        events
            .iter()
            .all(|(session_id, _)| session_id == "workflow-parent"),
        "父侧事件以父会话 id 发布"
    );
    assert_eq!(
        events
            .iter()
            .filter(|(_, event)| matches!(
                event.payload(),
                peri_acp_types::event::ExecutorEvent::SubagentStarted { .. }
            ))
            .count(),
        1,
        "入队失败路径先发恰好一次 Started"
    );
    let stopped: Vec<_> = events
        .iter()
        .filter_map(|(_, event)| match event.payload() {
            peri_acp_types::event::ExecutorEvent::SubagentStopped {
                result,
                is_error,
                instance_id,
                ..
            } => Some((result.clone(), *is_error, instance_id.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(stopped.len(), 1, "入队失败路径恰好一次 Stopped");
    let (summary, is_error, instance_id) = &stopped[0];
    assert!(*is_error);
    assert!(
        summary.contains("could not be admitted"),
        "Stopped 摘要须带失败原因: {summary}"
    );
    let stopped_event = events.last().expect("至少包含 Started 与 Stopped 两个事件");
    assert!(
        matches!(
            stopped_event.1.payload(),
            peri_acp_types::event::ExecutorEvent::SubagentStopped { .. }
        ),
        "Stopped 必须是该 child 的最后一个事件"
    );
    let origin = stopped_event
        .1
        .child_origin()
        .expect("Stopped 必须包裹 child origin");
    assert_eq!(origin.child_thread_id, *instance_id);
    assert_eq!(child.id, *instance_id, "instance_id 即 child thread id");
}

/// 有效迭代上限按实际解析值记录：无 agentType 的 200 与定义 max_turns（含
/// builtin coder 400）不能统一成一个默认值。
#[test]
fn iteration_limit_comes_from_the_resolved_agent_definition() {
    use peri_acp_types::workflow::IterationLimitSource;

    assert_eq!(
        crate::agent::workflow::agent::resolve_iteration_limit(None),
        (200, IterationLimitSource::Default),
        "无 agentType 时按执行器回落值记录"
    );

    let builtin_coder = WorkflowAgentDefinition {
        model: None,
        allowed_tools: None,
        disallowed_tools: Vec::new(),
        skill_names: Vec::new(),
        // builtin coder 的 max_turns 经 middleware 映射为 400。
        max_iterations: 400,
        prompt_overrides: None,
    };
    assert_eq!(
        crate::agent::workflow::agent::resolve_iteration_limit(Some(&builtin_coder)),
        (400, IterationLimitSource::AgentDefinition),
        "定义 max_turns 按解析值记录，不写死 200"
    );

    let custom_override = WorkflowAgentDefinition {
        max_iterations: 123,
        ..builtin_coder.clone()
    };
    assert_eq!(
        crate::agent::workflow::agent::resolve_iteration_limit(Some(&custom_override)),
        (123, IterationLimitSource::AgentDefinition),
        "覆盖值按定义解析，不写死 200/400"
    );

    let no_max_turns = WorkflowAgentDefinition {
        max_iterations: 0,
        ..builtin_coder
    };
    assert_eq!(
        crate::agent::workflow::agent::resolve_iteration_limit(Some(&no_max_turns)),
        (200, IterationLimitSource::Default),
        "定义未给出正向 max_turns 时同样回落，来源保持 default"
    );
}
