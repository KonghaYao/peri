use async_trait::async_trait;
use peri_agent::tools::BaseTool;
use serde_json::json;

use crate::host::executor_flow_tests::execution_fixture;
#[cfg(not(windows))]
use crate::host::executor_flow_tests::CapturePromptModel;
use crate::host::executor_flow_tests::HomeGuard;
use crate::session::executor::FrozenSessionData;
use crate::session::executor::SessionContext;
use peri_acp_types::messages::BaseMessage;
#[cfg(not(windows))]
use peri_model::Model;
use serial_test::serial;
use std::sync::Arc;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken as AgentCancellationToken;

/// 夹具 deferred 工具：只用于让首个 Reason 的动态贡献包含 "## Deferred Tools"。
///
/// 生产环境的 deferred 目录来自 MCP 等工具；本用例验证的是装配顺序，不应
/// 依赖某个具体业务工具是否可见。
struct FixtureDeferredTool;

#[async_trait]
impl BaseTool for FixtureDeferredTool {
    fn name(&self) -> &str {
        "FixtureDeferredTool"
    }

    fn description(&self) -> &str {
        "Fixture-only deferred tool used to assert dynamic prompt contributions."
    }

    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object", "properties": {}})
    }

    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok(String::new())
    }
}

/// [回归测试] production 首个 Reason 必须看到同一 middleware chain 在
/// before_agent 后生成的 ToolSearch dynamic prompt contribution。
#[cfg(not(windows))]
#[tokio::test]
async fn test_production_first_reason_sees_after_before_agent_dynamic_contributions() {
    use peri_acp_types::session::{MessageKind, MessageSource, QueuedMessage};
    use peri_agent::agent::stages;
    use peri_agent::agent::stages::LoopResult;

    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(CapturePromptModel {
        requests: Arc::clone(&requests),
    }) as Arc<dyn Model>;
    let mut ctx =
        crate::host::executor_flow_tests::make_session_context("dynamic-first-reason").await;
    // Q01 将 AgentResult 移出模型可见目录后，夹具必须自带一个 deferred 工具，
    // 否则 "## Deferred Tools" 段因目录为空而缺席，本用例就失去断言对象。
    ctx.shared_tools.write().insert(
        "FixtureDeferredTool".to_string(),
        Arc::new(FixtureDeferredTool),
    );
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model)));
    let frozen = crate::host::executor_flow_tests::frozen_with_dynamic_prompt_policy(
        "DYNAMIC_BASE_SENTINEL",
        &[],
    );
    let mut context = frozen.v2_frozen().clone();
    context.environment_prompt = Some(Arc::from("Working directory: /main-frozen-env"));
    let frozen = FrozenSessionData::from_frozen_parts(context, None);
    let (out, _) = crate::host::executor_flow_tests::make_stage_build(&ctx)(
        crate::host::executor_flow_tests::make_stage_request(frozen, None),
    )
    .unwrap();
    let parent = Arc::clone(&out.session);
    out.context
        .session
        .queue
        .push_async(QueuedMessage::new(
            MessageKind::Prompt,
            MessageSource::UserInput,
            BaseMessage::human("finish"),
        ))
        .await;

    let loop_result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stages::run_react_loop(out.context, 1),
    )
    .await
    .expect("真实 loop 不得挂起");

    assert!(matches!(loop_result, LoopResult::Completed));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let system = crate::host::executor_flow_tests::system_text(&requests[0]);
    assert!(system.ends_with(
        "<env>\nWorking directory: /main-frozen-env\nSession ID: dynamic-first-reason\n</env>"
    ));
    let tool_search_offset = system
        .find("## Deferred Tools")
        .expect("首个 Reason 缺少 ToolSearch contribution");
    assert_eq!(system.matches("DYNAMIC_BASE_SENTINEL").count(), 1);
    assert_eq!(system.matches("## Deferred Tools").count(), 1);
    let tool_search = &system[tool_search_offset..];
    assert_eq!(tool_search.matches("FixtureDeferredTool").count(), 1);
    assert_eq!(
        tool_search
            .matches("Discover deferred tools by name or keyword")
            .count(),
        1
    );
    assert_eq!(
        tool_search
            .matches("Invoke a registered deferred tool by name")
            .count(),
        1
    );
    assert_eq!(
        &*parent.store().frozen.system_prompt,
        "DYNAMIC_BASE_SENTINEL"
    );
    assert!(!parent
        .store()
        .frozen
        .system_prompt
        .contains("## Deferred Tools"));
}

#[derive(Clone)]
struct RecordingSubagentAssembler {
    context: Arc<Mutex<Option<peri_agent::session::subagent::SubagentChainContext>>>,
}

impl peri_agent::session::subagent::SubagentChainAssembler for RecordingSubagentAssembler {
    fn assemble(
        &self,
        ctx: &peri_agent::session::subagent::SubagentChainContext,
    ) -> peri_agent::middleware::MiddlewareChain {
        *self.context.lock().unwrap() = Some(ctx.clone());
        peri_agent::middleware::MiddlewareChain::new()
    }
}

struct FixedAnswerModel;

#[async_trait]
impl peri_model::Model for FixedAnswerModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities {
            supports_streaming: true,
            ..Default::default()
        }
    }

    async fn stream(
        &self,
        _: peri_model::ModelRequest,
        cancellation: AgentCancellationToken,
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

/// H1：子链装配点接收模型来源（bridge 由 Agent 层构造）。
fn prepared_child_model() -> peri_agent::session::subagent::SubagentLlmSource {
    peri_agent::session::subagent::SubagentLlmSource::model(
        Arc::new(FixedAnswerModel),
        "fixed-answer-model",
    )
}

pub(super) async fn bind_child_fixture_resources(
    context: &mut SessionContext,
    cwd: &std::path::Path,
    frozen: &FrozenSessionData,
) -> tempfile::TempDir {
    use peri_acp_types::session_resources::{
        FrozenSnapshotBytes, NewSession, NewSessionMeta, SessionResources,
    };
    let directory = tempfile::tempdir().unwrap();
    let resources: Arc<dyn SessionResources> = Arc::new(
        peri_resources::sessions::SessionResourcesImpl::open(
            directory.path().join("child-execution.db"),
        )
        .await
        .unwrap(),
    );
    let workspace = resources.resolve_workspace(cwd).await.unwrap();
    resources
        .create_session(&NewSession {
            thread_id: context.session_id.clone(),
            created_at: peri_time::now_utc_rfc3339(),
            meta: NewSessionMeta {
                title: None,
                cwd: workspace.cwd.to_string_lossy().into_owned(),
                parent_thread_id: None,
                hidden: false,
                cancel_policy: Default::default(),
                snapshot_at_message_id: None,
            },
            binding: peri_acp_types::workspace::SessionBinding::from_workspace(&workspace),
            frozen: FrozenSnapshotBytes::new(
                crate::session::frozen_snapshot::encode_frozen_snapshot(frozen).unwrap(),
            ),
        })
        .await
        .unwrap();
    context.cwd = workspace.cwd.to_string_lossy().into_owned();
    context.session_resources = Some(resources);
    context.thread_id = Some(context.session_id.clone());
    context.session_access = None;
    execution_fixture::initialize_runtime(context, None);
    directory
}

/// [回归测试] production stage 创建的主 Session 必须保存 session/new 的完整
/// snapshot；一级 child 与其链装配 context 继续复用同一冻结事实和 disabled set。
#[tokio::test]
async fn test_production_stage_propagates_frozen_snapshot_to_main_and_child() {
    use peri_agent::session::subagent::{
        SessionFactory, SubagentCancelPolicy, SubagentSpawnConfig,
    };

    let mut ctx =
        crate::host::executor_flow_tests::make_session_context("frozen-production-parent").await;
    ctx.language = Some("en-US".into());
    let sentinel = crate::host::executor_flow_tests::make_sentinel_frozen();
    let workspace = tempfile::tempdir().unwrap();
    let _resources = bind_child_fixture_resources(&mut ctx, workspace.path(), &sentinel).await;
    let invocation_id = uuid::Uuid::now_v7().to_string();
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let (out, _) = stage_build(crate::host::executor_flow_tests::make_stage_request(
        sentinel.clone(),
        None,
    ))
    .unwrap();
    let parent_frozen = &out.session.store().frozen;
    assert_eq!(&*parent_frozen.system_prompt, sentinel.system_prompt());
    assert_eq!(&*parent_frozen.claude_md, "FROZEN_CLAUDE_SENTINEL");
    assert_eq!(&*parent_frozen.skill_summary, "FROZEN_SKILLS_SENTINEL");
    assert_eq!(&*parent_frozen.date, "1999-12-31");
    assert_eq!(parent_frozen.language.as_deref(), Some("zh-CN"));
    assert_eq!(parent_frozen.meta_harness, *sentinel.meta_harness());
    let local = out
        .session
        .subagent_host()
        .and_then(|host| host.frozen_claude_local_md.as_ref().map(|v| (**v).clone()));
    assert_eq!(local.as_deref(), Some("FROZEN_LOCAL_SENTINEL"));

    let recorded = Arc::new(Mutex::new(None));
    let child = SessionFactory::spawn_subagent(
        Some(&out.session),
        SubagentSpawnConfig {
            agent_name: "frozen-child".into(),
            prompt: "finish".into(),
            parent_messages: vec![],
            cancel_policy: SubagentCancelPolicy::Cascade,
            max_iterations: 1,
            fork_directive_kind: None,
            skill_names: vec![],
            llm: prepared_child_model(),
            chain_assembler: Arc::new(RecordingSubagentAssembler {
                context: Arc::clone(&recorded),
            }),
            tools: vec![],
            tool_filter: peri_agent::session::tool_catalog::ToolFilterPolicy::canonical(
                Some(vec![]),
                vec![],
            ),
            // H1/M3：子身份由 system_builder 投影提供，不继承父冻结字节。
            system_prompt: Some("CHILD_PROJECTED_IDENTITY_SENTINEL".into()),
            tool_invocation_resolver: None,
            compact_config: None,
            context_budget: None,
            compact_llm: None,
            session_resources: ctx.session_resources.clone(),
            event_handler: None,
            bg_event_sender: None,
            task_manager: Some(Arc::new(peri_agent::agent::async_tasks::TaskManager::new())),
            on_bg_complete: None,
            langfuse_bridge: None,
            on_subagent_start: None,
            on_subagent_stop: None,
            register_runtime: None,
            deregister_runtime: None,
            parent_agent_id: None,
            parent_tool_call_id: Some(invocation_id),
            cancel_token: None,
            cwd: None,
            parent_thread_id: Some(ctx.session_id.clone()),
            frozen_claude_md: None,
            frozen_claude_local_md: local,
            frozen_skill_summary: None,
            frozen_date: None,
        },
    )
    .await
    .expect("child spawn 必须成功");
    let child_frozen = &child.session.store().frozen;
    // M3：子 FrozenContext.system_prompt = 子身份投影；父冻结字节不得复制。
    assert_eq!(
        &*child_frozen.system_prompt,
        "CHILD_PROJECTED_IDENTITY_SENTINEL"
    );
    assert_ne!(
        &*child_frozen.system_prompt, "BASE_FROZEN_SYSTEM_SENTINEL",
        "parent frozen system bytes must not leak into the child identity"
    );
    assert_eq!(&*child_frozen.claude_md, "FROZEN_CLAUDE_SENTINEL");
    assert_eq!(&*child_frozen.skill_summary, "FROZEN_SKILLS_SENTINEL");
    assert_eq!(&*child_frozen.date, "1999-12-31");
    assert_eq!(child_frozen.language.as_deref(), Some("zh-CN"));
    assert_eq!(child_frozen.meta_harness, *sentinel.meta_harness());
    let child_ctx = recorded
        .lock()
        .unwrap()
        .clone()
        .expect("child chain context");
    assert_eq!(
        child_ctx.frozen_claude_md.as_deref(),
        Some("FROZEN_CLAUDE_SENTINEL")
    );
    assert_eq!(
        child_ctx.frozen_claude_local_md.as_deref(),
        Some("FROZEN_LOCAL_SENTINEL")
    );
    assert_eq!(
        child_ctx.frozen_skill_summary.as_deref(),
        Some("FROZEN_SKILLS_SENTINEL")
    );
    assert_eq!(
        child_ctx.meta_harness_disabled,
        sentinel.meta_harness().disabled_middlewares
    );
}

/// [回归测试] override 只生成 model-facing effective prompt；其语言、段落覆盖
/// 与 disabled policy 必须来自 frozen snapshot，不能被当轮 SessionContext 覆盖。
#[cfg(not(windows))]
#[tokio::test]
async fn test_production_stage_uses_frozen_language_and_keeps_override_out_of_base_prompt() {
    use peri_acp_types::agents::AgentOverrides;

    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(CapturePromptModel {
        requests: Arc::clone(&requests),
    }) as Arc<dyn Model>;
    let mut ctx =
        crate::host::executor_flow_tests::make_session_context("frozen-language-override").await;
    ctx.language = Some("en-US".into());
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model)));
    let sentinel = crate::host::executor_flow_tests::make_sentinel_frozen();
    let mut frozen = sentinel.v2_frozen().clone();
    frozen.environment_prompt = Some(Arc::from("Today's date: 1999-12-31"));
    let sentinel = FrozenSessionData::from_frozen_parts(frozen, None);
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let (out, _) = stage_build(crate::host::executor_flow_tests::make_stage_request(
        sentinel.clone(),
        Some(AgentOverrides {
            persona: Some("OVERRIDE_PERSONA_MARKER".into()),
            ..Default::default()
        }),
    ))
    .unwrap();

    out.context
        .runtime
        .llm
        .generate_reasoning(&[], &[], None)
        .await
        .expect("capturing model 必须返回固定完成响应");

    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let effective = requests[0].messages[0]
        .text_content()
        .expect("首条必须是 system message");
    assert!(effective.contains("OVERRIDE_PERSONA_MARKER"), "{effective}");
    assert!(
        effective.contains("FROZEN_SECTION_OVERRIDE_MARKER"),
        "{effective}"
    );
    assert!(
        effective.contains("Always respond in Simplified Chinese"),
        "{effective}"
    );
    assert!(
        !effective.contains("Always respond in en-US"),
        "{effective}"
    );
    assert!(
        effective.contains("Today's date: 1999-12-31"),
        "{effective}"
    );
    assert_eq!(effective.matches("Today's date:").count(), 1, "{effective}");
    assert_eq!(
        &*out.session.store().frozen.system_prompt,
        "BASE_FROZEN_SYSTEM_SENTINEL"
    );
    assert!(!out
        .session
        .store()
        .frozen
        .system_prompt
        .contains("OVERRIDE_PERSONA_MARKER"));
    assert_eq!(
        out.session.store().frozen.meta_harness.disabled_middlewares,
        sentinel.meta_harness().disabled_middlewares
    );
}

/// [回归测试] 空 CLAUDE/skills 是冻结的“缺席”而非 legacy None。即使文件在
/// snapshot 后出现，真实 before_agent lifecycle 也不得把 marker 注入贡献。
#[cfg(not(windows))]
#[tokio::test]
#[serial]
async fn test_production_stage_keeps_empty_frozen_prompt_inputs_after_late_files_appear() {
    use peri_acp_types::session::{MessageKind, MessageSource, QueuedMessage};
    use peri_agent::agent::stages;
    use peri_agent::agent::stages::LoopResult;
    use peri_agent::session::FrozenContext;

    let tmp = tempfile::tempdir().unwrap();
    let _home = HomeGuard::set(tmp.path());
    let cwd = tmp.path().join("project");
    std::fs::create_dir_all(cwd.join(".claude/skills/late-skill")).unwrap();
    let frozen = FrozenSessionData::from_frozen_parts(
        FrozenContext::builder()
            .system_prompt("EMPTY_FROZEN_BASE")
            .claude_md("")
            .skill_summary("")
            .date("2026-08-25")
            .build(),
        None,
    );
    std::fs::write(cwd.join("CLAUDE.md"), "LATE_CLAUDE_MARKER").unwrap();
    std::fs::write(
        cwd.join(".claude/skills/late-skill/SKILL.md"),
        "---\nname: late-skill\ndescription: LATE_SKILL_MARKER\n---\nlate\n",
    )
    .unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(CapturePromptModel {
        requests: Arc::clone(&requests),
    }) as Arc<dyn Model>;
    let mut ctx = crate::host::executor_flow_tests::make_session_context("late-frozen-files").await;
    let _resources = bind_child_fixture_resources(&mut ctx, &cwd, &frozen).await;
    let invocation_id = uuid::Uuid::now_v7().to_string();
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model)));
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let (out, _) = stage_build(crate::host::executor_flow_tests::make_stage_request(
        frozen, None,
    ))
    .unwrap();
    let parent = Arc::clone(&out.session);
    let chain = Arc::clone(&out.context.runtime.middleware_chain);
    out.context
        .session
        .queue
        .push_async(QueuedMessage::new(
            MessageKind::Prompt,
            MessageSource::UserInput,
            BaseMessage::human("finish"),
        ))
        .await;

    let loop_result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stages::run_react_loop(out.context, 1),
    )
    .await
    .expect("真实 loop 不得挂起");

    assert!(matches!(loop_result, LoopResult::Completed));
    let contributions = chain
        .collect_prompt_contributions()
        .expect("contributions 收集不得因 reserved marker 失败");
    assert!(
        !contributions.contains("LATE_CLAUDE_MARKER"),
        "{contributions}"
    );
    assert!(
        !contributions.contains("LATE_SKILL_MARKER"),
        "{contributions}"
    );
    assert_eq!(&*parent.store().frozen.claude_md, "");
    assert_eq!(&*parent.store().frozen.skill_summary, "");

    let recorded = Arc::new(Mutex::new(None));
    let child = peri_agent::session::subagent::SessionFactory::spawn_subagent(
        Some(&parent),
        peri_agent::session::subagent::SubagentSpawnConfig {
            agent_name: "empty-frozen-child".into(),
            prompt: "finish".into(),
            parent_messages: vec![],
            cancel_policy: peri_agent::session::subagent::SubagentCancelPolicy::Cascade,
            max_iterations: 1,
            fork_directive_kind: None,
            skill_names: vec![],
            llm: prepared_child_model(),
            chain_assembler: Arc::new(RecordingSubagentAssembler {
                context: Arc::clone(&recorded),
            }),
            tools: vec![],
            tool_filter: peri_agent::session::tool_catalog::ToolFilterPolicy::canonical(
                Some(vec![]),
                vec![],
            ),
            system_prompt: None,
            tool_invocation_resolver: None,
            compact_config: None,
            context_budget: None,
            compact_llm: None,
            session_resources: ctx.session_resources.clone(),
            event_handler: None,
            bg_event_sender: None,
            task_manager: Some(Arc::new(peri_agent::agent::async_tasks::TaskManager::new())),
            on_bg_complete: None,
            langfuse_bridge: None,
            on_subagent_start: None,
            on_subagent_stop: None,
            register_runtime: None,
            deregister_runtime: None,
            parent_agent_id: None,
            parent_tool_call_id: Some(invocation_id),
            cancel_token: None,
            cwd: None,
            parent_thread_id: Some(ctx.session_id.clone()),
            frozen_claude_md: None,
            frozen_claude_local_md: parent
                .subagent_host()
                .and_then(|host| host.frozen_claude_local_md.as_ref().map(|v| (**v).clone())),
            frozen_skill_summary: None,
            frozen_date: None,
        },
    )
    .await
    .expect("child spawn 必须成功");
    assert_eq!(&*child.session.store().frozen.claude_md, "");
    assert_eq!(&*child.session.store().frozen.skill_summary, "");
    let child_ctx = recorded.lock().unwrap().clone().expect("child context");
    assert_eq!(child_ctx.frozen_claude_md.as_deref(), Some(""));
    assert_eq!(child_ctx.frozen_skill_summary.as_deref(), Some(""));
}

async fn wait_subagent_idle(manager: &peri_agent::agent::async_tasks::TaskManager) {
    use peri_acp_types::tasks::TaskManager as _;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !manager.is_execution_idle() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("background child must settle");
}

async fn spawn_captured_child(
    parent: &Arc<peri_agent::session::Session>,
    resources: &Arc<dyn peri_acp_types::session_resources::SessionResources>,
    task_manager: Arc<peri_agent::agent::async_tasks::TaskManager>,
    parent_thread_id: String,
    identity: &str,
) -> (
    peri_agent::session::subagent::SubagentSpawned,
    peri_agent::session::subagent::SubagentChainContext,
) {
    use peri_agent::session::subagent::{
        SessionFactory, SubagentCancelPolicy, SubagentSpawnConfig,
    };
    let recorded = Arc::new(Mutex::new(None));
    let child = SessionFactory::spawn_subagent(
        Some(parent),
        SubagentSpawnConfig {
            agent_name: "refresh-child".into(),
            prompt: "finish".into(),
            parent_messages: vec![],
            cancel_policy: SubagentCancelPolicy::Cascade,
            max_iterations: 1,
            fork_directive_kind: None,
            skill_names: vec![],
            llm: prepared_child_model(),
            chain_assembler: Arc::new(RecordingSubagentAssembler {
                context: Arc::clone(&recorded),
            }),
            tools: vec![],
            tool_filter: peri_agent::session::tool_catalog::ToolFilterPolicy::canonical(
                Some(vec![]),
                vec![],
            ),
            system_prompt: Some(identity.to_owned()),
            tool_invocation_resolver: None,
            compact_config: None,
            context_budget: None,
            compact_llm: None,
            session_resources: Some(Arc::clone(resources)),
            event_handler: None,
            bg_event_sender: None,
            task_manager: Some(Arc::clone(&task_manager)),
            on_bg_complete: None,
            langfuse_bridge: None,
            on_subagent_start: None,
            on_subagent_stop: None,
            register_runtime: None,
            deregister_runtime: None,
            parent_agent_id: None,
            parent_tool_call_id: Some(uuid::Uuid::now_v7().to_string()),
            cancel_token: None,
            cwd: None,
            parent_thread_id: Some(parent_thread_id),
            frozen_claude_md: None,
            frozen_claude_local_md: None,
            frozen_skill_summary: None,
            frozen_date: None,
        },
    )
    .await
    .expect("child spawn must succeed");
    let context = recorded
        .lock()
        .unwrap()
        .clone()
        .expect("child chain context must be captured");
    (child, context)
}

/// [回归测试] P0-c：同一 turn 父会话 Full Compact 刷新后，新建 child 的
/// 运行态与落库快照均使用新已发布内容；旧 child 保留旧快照。
#[tokio::test]
async fn same_turn_refresh_new_child_matches_persisted_and_old_child_keeps_old() {
    use peri_acp_types::session_resources::{FrozenSnapshotBytes, FrozenState};
    use peri_acp_types::thread::ThreadId;

    let mut ctx =
        crate::host::executor_flow_tests::make_session_context("frozen-refresh-child").await;
    let mut old_context = crate::host::executor_flow_tests::make_sentinel_frozen()
        .v2_frozen()
        .clone();
    old_context.claude_md = Arc::from("OLD_CLAUDE");
    old_context.skill_summary = Arc::from("OLD_SKILLS");
    old_context.date = Arc::from("1999-12-30");
    let old = FrozenSessionData::from_frozen_parts(old_context, Some(Arc::from("OLD_LOCAL")));
    let workspace = tempfile::tempdir().unwrap();
    let _resources_store = bind_child_fixture_resources(&mut ctx, workspace.path(), &old).await;
    let resources = ctx.session_resources.clone().unwrap();
    let parent_thread = ThreadId::from(ctx.session_id.clone());
    let old_bytes = crate::session::frozen_snapshot::encode_frozen_snapshot(&old).unwrap();

    let mut new_context = old.v2_frozen().clone();
    new_context.claude_md = Arc::from("NEW_CLAUDE");
    new_context.skill_summary = Arc::from("NEW_SKILLS");
    new_context.date = Arc::from("2026-12-27");
    new_context.system_prompt = Arc::from("NEW_SYSTEM");
    let next = FrozenSessionData::from_frozen_parts(new_context, Some(Arc::from("NEW_LOCAL")));
    let new_bytes = crate::session::frozen_snapshot::encode_frozen_snapshot(&next).unwrap();

    let mut old_with_refresh = old.clone();
    let resources_for_refresh = Arc::clone(&resources);
    let thread_for_refresh = parent_thread.clone();
    let expected = FrozenSnapshotBytes::new(old_bytes.clone());
    let payload = FrozenSnapshotBytes::new(new_bytes.clone());
    let next_for_refresh = next.clone();
    old_with_refresh.refresh = Some(peri_agent::session::exec::executor::FrozenRefresh(
        Arc::new(move || {
            let resources = Arc::clone(&resources_for_refresh);
            let thread = thread_for_refresh.clone();
            let expected = expected.clone();
            let payload = payload.clone();
            let next = next_for_refresh.clone();
            Box::pin(async move {
                resources
                    .replace_frozen_if_equal(&thread, &expected, &payload)
                    .await
                    .map_err(|error| error.to_string())?;
                Ok(next)
            })
        }),
    ));

    let (out, _) = crate::host::executor_flow_tests::make_stage_build(&ctx)(
        crate::host::executor_flow_tests::make_stage_request(old_with_refresh, None),
    )
    .unwrap();
    let task_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());

    let (old_child, _) = spawn_captured_child(
        &out.session,
        &resources,
        task_manager.clone(),
        ctx.session_id.clone(),
        "OLD_CHILD",
    )
    .await;
    let old_child_thread = ThreadId::from(old_child.child_thread_id.clone());
    let old_child_bytes = match resources
        .load_frozen_state(&old_child_thread)
        .await
        .unwrap()
    {
        FrozenState::Present(raw) => raw,
        other => panic!("missing old child snapshot: {other:?}"),
    };
    assert_eq!(old_child_bytes.as_str(), old_bytes);
    wait_subagent_idle(&task_manager).await;

    out.context
        .runtime
        .middleware_chain
        .run_after_applied_full_compact()
        .await;
    assert_eq!(
        out.session.effective_frozen().claude_md.as_ref(),
        "NEW_CLAUDE"
    );
    let parent_saved = match resources.load_frozen_state(&parent_thread).await.unwrap() {
        FrozenState::Present(raw) => raw,
        other => panic!("missing parent snapshot: {other:?}"),
    };
    assert_eq!(parent_saved.as_str(), new_bytes);

    // 旧 subtree 的运行态与落库字节保持旧快照。
    assert_eq!(&*old_child.session.store().frozen.claude_md, "OLD_CLAUDE");
    assert_eq!(
        old_child.session.effective_frozen().claude_md.as_ref(),
        "OLD_CLAUDE"
    );
    let old_child_after = match resources
        .load_frozen_state(&old_child_thread)
        .await
        .unwrap()
    {
        FrozenState::Present(raw) => raw,
        other => panic!("missing old child snapshot: {other:?}"),
    };
    assert_eq!(old_child_after.as_str(), old_bytes);

    // 同一 turn 新建 child：运行态与落库都来自新已发布快照。
    let (new_child, chain_context) = spawn_captured_child(
        &out.session,
        &resources,
        task_manager.clone(),
        ctx.session_id.clone(),
        "NEW_CHILD",
    )
    .await;
    assert_eq!(&*new_child.session.store().frozen.claude_md, "NEW_CLAUDE");
    assert_eq!(
        &*new_child.session.store().frozen.skill_summary,
        "NEW_SKILLS"
    );
    assert_eq!(&*new_child.session.store().frozen.date, "2026-12-27");
    assert_eq!(
        &*new_child.session.store().frozen.system_prompt,
        "NEW_CHILD"
    );
    assert_eq!(
        chain_context.frozen_claude_md.as_deref(),
        Some("NEW_CLAUDE")
    );
    assert_eq!(
        chain_context.frozen_claude_local_md.as_deref(),
        Some("NEW_LOCAL")
    );
    assert_eq!(
        chain_context.frozen_skill_summary.as_deref(),
        Some("NEW_SKILLS")
    );
    let new_child_thread = ThreadId::from(new_child.child_thread_id.clone());
    let new_child_bytes = match resources
        .load_frozen_state(&new_child_thread)
        .await
        .unwrap()
    {
        FrozenState::Present(raw) => raw,
        other => panic!("missing new child snapshot: {other:?}"),
    };
    assert_eq!(new_child_bytes.as_str(), new_bytes);
    wait_subagent_idle(&task_manager).await;
}

/// [回归测试] P3：父会话 CAS 已提交但热态尚未切换时，新建 child 的内存字段、
/// 链上下文与落库字节来自同一代父快照，不混合新旧代次。
#[tokio::test]
async fn spawn_child_derives_memory_and_persisted_bytes_from_one_parent_generation() {
    use peri_acp_types::session_resources::{FrozenSnapshotBytes, FrozenState};
    use peri_acp_types::thread::ThreadId;

    let mut ctx = crate::host::executor_flow_tests::make_session_context("frozen-spawn-race").await;
    let mut old_context = crate::host::executor_flow_tests::make_sentinel_frozen()
        .v2_frozen()
        .clone();
    old_context.claude_md = Arc::from("OLD_CLAUDE");
    old_context.skill_summary = Arc::from("OLD_SKILLS");
    old_context.date = Arc::from("1999-12-30");
    old_context.meta_harness = peri_acp_types::meta_harness::MetaHarnessState {
        section_overrides: [("07_runtime".to_owned(), Arc::from("OLD_SECTION"))].into(),
        ..Default::default()
    };
    old_context.runtime_env = Some(peri_acp_types::frozen::FrozenRuntimeEnv {
        platform: "old-platform".into(),
        os_version: "old".into(),
        is_git_repo: false,
    });
    let old = FrozenSessionData::from_frozen_parts(old_context, Some(Arc::from("OLD_LOCAL")));
    let workspace = tempfile::tempdir().unwrap();
    let _resources_store = bind_child_fixture_resources(&mut ctx, workspace.path(), &old).await;
    let resources = ctx.session_resources.clone().unwrap();
    let parent_thread = ThreadId::from(ctx.session_id.clone());
    let old_bytes = crate::session::frozen_snapshot::encode_frozen_snapshot(&old).unwrap();
    let (out, _) = crate::host::executor_flow_tests::make_stage_build(&ctx)(
        crate::host::executor_flow_tests::make_stage_request(old.clone(), None),
    )
    .unwrap();
    assert_eq!(
        out.session.effective_frozen().claude_md.as_ref(),
        "OLD_CLAUDE"
    );

    let mut new_context = old.v2_frozen().clone();
    new_context.claude_md = Arc::from("NEW_CLAUDE");
    new_context.skill_summary = Arc::from("NEW_SKILLS");
    new_context.date = Arc::from("2026-12-27");
    new_context.meta_harness = peri_acp_types::meta_harness::MetaHarnessState {
        section_overrides: [("07_runtime".to_owned(), Arc::from("NEW_SECTION"))].into(),
        ..Default::default()
    };
    new_context.runtime_env = Some(peri_acp_types::frozen::FrozenRuntimeEnv {
        platform: "new-platform".into(),
        os_version: "new".into(),
        is_git_repo: true,
    });
    let new = FrozenSessionData::from_frozen_parts(new_context, Some(Arc::from("NEW_LOCAL")));
    let new_bytes = crate::session::frozen_snapshot::encode_frozen_snapshot(&new).unwrap();
    resources
        .replace_frozen_if_equal(
            &parent_thread,
            &FrozenSnapshotBytes::new(old_bytes),
            &FrozenSnapshotBytes::new(new_bytes.clone()),
        )
        .await
        .unwrap();
    // 父会话热态仍是旧代（CAS 已提交、live 句柄尚未切换）。
    assert_eq!(
        out.session.effective_frozen().claude_md.as_ref(),
        "OLD_CLAUDE"
    );

    let task_manager = Arc::new(peri_agent::agent::async_tasks::TaskManager::new());
    let (child, chain_context) = spawn_captured_child(
        &out.session,
        &resources,
        task_manager.clone(),
        ctx.session_id.clone(),
        "RACE_CHILD",
    )
    .await;
    assert_eq!(&*child.session.store().frozen.claude_md, "NEW_CLAUDE");
    assert_eq!(&*child.session.store().frozen.skill_summary, "NEW_SKILLS");
    assert_eq!(&*child.session.store().frozen.date, "2026-12-27");
    assert_eq!(
        child
            .session
            .store()
            .frozen
            .meta_harness
            .section_overrides
            .get("07_runtime")
            .map(AsRef::as_ref),
        Some("NEW_SECTION")
    );
    assert_eq!(
        child
            .session
            .store()
            .frozen
            .runtime_env
            .as_ref()
            .map(|env| env.platform.as_str()),
        Some("new-platform")
    );
    assert_eq!(&*child.session.store().frozen.system_prompt, "RACE_CHILD");
    assert_eq!(
        chain_context.frozen_claude_md.as_deref(),
        Some("NEW_CLAUDE")
    );
    assert_eq!(
        chain_context.frozen_claude_local_md.as_deref(),
        Some("NEW_LOCAL")
    );
    assert_eq!(
        chain_context.frozen_skill_summary.as_deref(),
        Some("NEW_SKILLS")
    );
    let child_thread = ThreadId::from(child.child_thread_id.clone());
    let FrozenState::Present(child_bytes) =
        resources.load_frozen_state(&child_thread).await.unwrap()
    else {
        panic!("missing race child snapshot");
    };
    assert_eq!(child_bytes.as_str(), new_bytes.as_str());
    let decoded =
        crate::session::frozen_snapshot::decode_frozen_snapshot(child_bytes.as_str()).unwrap();
    assert_eq!(decoded.claude_md(), Some("NEW_CLAUDE"));
    assert_eq!(decoded.claude_local_md(), Some("NEW_LOCAL"));
    wait_subagent_idle(&task_manager).await;
}
