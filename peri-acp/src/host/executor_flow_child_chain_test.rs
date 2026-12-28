//! H1/H2：真实生产子链请求捕获（ACP 装配 + 真实 middlewares + bridge）。
//!
//! 与 `executor_flow_dynamic_test.rs` 的差别：本模块用**真实**生产子链装配器
//! （`child_chain_assembler` → `SubagentChainAssemblerImpl` +
//! `build_subagent_middlewares`：AgentsMd→Skills→[SkillPreload]→Todo→[ToolSearch]）
//! 与真实 durable 子会话，捕获子 Agent 的最终 `ModelRequest`，覆盖 H1
//! （`before_agent` 之后的真实贡献到达请求）与 H2（按子链真实装配的能力声明）。
//! **不使用**空链或合成中间件替身。

use crate::host::executor_flow_tests::dynamic_tests;
#[cfg(not(windows))]
use crate::host::executor_flow_tests::CapturePromptModel;
use crate::session::executor::FrozenSessionData;
use crate::session::executor::SessionContext;
use crate::session::SessionManager;
use async_trait::async_trait;
use peri_acp_types::messages::BaseMessage;
#[cfg(not(windows))]
use peri_model::Model;
#[cfg(not(windows))]
use peri_model::ModelMessage;
#[cfg(not(windows))]
use peri_model::ModelRequest;
use serial_test::serial;
use std::sync::Arc;
use std::sync::Mutex;

#[cfg(not(windows))]
mod captured {
    use super::*;
    use peri_acp_types::tasks::TaskManager as _;
    use peri_agent::session::subagent::{
        ForkDirectiveKind, SessionFactory, SubagentCancelPolicy, SubagentLlmSource,
        SubagentResumeConfig, SubagentSpawnConfig,
    };
    use peri_agent::tools::BaseTool;
    use serde_json::{json, Value};

    const IDENTITY: &str = "CHILD_PROJECTED_IDENTITY_SENTINEL";
    const PARENT_ANCHOR: &str = "PARENT_TURN_MARKER";

    /// 生产子链装配器（与 `requests/session_lifecycle.rs` 的接线同源：子链技能面
    /// 来自会话级 MCP registry；无 registry 时技能面为空，不回落磁盘）。
    fn child_chain_assembler(
        manager: &crate::session::SessionManager,
        session_id: &str,
    ) -> Arc<dyn peri_agent::session::subagent::SubagentChainAssembler> {
        Arc::new(
            peri_middlewares::subagent::SubagentChainAssemblerImpl::with_registry(
                manager.mcp_skill_registry_for(session_id),
            ),
        )
    }

    /// 子链 deferred 工具执行入口（生产同源：`ExecuteExtraToolResolver`）。
    fn child_tool_invocation_resolver() -> Arc<dyn peri_agent::tools::ToolInvocationResolver> {
        Arc::new(peri_middlewares::ExecuteExtraToolResolver::default())
    }

    /// 冻结输入 sentinel：父身份 + 项目指令 + 技能摘要；`disabled` 决定子链关闭位。
    fn chain_frozen(disabled: &[&str]) -> FrozenSessionData {
        use peri_acp_types::meta_harness::MetaHarnessState;
        use peri_agent::session::FrozenContext;

        FrozenSessionData::from_frozen_parts(
            FrozenContext::builder()
                .system_prompt("BASE_FROZEN_SYSTEM_SENTINEL")
                .claude_md("FROZEN_CLAUDE_SENTINEL")
                .skill_summary("FROZEN_SKILLS_SENTINEL")
                .date("1999-12-31")
                .meta_harness(MetaHarnessState {
                    disabled_middlewares: disabled.iter().map(|name| (*name).to_string()).collect(),
                    ..Default::default()
                })
                .build(),
            None,
        )
    }

    /// ToolSearch fixture and a direct Read fixture with no external side effects.
    struct FixtureTool(&'static str);

    #[async_trait]
    impl BaseTool for FixtureTool {
        fn name(&self) -> &str {
            self.0
        }

        fn is_direct(&self) -> bool {
            self.0 == "Read"
        }

        fn description(&self) -> &str {
            "fixture tool for the production child chain"
        }

        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {}})
        }

        async fn invoke(
            &self,
            _: Value,
            _: peri_acp_types::tools::ToolContext<'_>,
        ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            Ok("\"fixture\"".into())
        }
    }

    #[derive(Clone, Copy)]
    struct ChildOptions {
        fork: bool,
    }

    impl ChildOptions {
        const DEFINED: Self = Self { fork: false };
        const FORK: Self = Self { fork: true };
    }

    /// 等待后台子执行完成首轮请求并结束，避免恢复/断言与执行竞争。
    ///
    /// 必须等待注册该子任务的 TaskManager（父侧目录）；子会话自己的目录在
    /// spawn 返回时还没有任何任务，立即判空闲会把「尚未开始」误当成「已完成」。
    async fn wait_child_idle(manager: &peri_agent::agent::async_tasks::TaskManager) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !manager.is_execution_idle() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(manager.is_execution_idle(), "后台子执行必须结束");
    }

    /// 经真实 ACP 装配面跑一次子 Agent（恒后台），返回捕获到的请求。
    async fn run_captured_child(disabled: &[&str], options: ChildOptions) -> Vec<ModelRequest> {
        run_captured_child_with_tools(disabled, options, None).await
    }

    async fn run_captured_child_with_tools(
        disabled: &[&str],
        options: ChildOptions,
        allowed: Option<Vec<String>>,
    ) -> Vec<ModelRequest> {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let child_model = Arc::new(CapturePromptModel {
            requests: Arc::clone(&requests),
        });
        let tmp = tempfile::tempdir().unwrap();
        let (mut ctx, manager) =
            crate::host::executor_flow_tests::make_session_context_with_manager(
                "child-chain-capture",
                &tmp,
            )
            .await;
        let sentinel = chain_frozen(disabled);
        let workspace = tempfile::tempdir().unwrap();
        let _resources =
            dynamic_tests::bind_child_fixture_resources(&mut ctx, workspace.path(), &sentinel)
                .await;
        let (out, _) = crate::host::executor_flow_tests::make_stage_build(&ctx)(
            crate::host::executor_flow_tests::make_stage_request(sentinel.clone(), None),
        )
        .unwrap();
        // 真实子链装配器（与生产同型：`SubagentChainAssemblerImpl::with_registry`；
        // 生产接线在 middlewares 侧 `assembly.rs`，本层不引用）。
        let chain_assembler = child_chain_assembler(&manager, &ctx.session_id);
        let restrict = allowed.is_some();
        let tool_filter =
            peri_agent::session::tool_catalog::ToolFilterPolicy::canonical(allowed, Vec::new());
        let identity = if restrict {
            let access = peri_middlewares::skills::SkillsMiddleware::access_for_filter(|tool| {
                tool_filter(tool)
            });
            let state = sentinel.meta_harness();
            let plan = peri_acp_types::meta_harness::AssemblyPlan::new(
                &state.disabled_middlewares,
                peri_acp_types::meta_harness::ExecutionProfile::Child,
            );
            let template = crate::session::derived_prompt_template(
                state,
                None,
                sentinel.language(),
                &plan,
                access,
            );
            template.render(
                &crate::prompt::PromptEnv::frozen(
                    &ctx.cwd,
                    sentinel.date(),
                    sentinel.runtime_env(),
                ),
                ctx.agent_catalog.as_ref(),
            )
        } else {
            IDENTITY.into()
        };
        let mut tools: Vec<Arc<dyn BaseTool>> = vec![Arc::new(FixtureTool("FixtureDeferredTool"))];
        if restrict {
            tools.push(Arc::new(FixtureTool("Read")));
        }
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel();
        let config = SubagentSpawnConfig {
            agent_name: "captured-child".into(),
            prompt: "finish".into(),
            parent_messages: if options.fork {
                vec![BaseMessage::human(PARENT_ANCHOR)]
            } else {
                Vec::new()
            },
            cancel_policy: SubagentCancelPolicy::Independent,
            max_iterations: 1,
            fork_directive_kind: options.fork.then_some(ForkDirectiveKind::Fork),
            skill_names: vec![],
            llm: child_llm(&child_model),
            chain_assembler,
            tools,
            tool_filter,
            system_prompt: Some(identity),
            tool_invocation_resolver: Some(child_tool_invocation_resolver()),
            compact_config: None,
            context_budget: None,
            compact_llm: None,
            session_resources: ctx.session_resources.clone(),
            event_handler: None,
            bg_event_sender: Some(bg_tx),
            task_manager: Some(Arc::new(peri_agent::agent::async_tasks::TaskManager::new())),
            on_bg_complete: None,
            langfuse_bridge: None,
            on_subagent_start: None,
            on_subagent_stop: None,
            register_runtime: None,
            deregister_runtime: None,
            parent_agent_id: None,
            parent_tool_call_id: None,
            cancel_token: None,
            cwd: None,
            parent_thread_id: Some(ctx.session_id.clone()),
            frozen_claude_md: None,
            frozen_claude_local_md: None,
            frozen_skill_summary: None,
            frozen_date: None,
        };
        let spawned = SessionFactory::spawn_subagent(Some(&out.session), config)
            .await
            .expect("真实子链 spawn 必须成功");
        assert!(spawned.task_id.starts_with("bg-"), "后台委派必须登记任务");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while requests.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            !requests.lock().unwrap().is_empty(),
            "后台子会话必须发出模型请求"
        );
        let captured = requests.lock().unwrap().clone();
        assert_eq!(captured.len(), 1, "首轮恰一个模型请求");
        captured
    }

    #[tokio::test]
    #[serial]
    async fn child_wire_skills_follow_the_filtered_catalog() {
        for (name, load, discover) in [
            ("Read", false, false),
            ("SkillTool", true, false),
            ("DiscoverSkillsTool", false, true),
        ] {
            let captured = run_captured_child_with_tools(
                &[],
                ChildOptions::DEFINED,
                Some(vec![name.to_owned()]),
            )
            .await;
            let request = &captured[0];
            assert_eq!(
                request
                    .tools
                    .iter()
                    .map(|tool| tool.name.as_str())
                    .collect::<Vec<_>>(),
                [name],
            );
            let system = system_plane_text(request);
            for (name, expected) in [("SkillTool", load), ("DiscoverSkillsTool", discover)] {
                assert_eq!(request.tools.iter().any(|tool| tool.name == name), expected);
                assert_eq!(system.contains(name), expected, "{system}");
            }
            assert_eq!(
                system.contains("FROZEN_SKILLS_SENTINEL"),
                load || discover,
                "{system}"
            );
        }
    }

    /// 请求面 system 平面聚合：provider 适配器把**任意位置**的 System 消息提升为
    /// 请求级 system 段（anthropic `messages_to_anthropic` / openai-compatible
    /// `extract_system_message`），故断言按整个 system 平面而不是仅 `messages[0]`。
    ///
    /// 合并后两条路径的身份投递点不同、语义相同（恰一次、不丢失）：
    /// - spawn：bridge base system（`messages[0]` 首段）；
    /// - live resume：子会话持久历史起始的 System 消息（spawn 6b 写入），按消息
    ///   顺序出现在 system 平面。
    fn system_plane_text(request: &ModelRequest) -> String {
        request
            .messages
            .iter()
            .filter_map(|message| match message {
                ModelMessage::System { .. } => message.text_content(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// spawn 路径（定义型 / fork / 前后台）的**位置**约束：身份与请求时贡献必须
    /// 合并在 `messages[0]` 的 base system 段（缓存前缀语义由 bridge 保证）。
    /// resume 面的身份来自持久历史、位置不固定，故只有该路径豁免本断言。
    fn assert_base_system_first(request: &ModelRequest) {
        let first = request.messages.first();
        assert!(
            matches!(first, Some(ModelMessage::System { .. })),
            "首条必须是 base system: {first:?}"
        );
        let text = first
            .and_then(ModelMessage::text_content)
            .unwrap_or_default();
        assert_eq!(
            text.matches(IDENTITY).count(),
            1,
            "身份必须落在 base system 恰一次: {text}"
        );
    }

    /// 断言冻结输入 / 身份 / 延迟目录在请求面各自恰一次（H1）。
    fn assert_single_contributions(request: &ModelRequest) {
        let system = system_plane_text(request);
        assert_eq!(
            system.matches(IDENTITY).count(),
            1,
            "子身份恰一次: {system}"
        );
        assert_eq!(
            system.matches("FROZEN_CLAUDE_SENTINEL").count(),
            1,
            "项目指令（冻结 AgentsMd 贡献）恰一次: {system}"
        );
        assert_eq!(
            system.matches("FROZEN_SKILLS_SENTINEL").count(),
            1,
            "技能摘要（冻结 Skills 贡献）恰一次: {system}"
        );
        assert_eq!(
            system.matches("## Deferred Tools").count(),
            1,
            "延迟工具目录恰一次: {system}"
        );
        assert!(
            system.contains("FixtureDeferredTool"),
            "延迟工具条目必须进入请求面: {system}"
        );
        // H2：父身份（= 父能力声明载体）不得进入子请求面。
        assert!(
            !system.contains("BASE_FROZEN_SYSTEM_SENTINEL"),
            "父冻结系统不得作为子身份/子声明: {system}"
        );
    }

    /// H2：模型面工具目录来自子链真实装配——延迟入口在、被检索工具不直接暴露、
    /// 父能力工具（Agent / AskUserQuestion / Workflow）不存在。
    fn assert_child_tool_surface(request: &ModelRequest) {
        let names: Vec<&str> = request
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        for expected in ["ToolSearch", "ToolInvoke"] {
            assert!(
                names.contains(&expected),
                "延迟工具发现/执行入口必须在模型面工具目录: {names:?}"
            );
        }
        for forbidden in [
            "FixtureDeferredTool",
            "Agent",
            "AskUserQuestion",
            "Workflow",
        ] {
            assert!(
                !names.contains(&forbidden),
                "子链不得声明能力 {forbidden}: {names:?}"
            );
        }
    }

    /// 定义型前台子链：项目指令 / 技能摘要 / 延迟工具目录与子身份各恰一次。
    #[tokio::test]
    #[serial]
    async fn real_child_chain_first_request_carries_instructions_skills_deferred_and_identity_once()
    {
        let captured = run_captured_child(&[], ChildOptions::DEFINED).await;
        assert_base_system_first(&captured[0]);
        assert_single_contributions(&captured[0]);
        assert_child_tool_surface(&captured[0]);
    }

    /// fork 前台：父消息作为 ancestor 进入对话体，身份与贡献仍恰一次。
    #[tokio::test]
    #[serial]
    async fn fork_child_chain_request_keeps_parent_ancestors_and_single_identity() {
        let captured = run_captured_child(&[], ChildOptions::FORK).await;
        assert_base_system_first(&captured[0]);
        assert_single_contributions(&captured[0]);
        let conversation = captured[0]
            .messages
            .iter()
            .filter(|message| !matches!(message, ModelMessage::System { .. }))
            .map(|message| message.text_content().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            conversation.contains(PARENT_ANCHOR),
            "fork 子请求必须携带父上下文: {conversation}"
        );
        assert_eq!(
            conversation.matches(IDENTITY).count(),
            0,
            "身份不得再写入对话体: {conversation}"
        );
    }

    /// 关闭位生效：AgentsMd / Skills / ToolSearch 关闭后对应贡献缺席，身份仍在。
    #[tokio::test]
    #[serial]
    async fn disabled_child_capabilities_do_not_reach_the_first_request() {
        let captured = run_captured_child(
            &["AgentsMdMiddleware", "SkillsMiddleware", "ToolSearch"],
            ChildOptions::DEFINED,
        )
        .await;
        let system = crate::host::executor_flow_tests::system_text(&captured[0]);
        assert_eq!(
            system.matches(IDENTITY).count(),
            1,
            "身份不因贡献关闭位消失: {system}"
        );
        assert!(
            !system.contains("FROZEN_CLAUDE_SENTINEL"),
            "关闭 AgentsMd 后项目指令不得出现: {system}"
        );
        assert!(
            !system.contains("FROZEN_SKILLS_SENTINEL"),
            "关闭 Skills 后技能摘要不得出现: {system}"
        );
        assert!(
            !system.contains("## Deferred Tools"),
            "关闭 ToolSearch 后延迟工具目录不得出现: {system}"
        );
        let names: Vec<&str> = captured[0]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert!(
            !names.contains(&"ToolSearch") && !names.contains(&"ToolInvoke"),
            "关闭 ToolSearch 后延迟入口不得出现在工具目录: {names:?}"
        );
        assert!(
            !names.contains(&"Agent"),
            "子链不得声明 Agent 能力: {names:?}"
        );
    }

    /// 子模型来源：夹具模型直接进生产 bridge（恢复路径移除后 bridge 只经
    /// `Model::stream` 发请求，捕获面与断言不变）。
    fn child_llm(model: &Arc<CapturePromptModel>) -> SubagentLlmSource {
        SubagentLlmSource::model(Arc::clone(model) as Arc<dyn Model>, "capture-model")
    }

    /// 真实 durable 宿主夹具（spawn + resume 共用；与既有动态夹具同源步骤）。
    struct ResumeFixture {
        ctx: SessionContext,
        parent: Arc<peri_agent::session::Session>,
        manager: SessionManager,
        _resources: tempfile::TempDir,
        _tmp: tempfile::TempDir,
        _workspace: tempfile::TempDir,
    }

    async fn resume_fixture() -> ResumeFixture {
        let tmp = tempfile::tempdir().unwrap();
        let (mut ctx, manager) =
            crate::host::executor_flow_tests::make_session_context_with_manager(
                "child-chain-resume",
                &tmp,
            )
            .await;
        let sentinel = chain_frozen(&[]);
        let workspace = tempfile::tempdir().unwrap();
        let _resources =
            dynamic_tests::bind_child_fixture_resources(&mut ctx, workspace.path(), &sentinel)
                .await;
        // 夹具前置（与生产 ACP 宿主同值）：stage 装配注入 thread_persistence
        // （会话 thread 身份 + 子会话资源门面），主会话的 SubagentHost 由此携带
        // 自身 thread 身份，供 bound child resume 的 owning-parent 判据使用。
        // 测试夹具的 `make_stage_request` 默认空持久化，这里补上合法前置。
        let mut request =
            crate::host::executor_flow_tests::make_stage_request(sentinel.clone(), None);
        request.thread_persistence.parent_thread_id = Some(ctx.session_id.clone());
        request.thread_persistence.session_resources = ctx.session_resources.clone();
        let (out, _) = crate::host::executor_flow_tests::make_stage_build(&ctx)(request).unwrap();
        ResumeFixture {
            ctx,
            parent: out.session,
            manager,
            _resources,
            _tmp: tmp,
            _workspace: workspace,
        }
    }

    /// live resume：恢复路径经同一 bridge 装配点，请求面契约与 spawn 一致，
    /// 且子会话既有历史与本次追加指令都在对话体中。
    #[tokio::test]
    #[serial]
    async fn live_resume_child_request_keeps_single_identity_and_contributions() {
        let fixture = resume_fixture().await;
        let ctx = &fixture.ctx;
        let spawn_requests = Arc::new(Mutex::new(Vec::new()));
        let spawn_model = Arc::new(CapturePromptModel {
            requests: Arc::clone(&spawn_requests),
        });
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel();
        let spawn_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
        let spawned = SessionFactory::spawn_subagent(
            Some(&fixture.parent),
            SubagentSpawnConfig {
                agent_name: "resumable-child".into(),
                prompt: "first turn".into(),
                parent_messages: vec![],
                cancel_policy: SubagentCancelPolicy::Independent,
                max_iterations: 1,
                fork_directive_kind: None,
                skill_names: vec![],
                llm: child_llm(&spawn_model),
                chain_assembler: child_chain_assembler(&fixture.manager, &ctx.session_id),
                tools: vec![Arc::new(FixtureTool("FixtureDeferredTool")) as Arc<dyn BaseTool>],
                tool_filter: Arc::new(|_| true),
                system_prompt: Some(IDENTITY.into()),
                tool_invocation_resolver: Some(child_tool_invocation_resolver()),
                compact_config: None,
                context_budget: None,
                compact_llm: None,
                session_resources: ctx.session_resources.clone(),
                event_handler: None,
                bg_event_sender: Some(bg_tx),
                task_manager: Some(Arc::clone(&spawn_manager)),
                on_bg_complete: None,
                langfuse_bridge: None,
                on_subagent_start: None,
                on_subagent_stop: None,
                register_runtime: None,
                deregister_runtime: None,
                parent_agent_id: None,
                parent_tool_call_id: None,
                cancel_token: None,
                cwd: None,
                parent_thread_id: Some(ctx.session_id.clone()),
                frozen_claude_md: None,
                frozen_claude_local_md: None,
                frozen_skill_summary: None,
                frozen_date: None,
            },
        )
        .await
        .expect("真实子链 spawn 必须成功");
        wait_child_idle(&spawn_manager).await;
        assert_eq!(spawn_requests.lock().unwrap().len(), 1);
        let snapshot = ctx
            .session_resources
            .as_ref()
            .unwrap()
            .load_active_snapshot(&spawned.child_thread_id)
            .await
            .unwrap();
        let persisted_identity = snapshot.payloads[0].as_message().unwrap();
        assert_eq!(
            persisted_identity.child_skill_ceiling(),
            Some(peri_acp_types::skills::SkillToolAccess::Full)
        );
        // 夹具前置：父宿主必须携带**自己的** thread 身份（resume 的 owning parent 判据）。
        assert!(
            fixture.parent.store().thread_id.is_some()
                || fixture
                    .parent
                    .subagent_host()
                    .and_then(|host| host.parent_thread_id.clone())
                    .is_some(),
            "fixture parent must carry a thread identity: store={:?} host_present={:?} host_parent={:?} ctx_thread={:?}",
            fixture.parent.store().thread_id,
            fixture.parent.subagent_host().is_some(),
            fixture
                .parent
                .subagent_host()
                .and_then(|host| host.parent_thread_id.clone()),
            fixture.ctx.thread_id
        );

        let resume_requests = Arc::new(Mutex::new(Vec::new()));
        let resume_model = Arc::new(CapturePromptModel {
            requests: Arc::clone(&resume_requests),
        });
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel();
        let resume_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
        let resumed = SessionFactory::resume_subagent(
            Some(&fixture.parent),
            SubagentResumeConfig {
                thread_id: spawned.child_thread_id.clone(),
                prompt: Some("continue".into()),
                agent_name: None,
                max_iterations: 1,
                llm: child_llm(&resume_model),
                chain_assembler: child_chain_assembler(&fixture.manager, &ctx.session_id),
                tools: vec![Arc::new(FixtureTool("FixtureDeferredTool")) as Arc<dyn BaseTool>],
                tool_filter: Arc::new(|_| true),
                tool_invocation_resolver: Some(child_tool_invocation_resolver()),
                compact_config: None,
                context_budget: None,
                compact_llm: None,
                session_resources: ctx.session_resources.clone().expect("fixture resources"),
                event_handler: None,
                bg_event_sender: Some(bg_tx),
                task_manager: Some(Arc::clone(&resume_manager)),
                on_bg_complete: None,
                langfuse_bridge: None,
                on_subagent_start: None,
                on_subagent_stop: None,
                register_runtime: None,
                deregister_runtime: None,
                parent_agent_id: None,
                parent_tool_call_id: None,
                cancel_token: None,
                cwd: None,
                frozen_claude_md: None,
                frozen_claude_local_md: None,
                frozen_skill_summary: None,
                frozen_date: None,
            },
        )
        .await
        .expect("resume 必须成功（同一 durable 子会话）");
        wait_child_idle(&resume_manager).await;
        assert_eq!(
            resumed.child_thread_id, spawned.child_thread_id,
            "resume 不得换子线程"
        );
        let captured = resume_requests.lock().unwrap().clone();
        assert_eq!(captured.len(), 1, "resume 首轮恰一个模型请求");
        assert_single_contributions(&captured[0]);
        let conversation = captured[0]
            .messages
            .iter()
            .filter(|message| !matches!(message, ModelMessage::System { .. }))
            .map(|message| message.text_content().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            conversation.contains("first turn"),
            "resume 请求必须携带子会话历史: {conversation}"
        );
        assert!(
            conversation.contains("continue"),
            "resume 请求必须携带本次追加指令: {conversation}"
        );
    }

    fn frozen_with_marker(
        claude_md: &str,
        skill_summary: &str,
        local_md: Option<&str>,
        date: &str,
        section: &str,
        platform: &str,
    ) -> FrozenSessionData {
        use peri_acp_types::meta_harness::MetaHarnessState;
        use peri_agent::session::FrozenContext;

        FrozenSessionData::from_frozen_parts(
            FrozenContext::builder()
                .system_prompt("BASE_PROMPT_FOR_PROJECTION")
                .claude_md(claude_md)
                .skill_summary(skill_summary)
                .date(date)
                .language(Some("zh-CN"))
                .meta_harness(MetaHarnessState {
                    enabled_sections: ["07_runtime".to_owned()].into(),
                    section_overrides: [("07_runtime".to_owned(), Arc::from(section))].into(),
                    ..Default::default()
                })
                .runtime_env(Some(peri_acp_types::frozen::FrozenRuntimeEnv {
                    platform: platform.into(),
                    os_version: platform.into(),
                    is_git_repo: false,
                }))
                .build(),
            local_md.map(Arc::from),
        )
    }

    /// [回归测试] P1：父会话 Full Compact 刷新后恢复既有 child，child 仍使用自身
    /// 已保存旧快照（运行态与冷恢复解码一致），不取父会话当前新快照。
    #[tokio::test]
    #[serial]
    async fn resume_existing_child_keeps_own_saved_snapshot_after_parent_refresh() {
        use peri_acp_types::session_resources::{FrozenSnapshotBytes, FrozenState};
        use peri_agent::session::exec::executor::LiveFrozenSnapshot;

        let tmp = tempfile::tempdir().unwrap();
        let (mut ctx, manager) =
            crate::host::executor_flow_tests::make_session_context_with_manager(
                "child-resume-frozen-parent",
                &tmp,
            )
            .await;
        let old = frozen_with_marker(
            "OLD_CLAUDE_SNAPSHOT",
            "OLD_SKILLS_SNAPSHOT",
            Some("OLD_LOCAL_SNAPSHOT"),
            "1999-12-30",
            "OLD_SECTION_BODY",
            "old-platform",
        );
        let workspace = tempfile::tempdir().unwrap();
        let _resources =
            dynamic_tests::bind_child_fixture_resources(&mut ctx, workspace.path(), &old).await;
        let mut request = crate::host::executor_flow_tests::make_stage_request(old.clone(), None);
        request.thread_persistence.parent_thread_id = Some(ctx.session_id.clone());
        request.thread_persistence.session_resources = ctx.session_resources.clone();
        let (out, _) = crate::host::executor_flow_tests::make_stage_build(&ctx)(request).unwrap();
        let parent = out.session;
        let resources = ctx.session_resources.clone().expect("fixture resources");
        let parent_thread = peri_acp_types::thread::ThreadId::from(ctx.session_id.clone());

        let spawn_requests = Arc::new(Mutex::new(Vec::new()));
        let spawn_model = Arc::new(CapturePromptModel {
            requests: Arc::clone(&spawn_requests),
        });
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel();
        let spawn_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
        let spawned = SessionFactory::spawn_subagent(
            Some(&parent),
            SubagentSpawnConfig {
                agent_name: "resume-frozen-child".into(),
                prompt: "first turn".into(),
                parent_messages: vec![],
                cancel_policy: SubagentCancelPolicy::Independent,
                max_iterations: 1,
                fork_directive_kind: None,
                skill_names: vec![],
                llm: child_llm(&spawn_model),
                chain_assembler: child_chain_assembler(&manager, &ctx.session_id),
                tools: vec![Arc::new(FixtureTool("FixtureDeferredTool")) as Arc<dyn BaseTool>],
                tool_filter: Arc::new(|_| true),
                system_prompt: Some(IDENTITY.into()),
                tool_invocation_resolver: Some(child_tool_invocation_resolver()),
                compact_config: None,
                context_budget: None,
                compact_llm: None,
                session_resources: ctx.session_resources.clone(),
                event_handler: None,
                bg_event_sender: Some(bg_tx),
                task_manager: Some(Arc::clone(&spawn_manager)),
                on_bg_complete: None,
                langfuse_bridge: None,
                on_subagent_start: None,
                on_subagent_stop: None,
                register_runtime: None,
                deregister_runtime: None,
                parent_agent_id: None,
                parent_tool_call_id: None,
                cancel_token: None,
                cwd: None,
                parent_thread_id: Some(ctx.session_id.clone()),
                frozen_claude_md: None,
                frozen_claude_local_md: None,
                frozen_skill_summary: None,
                frozen_date: None,
            },
        )
        .await
        .expect("spawn child");
        wait_child_idle(&spawn_manager).await;
        let child_thread = peri_acp_types::thread::ThreadId::from(spawned.child_thread_id.clone());

        let old_parent_bytes = match resources.load_frozen_state(&parent_thread).await.unwrap() {
            FrozenState::Present(bytes) => bytes,
            other => panic!("missing old parent snapshot: {other:?}"),
        };
        let old_child_bytes = match resources.load_frozen_state(&child_thread).await.unwrap() {
            FrozenState::Present(bytes) => bytes,
            other => panic!("missing old child snapshot: {other:?}"),
        };

        let new = frozen_with_marker(
            "NEW_CLAUDE_SNAPSHOT",
            "NEW_SKILLS_SNAPSHOT",
            Some("NEW_LOCAL_SNAPSHOT"),
            "2026-12-27",
            "NEW_SECTION_BODY",
            "new-platform",
        );
        let new_bytes = FrozenSnapshotBytes::new(
            crate::session::frozen_snapshot::encode_frozen_snapshot(&new).unwrap(),
        );
        resources
            .replace_frozen_if_equal(&parent_thread, &old_parent_bytes, &new_bytes)
            .await
            .unwrap();
        let live = LiveFrozenSnapshot::default();
        live.set(new);
        parent.bind_live_frozen(live);
        assert_eq!(
            parent.effective_frozen().claude_md.as_ref(),
            "NEW_CLAUDE_SNAPSHOT"
        );

        let resume_requests = Arc::new(Mutex::new(Vec::new()));
        let resume_model = Arc::new(CapturePromptModel {
            requests: Arc::clone(&resume_requests),
        });
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel();
        let resume_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
        let resumed = SessionFactory::resume_subagent(
            Some(&parent),
            SubagentResumeConfig {
                thread_id: spawned.child_thread_id.clone(),
                prompt: Some("continue".into()),
                agent_name: None,
                max_iterations: 1,
                llm: child_llm(&resume_model),
                chain_assembler: child_chain_assembler(&manager, &ctx.session_id),
                tools: vec![Arc::new(FixtureTool("FixtureDeferredTool")) as Arc<dyn BaseTool>],
                tool_filter: Arc::new(|_| true),
                tool_invocation_resolver: Some(child_tool_invocation_resolver()),
                compact_config: None,
                context_budget: None,
                compact_llm: None,
                session_resources: resources.clone(),
                event_handler: None,
                bg_event_sender: Some(bg_tx),
                task_manager: Some(Arc::clone(&resume_manager)),
                on_bg_complete: None,
                langfuse_bridge: None,
                on_subagent_start: None,
                on_subagent_stop: None,
                register_runtime: None,
                deregister_runtime: None,
                parent_agent_id: None,
                parent_tool_call_id: None,
                cancel_token: None,
                cwd: None,
                frozen_claude_md: None,
                frozen_claude_local_md: None,
                frozen_skill_summary: None,
                frozen_date: None,
            },
        )
        .await
        .expect("resume existing child");
        wait_child_idle(&resume_manager).await;

        let child_frozen = resumed.session.effective_frozen_snapshot();
        assert_eq!(child_frozen.claude_md(), Some("OLD_CLAUDE_SNAPSHOT"));
        assert_eq!(child_frozen.claude_local_md(), Some("OLD_LOCAL_SNAPSHOT"));
        assert_eq!(child_frozen.skill_summary(), Some("OLD_SKILLS_SNAPSHOT"));
        assert_eq!(child_frozen.date(), "1999-12-30");
        assert_eq!(child_frozen.language(), Some("zh-CN"));
        assert_eq!(
            child_frozen.runtime_env().map(|env| env.platform.as_str()),
            Some("old-platform")
        );
        assert_eq!(
            child_frozen
                .meta_harness()
                .section_overrides
                .get("07_runtime")
                .map(AsRef::as_ref),
            Some("OLD_SECTION_BODY")
        );

        let child_persisted = match resources.load_frozen_state(&child_thread).await.unwrap() {
            FrozenState::Present(bytes) => bytes,
            other => panic!("missing old child snapshot: {other:?}"),
        };
        assert_eq!(child_persisted.as_str(), old_child_bytes.as_str());
        let cold =
            crate::session::frozen_snapshot::decode_frozen_snapshot(child_persisted.as_str())
                .unwrap();
        assert_eq!(cold.claude_md(), Some("OLD_CLAUDE_SNAPSHOT"));
        assert_eq!(cold.claude_local_md(), Some("OLD_LOCAL_SNAPSHOT"));
        assert_eq!(cold.skill_summary(), Some("OLD_SKILLS_SNAPSHOT"));
        assert_eq!(cold.date(), "1999-12-30");
        assert_eq!(
            cold.meta_harness()
                .section_overrides
                .get("07_runtime")
                .map(AsRef::as_ref),
            Some("OLD_SECTION_BODY")
        );

        let captured = resume_requests.lock().unwrap();
        assert_eq!(captured.len(), 1, "resume 首轮恰一个模型请求");
        let system = system_plane_text(&captured[0]);
        assert!(system.contains("OLD_CLAUDE_SNAPSHOT"), "{system}");
        assert!(!system.contains("NEW_CLAUDE_SNAPSHOT"), "{system}");
    }
}
