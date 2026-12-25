use super::Arc;
use super::BaseMessage;
use super::BaseTool;
use super::HostFixture;
use super::RwLock;
use super::SubAgentTool;
use super::SubagentLlmSource;

// ─── Fork path tests ────────────────────────────────────────────────────

/// Fork inherits parent messages
#[tokio::test]
async fn test_fork_inherits_parent_messages() {
    let parent_messages: Arc<RwLock<Vec<BaseMessage>>> = Arc::new(RwLock::new(Vec::new()));
    parent_messages.write().push(BaseMessage::human("Hello"));
    parent_messages.write().push(BaseMessage::ai("Hi there"));

    let msg_capture: Arc<std::sync::Mutex<usize>> = Arc::new(std::sync::Mutex::new(0));
    let msg_capture_clone = Arc::clone(&msg_capture);

    #[derive(Clone)]
    struct ForkTestLLM {
        msg_count: Arc<std::sync::Mutex<usize>>,
    }
    impl ForkTestLLM {
        async fn respond(
            &self,
            request: peri_model::ModelRequest,
            cancellation: tokio_util::sync::CancellationToken,
        ) -> Vec<peri_model::ModelResult<peri_model::ModelStreamEvent>> {
            use crate::subagent::test_support;
            let _ = &cancellation;
            let messages = test_support::base_messages(&request);
            let defined = test_support::defined_tools(&request);
            let _tools: Vec<&dyn BaseTool> = defined.iter().map(|t| t as &dyn BaseTool).collect();

            *self.msg_count.lock().unwrap() = messages.len();
            test_support::text_events("fork-done")
        }
    }
    crate::subagent::test_support::fixture_model_impl!(ForkTestLLM);

    let host = HostFixture::open("fixture-fork-inherit").await;
    let t = host.bind(
        SubAgentTool::new(
            Arc::new(vec![]),
            None,
            Arc::new(move |_: Option<&str>| {
                crate::subagent::test_support::fixture_source(
                    std::sync::Arc::new(ForkTestLLM {
                        msg_count: Arc::clone(&msg_capture_clone),
                    }),
                    "fixture-scripted",
                )
            }),
            host.cwd.clone(),
        )
        .with_parent_messages(Arc::clone(&parent_messages)),
    );

    let result = host
        .invoke_and_wait(
            &t,
            serde_json::json!({
                "fork": true,
                "prompt": "do the thing"
            }),
            host.context(&[]),
        )
        .await
        .unwrap();

    assert!(
        result.contains("fork-done"),
        "Fork should execute: {}",
        result
    );
    // Messages should include: 2 parent history + 1 system + 1 fork directive (human) = 4+
    let count = *msg_capture.lock().unwrap();
    assert!(
        count >= 3,
        "Fork should receive parent messages (got {})",
        count
    );
}

/// Fork registers all tools including Agent (no hard-coded exclusion)
#[tokio::test]
async fn test_fork_tool_surface_excludes_child_absent_capabilities() {
    let parent_messages: Arc<RwLock<Vec<BaseMessage>>> = Arc::new(RwLock::new(Vec::new()));

    let tools_capture: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let tools_capture_clone = Arc::clone(&tools_capture);

    #[derive(Clone)]
    struct ToolsCheckLLM {
        captured: Arc<std::sync::Mutex<Vec<String>>>,
    }
    impl ToolsCheckLLM {
        async fn respond(
            &self,
            request: peri_model::ModelRequest,
            cancellation: tokio_util::sync::CancellationToken,
        ) -> Vec<peri_model::ModelResult<peri_model::ModelStreamEvent>> {
            use crate::subagent::test_support;
            let _ = &cancellation;
            let defined = test_support::defined_tools(&request);
            let tools: Vec<&dyn BaseTool> = defined.iter().map(|t| t as &dyn BaseTool).collect();
            *self.captured.lock().unwrap() = tools.iter().map(|t| t.name().to_string()).collect();
            test_support::text_events("tools-check")
        }
    }
    crate::subagent::test_support::fixture_model_impl!(ToolsCheckLLM);

    // 父工具面包含子链不具备的扩展面（Agent/AskUser/builtin workflow 与 cron 实例）
    // 与工作区工具。builtin 面依**可信实例身份**排除（不按名字猜）：夹具声明
    // `builtin_mcp_instance`（P5 起 workflow 是 builtin 实例，模型面名字
    // `mcp__workflow__Workflow`）。
    let parent_tools: Vec<Arc<dyn BaseTool>> = vec![
        super::make_tool("Read"),
        super::make_tool("Agent"),
        super::make_tool("AskUserQuestion"),
        Arc::new(CapabilityTool {
            name: "mcp__workflow__Workflow",
            builtin_instance: Some("workflow"),
        }),
        Arc::new(CapabilityTool {
            name: "cron_list",
            builtin_instance: Some("cron"),
        }),
    ];

    let host = HostFixture::open("fixture-fork-tools").await;
    let t = host.bind(
        SubAgentTool::new(
            Arc::new(parent_tools),
            None,
            Arc::new(move |_: Option<&str>| {
                crate::subagent::test_support::fixture_source(
                    std::sync::Arc::new(ToolsCheckLLM {
                        captured: Arc::clone(&tools_capture_clone),
                    }),
                    "fixture-scripted",
                )
            }),
            host.cwd.clone(),
        )
        .with_parent_messages(parent_messages),
    );

    host.invoke_and_wait(
        &t,
        serde_json::json!({
            "fork": true,
            "prompt": "check tools"
        }),
        host.context(&[]),
    )
    .await
    .unwrap();

    let captured = tools_capture.lock().unwrap();
    // 子链能力收缩（H1/fork 继承策略）：扩展面不得进入子请求工具面，
    // 而 deferred 元工具与工作区工具保持可用（同一 tool_filter 派生）。
    for excluded in [
        "Agent",
        "AskUserQuestion",
        "RestartWorkspace",
        "mcp__workflow__Workflow",
        "cron_list",
    ] {
        assert!(
            !captured.iter().any(|name| name == excluded),
            "{excluded} 不得进入 fork 工具面, got: {:?}",
            *captured
        );
    }
    assert!(
        captured.contains(&"Read".to_string()),
        "Fork 应保留工作区工具, got: {:?}",
        *captured
    );
    assert!(
        captured.contains(&"ToolSearch".to_string())
            && captured.contains(&"ToolInvoke".to_string()),
        "Fork 应保留 deferred 元工具, got: {:?}",
        *captured
    );
}

/// Fork without parent_messages succeeds with empty ToolContext messages
#[tokio::test]
async fn test_fork_without_parent_messages_returns_error() {
    let host = HostFixture::open("fixture-fork-empty").await;
    let t = host.bind(super::make_subagent_tool(vec![]));

    // Fork 现在从 ToolContext 获取消息（而非 self.parent_messages），
    // 空消息也是合法输入。
    let result = host
        .invoke_and_wait(
            &t,
            serde_json::json!({
                "fork": true,
                "prompt": "do something"
            }),
            host.context(&[]),
        )
        .await;
    assert!(
        result.is_ok(),
        "Fork with empty ToolContext messages should succeed, got: {:?}",
        result.err()
    );
}

/// Fork system prompt is consistent with system_builder（H1：经生产装配的
/// bridge base system 捕获最终请求面）
#[tokio::test]
async fn test_fork_system_prompt_consistent() {
    let parent_messages: Arc<RwLock<Vec<BaseMessage>>> = Arc::new(RwLock::new(Vec::new()));

    let model = super::mock_model::RecordingModel::new("sys-check");
    let host = HostFixture::open("fixture-fork-system").await;
    let t = host.bind(
        SubAgentTool::new(
            Arc::new(vec![]),
            None,
            Arc::new({
                let model = Arc::clone(&model);
                move |_: Option<&str>| {
                    SubagentLlmSource::model(
                        model.clone() as Arc<dyn peri_model::Model>,
                        "mock-model",
                    )
                }
            }),
            host.cwd.clone(),
        )
        .with_parent_messages(parent_messages)
        .with_system_builder(Arc::new(|_ov, _cwd, _skill_access, _projection| {
            "FORK-TEST-SYSTEM".to_string()
        })),
    );

    host.invoke_and_wait(
        &t,
        serde_json::json!({
            "fork": true,
            "prompt": "check system"
        }),
        host.context(&[]),
    )
    .await
    .unwrap();

    let captured = model.last_system();
    assert!(
        captured.contains("FORK-TEST-SYSTEM"),
        "Fork system prompt should contain builder output, got: {}",
        captured
    );
}

/// [回归测试] SubAgent fork 的身份来自 `system_builder` 的子能力投影，
/// **不复制父冻结字节**（H1/M3）。
///
/// 历史（审计 prompt-sections-audit.md 条目 7）fork 曾优先复用父冻结
/// system prompt；H2/H3 起父冻结输入只能作为投影输入，逐字继承会把父能力
/// （HITL/子代理声明）带进子请求面。本测试经生产 bridge 捕获最终请求面：
/// 身份恰一次（base system），且不含父字节。
#[tokio::test]
async fn test_fork_identity_is_projected_not_parent_bytes() {
    let parent_messages: Arc<RwLock<Vec<BaseMessage>>> = Arc::new(RwLock::new(Vec::new()));

    let model = super::mock_model::RecordingModel::new("frozen-check");
    let host = HostFixture::open("fixture-fork-identity").await;
    let t = host.bind(
        SubAgentTool::new(
            Arc::new(vec![]),
            None,
            Arc::new({
                let model = Arc::clone(&model);
                move |_: Option<&str>| {
                    SubagentLlmSource::model(
                        model.clone() as Arc<dyn peri_model::Model>,
                        "mock-model",
                    )
                }
            }),
            host.cwd.clone(),
        )
        .with_parent_messages(parent_messages)
        .with_system_builder(Arc::new(|_ov, _cwd, _skill_access, _projection| {
            "BUILDER-SYSTEM-PROMPT".to_string()
        })),
    );

    host.invoke_and_wait(
        &t,
        serde_json::json!({
            "fork": true,
            "prompt": "check projected prefix"
        }),
        host.context(&[]),
    )
    .await
    .unwrap();

    let system = model.last_system();
    assert!(
        system.contains("BUILDER-SYSTEM-PROMPT"),
        "fork 身份应来自 system_builder 投影, got: {system}"
    );
    assert!(
        !system.contains("FROZEN-PARENT-SYSTEM-PROMPT"),
        "不能继承父冻结字节, got: {system}"
    );
    // 身份恰一次：只出现在 bridge base system；非 system 消息（对话体）不得再出现
    // 身份文本（H1 起不写 transcript）。`conversation_texts` 以 "[system]" 前缀
    // 标记 system 条目，这里显式排除后计数。
    let texts = super::mock_model::conversation_texts(&model.last_messages());
    let non_system_identity = texts
        .iter()
        .filter(|text| !text.starts_with("[system]"))
        .filter(|text| text.contains("BUILDER-SYSTEM-PROMPT"))
        .count();
    assert_eq!(
        non_system_identity, 0,
        "identity must appear exactly once (base system only): {texts:?}"
    );
}

/// Fork directive includes RULES
#[tokio::test]
async fn test_fork_directive_includes_rules() {
    let parent_messages: Arc<RwLock<Vec<BaseMessage>>> = Arc::new(RwLock::new(Vec::new()));

    let last_capture: Arc<std::sync::Mutex<String>> =
        Arc::new(std::sync::Mutex::new(String::new()));
    let last_capture_clone = Arc::clone(&last_capture);

    #[derive(Clone)]
    struct DirectiveCheckLLM {
        last: Arc<std::sync::Mutex<String>>,
    }
    impl DirectiveCheckLLM {
        async fn respond(
            &self,
            request: peri_model::ModelRequest,
            cancellation: tokio_util::sync::CancellationToken,
        ) -> Vec<peri_model::ModelResult<peri_model::ModelStreamEvent>> {
            use crate::subagent::test_support;
            let _ = &cancellation;
            let messages = test_support::base_messages(&request);
            let defined = test_support::defined_tools(&request);
            let _tools: Vec<&dyn BaseTool> = defined.iter().map(|t| t as &dyn BaseTool).collect();

            let last = messages.last().map(|m| m.content()).unwrap_or_default();
            *self.last.lock().unwrap() = last;
            test_support::text_events("directive-check")
        }
    }
    crate::subagent::test_support::fixture_model_impl!(DirectiveCheckLLM);

    let host = HostFixture::open("fixture-fork-directive").await;
    let t = host.bind(
        SubAgentTool::new(
            Arc::new(vec![]),
            None,
            Arc::new(move |_: Option<&str>| {
                crate::subagent::test_support::fixture_source(
                    std::sync::Arc::new(DirectiveCheckLLM {
                        last: Arc::clone(&last_capture_clone),
                    }),
                    "fixture-scripted",
                )
            }),
            host.cwd.clone(),
        )
        .with_parent_messages(parent_messages),
    );

    host.invoke_and_wait(
        &t,
        serde_json::json!({
            "fork": true,
            "prompt": "my directive task"
        }),
        host.context(&[]),
    )
    .await
    .unwrap();

    let last = last_capture.lock().unwrap();
    assert!(
        last.contains("<fork_directive>"),
        "Fork directive should contain <fork_directive>, got: {}",
        *last
    );
    assert!(
        last.contains("RULES"),
        "Fork directive should contain RULES, got: {}",
        *last
    );
    assert!(
        last.contains("my directive task"),
        "Fork directive should contain the prompt, got: {}",
        *last
    );
}

// ─── 子链继承策略（单一权威）决策单测：不需要 durable 执行 ───────────────────

/// 夹具工具：可按名与可信 builtin 实例身份声明排除面。
struct CapabilityTool {
    name: &'static str,
    builtin_instance: Option<&'static str>,
}

#[async_trait::async_trait]
impl BaseTool for CapabilityTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "capability fixture"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    /// 夹具工具一律 direct：继承策略的决策在请求工具面上可观察，
    /// 否则「被排除」与「本就不在工具面（deferred）」无法区分。
    fn is_direct(&self) -> bool {
        true
    }
    fn builtin_mcp_instance(&self) -> Option<&str> {
        self.builtin_instance
    }
    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok(String::new())
    }
}

fn capability_tools() -> Vec<Arc<dyn BaseTool>> {
    vec![
        Arc::new(CapabilityTool {
            name: "Agent",
            builtin_instance: None,
        }),
        Arc::new(CapabilityTool {
            name: "AskUserQuestion",
            builtin_instance: None,
        }),
        Arc::new(CapabilityTool {
            name: "RestartWorkspace",
            builtin_instance: None,
        }),
        // P5：workflow 编排面整体是 builtin `workflow` 实例的 deferred 工具
        // （模型面 `mcp__workflow__*`），排除按**实例身份**整体命中——
        // `Workflow` / `WorkflowStatus` / `WorkflowKill` 同一条规则，
        // 不再按裸名 `Workflow` 逐名猜。
        Arc::new(CapabilityTool {
            name: "mcp__workflow__Workflow",
            builtin_instance: Some("workflow"),
        }),
        Arc::new(CapabilityTool {
            name: "mcp__workflow__WorkflowStatus",
            builtin_instance: Some("workflow"),
        }),
        Arc::new(CapabilityTool {
            name: "cron_list",
            builtin_instance: Some("cron"),
        }),
        // 非 builtin 的用户 MCP 工具（名字与 builtin 面相近）：不按名字猜，
        // 实例身份为 None 即不命中排除名单，照常继承。
        Arc::new(CapabilityTool {
            name: "mcp__user__cron",
            builtin_instance: None,
        }),
        Arc::new(CapabilityTool {
            name: "Read",
            builtin_instance: None,
        }),
        Arc::new(CapabilityTool {
            name: "Bash",
            builtin_instance: Some("workspace"),
        }),
    ]
}

/// 继承策略：Agent / AskUser / builtin workflow 与 cron 实例全部闭合；工作区工具保持。
#[test]
fn child_inheritance_filter_closes_extension_faces_and_keeps_workspace() {
    use crate::subagent::fork;
    let filter = fork::child_inheritance_filter();
    let tools = capability_tools();
    let allowed: Vec<&str> = tools
        .iter()
        .filter(|tool| filter(tool.as_ref()))
        .map(|tool| tool.name())
        .collect();
    assert_eq!(
        allowed,
        vec!["mcp__user__cron", "Read", "Bash"],
        "只有非扩展面的工具有效"
    );
}

/// 定义型与 fork 共用同一策略：`canonical_tool_filter`（含 `*` 继承）与
/// `filter_tools` 结果一致闭合。
#[test]
fn definition_and_fork_share_one_inheritance_policy() {
    use crate::subagent::fork;
    use peri_mcp_core::agent_definition::ToolsValue;
    let tools = capability_tools();
    let star = ToolsValue::List(vec!["*".to_string()]);
    let definition_filter = fork::canonical_tool_filter(&star, &ToolsValue::Empty);
    let names: Vec<&str> = tools
        .iter()
        .filter(|tool| definition_filter(tool.as_ref()))
        .map(|tool| tool.name())
        .collect();
    assert_eq!(names, vec!["mcp__user__cron", "Read", "Bash"]);

    let filtered = fork::filter_tools(&tools, &star, &ToolsValue::Empty);
    let filtered_names: Vec<&str> = filtered.iter().map(|tool| tool.name()).collect();
    assert_eq!(
        filtered_names,
        vec!["mcp__user__cron", "Read", "Bash"],
        "filter_tools 与 canonical_tool_filter 同一决策"
    );
}

/// fork 生成的 spawn config 使用同一策略：前台/后台路径传入的过滤在组合后
/// 仍然闭合扩展面（直接检查 `SubagentSpawnConfig.tool_filter` 决策）。
#[tokio::test]
async fn fork_spawn_config_filter_closes_extension_tools() {
    use peri_agent::session::subagent::{ForkDirectiveKind, SubagentCancelPolicy};
    let model = super::mock_model::RecordingModel::new("done");
    let parent_tools = Arc::new(capability_tools());
    let tool = SubAgentTool::new(
        Arc::clone(&parent_tools),
        None,
        Arc::new({
            let model = Arc::clone(&model);
            move |_: Option<&str>| {
                SubagentLlmSource::model(model.clone() as Arc<dyn peri_model::Model>, "mock-model")
            }
        }),
        "/tmp".to_string(),
    );
    let config = tool.spawn_config_base(
        "fork".to_string(),
        "do it".to_string(),
        Vec::new(),
        SubagentCancelPolicy::Cascade,
        200,
        Some(ForkDirectiveKind::Fork),
        SubagentLlmSource::model(
            Arc::clone(&model) as Arc<dyn peri_model::Model>,
            "mock-model",
        ),
        parent_tools.iter().cloned().collect(),
        crate::subagent::fork::child_inheritance_filter(),
        Some("FORK_IDENTITY".to_string()),
        Vec::new(),
        "/tmp".to_string(),
        None,
    );
    for tool in parent_tools.iter() {
        let kept = (config.tool_filter)(tool.as_ref());
        match tool.name() {
            "Agent"
            | "AskUserQuestion"
            | "RestartWorkspace"
            | "mcp__workflow__Workflow"
            | "mcp__workflow__WorkflowStatus"
            | "cron_list" => {
                assert!(!kept, "{} 不得进入 fork 工具面", tool.name())
            }
            _ => assert!(kept, "{} 应保持可继承", tool.name()),
        }
    }
}

/// deferred 面同样闭合：会话工具目录（ToolSearch 索引来源）用同一
/// `tool_filter` 构建 published 视图，被策略拒绝的扩展面不会经 deferred
/// 搜索/执行重新可见。
#[test]
fn child_inheritance_filter_closes_deferred_catalog_view() {
    let tools = capability_tools();
    let mut base = std::collections::BTreeMap::new();
    for tool in tools {
        base.insert(tool.name().to_string(), tool);
    }
    let catalog = peri_agent::session::tool_catalog::SessionToolCatalog::with_filter(
        base,
        None,
        crate::subagent::fork::child_inheritance_filter(),
    );
    let names: Vec<String> = catalog.snapshot().tools.keys().cloned().collect();
    for excluded in [
        "Agent",
        "AskUserQuestion",
        "RestartWorkspace",
        "mcp__workflow__Workflow",
        "cron_list",
    ] {
        assert!(
            !names.iter().any(|name| name == excluded),
            "{excluded} 不得进入 deferred 目录视图: {names:?}"
        );
    }
    assert!(names.iter().any(|name| name == "Read"), "{names:?}");
}

// ─── Fork 上下文门（启动前） ────────────────────────────────────────────────

/// 不得被执行到的假模型：被上下文门拒绝的 fork 不会装配子执行。
#[derive(Clone)]
struct UnreachableForkModel;

impl UnreachableForkModel {
    async fn respond(
        &self,
        _request: peri_model::ModelRequest,
        _cancellation: tokio_util::sync::CancellationToken,
    ) -> Vec<peri_model::ModelResult<peri_model::ModelStreamEvent>> {
        panic!("fork 应在上下文门被拒绝，不得进入子执行")
    }
}
crate::subagent::test_support::fixture_model_impl!(UnreachableForkModel);

/// 父上下文使用率 > 75% 时同步与后台 fork 均拒绝：不进入子执行装配
/// （LLM 工厂零调用），反馈包含实际使用率与改用非 fork 子 agent 的引导。
#[tokio::test]
async fn test_fork_rejected_when_parent_context_above_limit() {
    let host = HostFixture::open("fixture-fork-context-gate").await;
    let llm_factory_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = Arc::clone(&llm_factory_calls);

    let tool = host.bind(SubAgentTool::new(
        Arc::new(vec![]),
        None,
        Arc::new(move |_: Option<&str>| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::subagent::test_support::fixture_source(
                Arc::new(UnreachableForkModel),
                "fixture-scripted",
            )
        }),
        host.cwd.clone(),
    ));

    for (label, extra) in [
        ("sync", serde_json::json!({})),
        (
            "background",
            serde_json::json!({ "run_in_background": true }),
        ),
    ] {
        let mut ctx = host.context(&[]);
        ctx.context_usage = Some(peri_agent::tools::ContextUsage {
            used_tokens: 80_000,
            context_window: 100_000,
        });
        let mut input = serde_json::json!({ "fork": true, "prompt": "do the thing" });
        for (key, value) in extra.as_object().expect("fixture object") {
            input[key] = value.clone();
        }

        let error = host
            .invoke_and_wait(&tool, input, ctx)
            .await
            .expect_err(&format!("{label} fork 在使用率 80% 时应被拒绝"));
        let message = error.to_string();
        assert!(message.contains("fork mode is unavailable"), "{message}");
        assert!(message.contains("80.0%"), "应给出实际使用率: {message}");
        assert!(
            message.contains("subagent_type"),
            "应引导改用非 fork 子 agent: {message}"
        );
    }

    assert_eq!(
        llm_factory_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "被拒绝的 fork 不得进入子执行装配"
    );
}

/// 上下文门只在 fork 启动前生效：非 fork 子 agent 调用不受父上下文压力影响。
#[tokio::test]
async fn test_non_fork_invocation_ignores_fork_context_gate() {
    let host = HostFixture::open("fixture-fork-context-gate-non-fork").await;
    let tool = host.bind(SubAgentTool::new(
        Arc::new(vec![]),
        None,
        Arc::new(|_: Option<&str>| {
            crate::subagent::test_support::fixture_source(
                Arc::new(UnreachableForkModel),
                "fixture-scripted",
            )
        }),
        host.cwd.clone(),
    ));

    let mut ctx = host.context(&[]);
    ctx.context_usage = Some(peri_agent::tools::ContextUsage {
        used_tokens: 80_000,
        context_window: 100_000,
    });

    // 缺少 subagent_type 时走到定义解析前的参数错误——证明没有触发 fork 门，
    // 也证明门不误伤非 fork 路径（错误来自缺失参数而非上下文使用率）。
    let error = host
        .invoke_and_wait(&tool, serde_json::json!({ "prompt": "do the thing" }), ctx)
        .await
        .expect_err("缺少 subagent_type 应报参数错误");
    let message = error.to_string();
    assert!(!message.contains("fork mode is unavailable"), "{message}");
    assert!(message.contains("subagent_type"), "{message}");
}
