//! 子 Agent 恢复保留自身已保存的冻结快照（父会话 Full Compact 刷新后仍用旧快照）。

use crate::host::executor_flow_tests::dynamic_tests;
#[cfg(not(windows))]
use crate::host::executor_flow_tests::CapturePromptModel;
use crate::session::executor::FrozenSessionData;
use crate::session::executor::SessionContext;
use crate::session::SessionManager;
use async_trait::async_trait;
#[cfg(not(windows))]
use peri_model::Model;
use serial_test::serial;
use std::sync::Arc;
use std::sync::Mutex;

#[cfg(not(windows))]
mod captured {
    use super::*;
    use peri_acp_types::tasks::TaskManager as _;
    use peri_agent::session::subagent::{
        SessionFactory, SubagentCancelPolicy, SubagentChainAssembler, SubagentLlmSource,
        SubagentResumeConfig, SubagentSpawnConfig,
    };
    use peri_agent::tools::BaseTool;
    use peri_model::{ModelMessage, ModelRequest};
    use serde_json::{json, Value};

    const IDENTITY: &str = "CHILD_PROJECTED_IDENTITY_SENTINEL";

    fn child_chain_assembler(
        manager: &SessionManager,
        session_id: &str,
    ) -> Arc<dyn SubagentChainAssembler> {
        Arc::new(
            peri_middlewares::subagent::SubagentChainAssemblerImpl::with_registry(
                manager.mcp_skill_registry_for(session_id),
            ),
        )
    }

    fn child_tool_invocation_resolver() -> Arc<dyn peri_agent::tools::ToolInvocationResolver> {
        Arc::new(peri_middlewares::ExecuteExtraToolResolver::default())
    }

    fn child_llm(model: &Arc<CapturePromptModel>) -> SubagentLlmSource {
        SubagentLlmSource::model(Arc::clone(model) as Arc<dyn Model>, "capture-model")
    }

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
            "fixture tool for resumed child frozen snapshot"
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

    async fn wait_child_idle(manager: &peri_agent::agent::async_tasks::TaskManager) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !manager.is_execution_idle() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(manager.is_execution_idle(), "后台子执行必须结束");
    }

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

    struct ResumeFixture {
        ctx: SessionContext,
        parent: Arc<peri_agent::session::Session>,
        manager: SessionManager,
        _resources: tempfile::TempDir,
        _tmp: tempfile::TempDir,
        _workspace: tempfile::TempDir,
    }

    async fn resume_fixture(frozen: FrozenSessionData) -> ResumeFixture {
        let tmp = tempfile::tempdir().unwrap();
        let (mut ctx, manager) =
            crate::host::executor_flow_tests::make_session_context_with_manager(
                "child-resume-frozen",
                &tmp,
            )
            .await;
        let workspace = tempfile::tempdir().unwrap();
        let _resources =
            dynamic_tests::bind_child_fixture_resources(&mut ctx, workspace.path(), &frozen).await;
        let mut request = crate::host::executor_flow_tests::make_stage_request(frozen, None);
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

    fn old_frozen() -> FrozenSessionData {
        use peri_acp_types::beta_flags::{BetaFlagOrigin, BetaFlagValue, BetaFlags};
        use peri_acp_types::frozen::FrozenRuntimeEnv;
        use peri_agent::session::FrozenContext;

        FrozenSessionData::from_frozen_parts(
            FrozenContext::builder()
                .system_prompt("BASE_FROZEN_SYSTEM_SENTINEL")
                .claude_md("OLD_CLAUDE_FOR_RESUME")
                .skill_summary("OLD_SKILLS_FOR_RESUME")
                .date("1999-12-30")
                .language(Some("zh-CN"))
                .environment_prompt("OLD_ENV_FOR_RESUME")
                .external_instructions("OLD_EXTERNAL_FOR_RESUME")
                .beta_flags(BetaFlags::from_values([(
                    "async-compact-v1".to_string(),
                    BetaFlagValue {
                        enabled: false,
                        origin: BetaFlagOrigin::Workspace,
                    },
                )]))
                .runtime_env(Some(FrozenRuntimeEnv {
                    platform: "old-platform".into(),
                    os_version: "old-os".into(),
                    is_git_repo: true,
                }))
                .build(),
            Some(Arc::from("OLD_LOCAL_FOR_RESUME")),
        )
    }

    fn refreshed_frozen(old: &FrozenSessionData) -> FrozenSessionData {
        use peri_acp_types::beta_flags::{BetaFlagOrigin, BetaFlagValue, BetaFlags};
        use peri_acp_types::builtin_mcp::BuiltinAssemblyMode;
        use peri_acp_types::frozen::FrozenRuntimeEnv;

        let mut context = old.v2_frozen().clone();
        context.system_prompt = Arc::from("NEW_BASE_FOR_RESUME");
        context.claude_md = Arc::from("NEW_CLAUDE_FOR_RESUME");
        context.skill_summary = Arc::from("NEW_SKILLS_FOR_RESUME");
        context.date = Arc::from("2026-12-27");
        context.environment_prompt = Some(Arc::from("NEW_ENV_FOR_RESUME"));
        context.external_instructions = Some(Arc::from("NEW_EXTERNAL_FOR_RESUME"));
        context.language = Some(Arc::from("en-US"));
        context.runtime_env = Some(FrozenRuntimeEnv {
            platform: "new-platform".into(),
            os_version: "new-os".into(),
            is_git_repo: false,
        });
        context.beta_flags = BetaFlags::from_values([(
            "async-compact-v1".to_string(),
            BetaFlagValue {
                enabled: true,
                origin: BetaFlagOrigin::Global,
            },
        )]);
        context.builtin_assembly_mode = BuiltinAssemblyMode::LegacyInstances;
        context.meta_harness.disabled_middlewares.extend([
            "AgentsMdMiddleware".to_string(),
            "SkillsMiddleware".to_string(),
        ]);
        FrozenSessionData::from_frozen_parts(context, Some(Arc::from("NEW_LOCAL_FOR_RESUME")))
    }

    /// [回归测试] 父会话 Full compact 刷新并持久化新快照后，恢复已有 child 仍使用
    /// 该 child 自己已保存的旧快照：运行态冻结字段与下一次请求来源不变，持久字节
    /// 不变；刷新后新建 child 仍继承父最新快照。
    #[tokio::test]
    #[serial]
    async fn resumed_child_keeps_saved_snapshot_after_parent_full_refresh() {
        use peri_acp_types::session_resources::{FrozenSnapshotBytes, FrozenState};
        use peri_acp_types::thread::ThreadId;
        use peri_agent::session::exec::executor::LiveFrozenSnapshot;

        let old = old_frozen();
        let old_bytes = crate::session::frozen_snapshot::encode_frozen_snapshot(&old).unwrap();
        let next = refreshed_frozen(&old);
        let new_bytes = crate::session::frozen_snapshot::encode_frozen_snapshot(&next).unwrap();

        let fixture = resume_fixture(old.clone()).await;
        let ctx = &fixture.ctx;
        let resources = ctx.session_resources.clone().expect("fixture resources");
        let parent_thread = ThreadId::from(ctx.session_id.clone());
        let parent_before = match resources.load_frozen_state(&parent_thread).await.unwrap() {
            FrozenState::Present(raw) => raw,
            other => panic!("parent snapshot must be present: {other:?}"),
        };
        assert_eq!(parent_before.as_str(), old_bytes);
        assert!(
            fixture
                .parent
                .subagent_host()
                .and_then(|host| host.frozen_snapshot_decoder.clone())
                .is_some(),
            "ACP stage build must inject frozen snapshot decoder into SubagentHost"
        );

        // Old child spawned before the parent refresh keeps the old snapshot bytes.
        let spawn_requests = Arc::new(Mutex::new(Vec::new()));
        let spawn_model = Arc::new(CapturePromptModel {
            requests: Arc::clone(&spawn_requests),
        });
        let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel();
        let spawn_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
        let spawned = SessionFactory::spawn_subagent(
            Some(&fixture.parent),
            SubagentSpawnConfig {
                agent_name: "old-child".into(),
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
        .expect("old child spawn must succeed");
        wait_child_idle(&spawn_manager).await;
        assert_eq!(spawn_requests.lock().unwrap().len(), 1);
        let old_child_thread = ThreadId::from(spawned.child_thread_id.clone());
        let old_child_before = match resources
            .load_frozen_state(&old_child_thread)
            .await
            .unwrap()
        {
            FrozenState::Present(raw) => raw,
            other => panic!("old child snapshot must be present: {other:?}"),
        };
        assert_eq!(old_child_before.as_str(), old_bytes);

        // Parent Full compact refresh: CAS persisted new snapshot + hot live snapshot.
        let expected_bytes = FrozenSnapshotBytes::new(old_bytes.clone());
        let next_bytes = FrozenSnapshotBytes::new(new_bytes.clone());
        resources
            .replace_frozen_if_equal(&parent_thread, &expected_bytes, &next_bytes)
            .await
            .expect("parent CAS refresh must succeed");
        let live = LiveFrozenSnapshot::default();
        live.set(next);
        fixture.parent.bind_live_frozen(live);
        assert_eq!(
            fixture.parent.effective_frozen().claude_md.as_ref(),
            "NEW_CLAUDE_FOR_RESUME"
        );
        let parent_after = match resources.load_frozen_state(&parent_thread).await.unwrap() {
            FrozenState::Present(raw) => raw,
            other => panic!("parent snapshot must be present: {other:?}"),
        };
        assert_eq!(parent_after.as_str(), new_bytes);

        // Resume existing child: must read the child's own saved snapshot, not parent's new one.
        let resume_requests = Arc::new(Mutex::new(Vec::new()));
        let resume_model = Arc::new(CapturePromptModel {
            requests: Arc::clone(&resume_requests),
        });
        let (resume_bg_tx, _resume_bg_rx) = tokio::sync::mpsc::unbounded_channel();
        let resume_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
        let resumed = SessionFactory::resume_subagent(
            Some(&fixture.parent),
            SubagentResumeConfig {
                thread_id: spawned.child_thread_id.clone(),
                prompt: Some("continue after parent refresh".into()),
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
                bg_event_sender: Some(resume_bg_tx),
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
        .expect("old child resume must succeed");
        wait_child_idle(&resume_manager).await;
        assert_eq!(
            resumed.child_thread_id, spawned.child_thread_id,
            "resume keeps the durable child thread"
        );
        assert_eq!(
            &*resumed.session.store().frozen.system_prompt,
            IDENTITY,
            "resume keeps the projected child identity"
        );
        let resumed_frozen = resumed.session.effective_frozen();
        assert_eq!(&*resumed_frozen.claude_md, "OLD_CLAUDE_FOR_RESUME");
        assert_eq!(&*resumed_frozen.skill_summary, "OLD_SKILLS_FOR_RESUME");
        assert_eq!(&*resumed_frozen.date, "1999-12-30");
        assert_eq!(
            resumed_frozen.environment_prompt.as_deref(),
            Some("OLD_ENV_FOR_RESUME")
        );
        assert_eq!(
            resumed_frozen.external_instructions.as_deref(),
            Some("OLD_EXTERNAL_FOR_RESUME")
        );
        assert_eq!(resumed_frozen.language.as_deref(), Some("zh-CN"));
        assert_eq!(&resumed_frozen.meta_harness, old.meta_harness());
        assert_eq!(resumed_frozen.beta_flags, old.v2_frozen().beta_flags);
        assert_eq!(
            resumed_frozen.builtin_assembly_mode,
            old.v2_frozen().builtin_assembly_mode
        );
        assert_eq!(resumed_frozen.runtime_env, old.v2_frozen().runtime_env);
        let resumed_local = resumed.session.effective_local_md().flatten();
        assert_eq!(resumed_local.as_deref(), Some("OLD_LOCAL_FOR_RESUME"));
        let old_child_after = match resources
            .load_frozen_state(&old_child_thread)
            .await
            .unwrap()
        {
            FrozenState::Present(raw) => raw,
            other => panic!("old child snapshot must stay present: {other:?}"),
        };
        assert_eq!(
            old_child_after.as_str(),
            old_bytes,
            "resuming a child must not rewrite its persisted frozen bytes"
        );
        let captured = resume_requests.lock().unwrap().clone();
        assert_eq!(captured.len(), 1, "resume first turn has one model request");
        let system = system_plane_text(&captured[0]);
        for expected in [
            IDENTITY,
            "OLD_CLAUDE_FOR_RESUME",
            "OLD_LOCAL_FOR_RESUME",
            "OLD_SKILLS_FOR_RESUME",
            "OLD_ENV_FOR_RESUME",
            "OLD_EXTERNAL_FOR_RESUME",
        ] {
            assert!(
                system.contains(expected),
                "resumed request must use the child's saved snapshot ({expected}): {system}"
            );
        }
        for unexpected in [
            "NEW_BASE_FOR_RESUME",
            "NEW_CLAUDE_FOR_RESUME",
            "NEW_LOCAL_FOR_RESUME",
            "NEW_SKILLS_FOR_RESUME",
            "NEW_ENV_FOR_RESUME",
            "NEW_EXTERNAL_FOR_RESUME",
        ] {
            assert!(
                !system.contains(unexpected),
                "resumed request must not use the parent's refreshed snapshot ({unexpected}): {system}"
            );
        }

        // New child after the refresh still inherits parent's latest persisted snapshot.
        let new_spawn_requests = Arc::new(Mutex::new(Vec::new()));
        let new_spawn_model = Arc::new(CapturePromptModel {
            requests: Arc::clone(&new_spawn_requests),
        });
        let (new_bg_tx, _new_bg_rx) = tokio::sync::mpsc::unbounded_channel();
        let new_spawn_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
        let new_child = SessionFactory::spawn_subagent(
            Some(&fixture.parent),
            SubagentSpawnConfig {
                agent_name: "new-child".into(),
                prompt: "finish".into(),
                parent_messages: vec![],
                cancel_policy: SubagentCancelPolicy::Independent,
                max_iterations: 1,
                fork_directive_kind: None,
                skill_names: vec![],
                llm: child_llm(&new_spawn_model),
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
                bg_event_sender: Some(new_bg_tx),
                task_manager: Some(Arc::clone(&new_spawn_manager)),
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
        .expect("new child spawn must succeed");
        wait_child_idle(&new_spawn_manager).await;
        assert_eq!(
            &*new_child.session.store().frozen.claude_md,
            "NEW_CLAUDE_FOR_RESUME"
        );
        assert_eq!(
            &*new_child.session.store().frozen.skill_summary,
            "NEW_SKILLS_FOR_RESUME"
        );
        let new_local = new_child.session.effective_local_md().flatten();
        assert_eq!(new_local.as_deref(), Some("NEW_LOCAL_FOR_RESUME"));
        let new_child_thread = ThreadId::from(new_child.child_thread_id.clone());
        let new_child_bytes = match resources
            .load_frozen_state(&new_child_thread)
            .await
            .unwrap()
        {
            FrozenState::Present(raw) => raw,
            other => panic!("new child snapshot must be present: {other:?}"),
        };
        assert_eq!(new_child_bytes.as_str(), new_bytes);
    }
}
