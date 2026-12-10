//! ACP 侧 stage 装配投影层（L5：executor 拆分后保留的 ACP 装配面薄壳）。
//!
//! 执行本体已随 L5 物理迁入 peri-agent：
//! `peri_agent::session::exec::stage_builder`（`build_agent` /
//! `build_stage_context` / `V2AgentOutput` / `CachedLlmInstances` /
//! `StageBuildInput`）。本模块不再持有装配实现，只做两件事：
//!
//! 1. 从投影型 [`peri_agent::session::exec::executor::SessionContext`]（`peri-agent::session::exec::executor`）投影
//!    构造 [`StageBuildInput`]（会话数据逐字段对应；注入面按原 ACP 语义构造）；
//! 2. 经注入参数接入装配器（`MiddlewareChainAssembler`，宿主传
//!    `ProductionChainAssembler`）与 compact hook 闭包，调用 peri_agent 正式
//!    `build_stage_context`，**透传**其 `V2AgentOutput`（本地不再定义同名类型）。
//!
//! 注入面（原 ACP 特有构造）在此构造：
//! - `render_system_prompt`：agent overrides 主 prompt 覆盖渲染（workflow
//!   feature 与 WorkflowTool 条件注册同源——`workflow_executor.is_some()`）；
//! - `system_builder`：SubAgent system prompt 构建器（无 workflow feature +
//!   frozen date）；
//! - `compact_pre_hook` / `compact_post_hook`：经注入参数接入（宿主
//!   host/prompt.rs `build_compact_hooks` 构造，本模块不再承载）；
//! - `langfuse_bridge_factory`：由宿主 turn 级 Langfuse hooks 捕获后传入；
//! - `shared_queue` / `idle_inbox` / `launch_cron_bridge`：经
//!   [`peri_acp_types::session::SessionAccessPort`] 定位（原 `SessionManager` 路径；None = print mode /
//!   无 session，走 turn 级 CronOwner 路径）。
//!
//! 依赖方向（§0）：本模块只依赖 peri-acp-types / peri-agent（执行面）/
//! crate 内部（prompt 渲染）。装配器与 compact hook fire 动作经注入参数接入，
//! 本模块不再引用 middlewares。

use std::sync::Arc;

use peri_acp_types::agents::AgentOverrides;
use peri_acp_types::command_registry::CommandRegistry;
use peri_acp_types::event::AgentEventHandler;
use peri_acp_types::frozen::ChildHandlerFactory;
use peri_acp_types::frozen::ThreadPersistence;
use peri_acp_types::goal::GoalController;
use peri_acp_types::mcp_skills::McpSkillRegistry;
use peri_acp_types::session::SessionInbox;
use peri_agent::agent::async_tasks::TaskManager;
use peri_agent::agent::LangfuseBridgeLike;
use peri_agent::session::exec::executor::FrozenSessionData;
use peri_agent::session::exec::stage_builder;
use peri_agent::session::exec::stage_builder::CachedLlmInstances;
use peri_agent::session::exec::stage_builder::StageBuildInput;
use peri_agent::session::exec::stage_builder::V2AgentOutput;
// 装配器与注入闭包类型事实源在 peri-agent（middlewares 侧仅 re-export，
// 本模块直接引事实源，不触碰 middlewares）
use peri_agent::session::factory::{
    AssemblyContext, ChainAssembly, MiddlewareChainAssembler, OnBgCompleteFn, SystemPromptBuilder,
};

// 渲染面收集（middlewares 段声明）位于 ACP 宿主装配面 session/mod.rs
// （§0 边 2 豁免），本模块只消费收集结果，不触碰 middlewares
use crate::prompt::{PromptEnv, PromptTemplate};
use crate::session;

/// 从投影型 [`peri_agent::session::exec::executor::SessionContext`] 构造 [`StageBuildInput`] 并调用 peri_agent 正式
/// `build_stage_context`（stage 装配本体，`peri-agent/src/session/exec/stage_builder.rs`）。
///
/// 签名保持 ACP 装配面形态（18 参数）：前 17 个与正式签名一一对应
/// （`assembler` 为链装配器注入——宿主传 `ProductionChainAssembler`；
/// `compact_pre_hook` / `compact_post_hook` 为 compact hook 闭包注入——宿主
/// `host/prompt.rs build_compact_hooks` 构造），第 18 个 `langfuse_bridge_factory`
/// 为 ACP 特有注入面（宿主 turn 级 Langfuse hooks 构造的闭包工厂；正式实现的
/// Langfuse bridge 经 `StageBuildInput::langfuse_bridge_factory` 消费）。
///
/// 返回 peri_agent 的 [`V2AgentOutput`]（透传；`StageBuildFn` 契约类型）。
///
/// `auxiliary_model` 为 `StageBuildFn` 契约镜像签名（`StageBuildRequest.
/// auxiliary_model` 同型透传）：经 `peri_acp_types::model::Model` 引用
/// （re-export，非直接持有 `peri_model` 路径），类型与 peri-agent 正式
/// `build_stage_context` 参数一致。
///
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) fn build_stage_context(
    ctx: &crate::session::executor::SessionContext,
    kanban_root: std::path::PathBuf,
    assembler: &dyn MiddlewareChainAssembler<Context = AssemblyContext, Output = ChainAssembly>,
    compact_pre_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    compact_post_hook: Option<Arc<dyn Fn(bool, usize) + Send + Sync>>,
    cached_llm: Option<&CachedLlmInstances>,
    frozen_session: FrozenSessionData,
    event_handler: Arc<dyn AgentEventHandler>,
    agent_overrides: Option<AgentOverrides>,
    preload_skills: Vec<String>,
    child_handler_factory: Option<ChildHandlerFactory>,
    auxiliary_model: Option<Arc<dyn peri_acp_types::model::Model>>,
    thread_persistence: ThreadPersistence,
    goal_controller: Option<Arc<dyn GoalController>>,
    task_manager: Option<Arc<TaskManager>>,
    on_bg_complete: Option<OnBgCompleteFn>,
    langfuse_bridge_factory: Option<Arc<dyn Fn() -> Arc<dyn LangfuseBridgeLike> + Send + Sync>>,
) -> Result<
    (V2AgentOutput, Option<CachedLlmInstances>),
    peri_agent::session::exec::stage_builder::StageBuildError,
> {
    let frozen_session = crate::session::prepare_derived_environment(
        &frozen_session,
        &ctx.cwd,
        ctx.agent_catalog.as_ref(),
    );
    let frozen = frozen_session.v2_frozen();
    // ── 会话级共享变量（原 session_manager 端口化；None = print mode）──
    let session_access = ctx.session_access.clone();
    // 会话级共享 v2 MessageQueue（每 turn 同一实例，跨 turn 存活）。
    // print 模式没有 SessionManager，但仍必须把门面绑到本 thread 的真实资源：
    // 内存后端会让 Receive 只写热态而不落 `messages`，历史在进程退出后即丢失。
    let shared_queue = session_access
        .as_ref()
        .and_then(|sa| sa.v2_message_queue(&ctx.session_id))
        .unwrap_or_else(|| match (&ctx.session_resources, &ctx.thread_id) {
            (Some(resources), Some(thread_id)) => peri_acp_types::session::MessageQueue::bind(
                Arc::clone(resources),
                thread_id.clone(),
            ),
            _ => peri_acp_types::session::MessageQueue::new(),
        });
    // 会话级 SessionInbox（await-wake 路径；allow_await_wake 由宿主装配面判定）
    let idle_inbox: Option<Arc<SessionInbox>> = if ctx.allow_await_wake {
        session_access
            .as_ref()
            .and_then(|sa| sa.session_inbox(&ctx.session_id))
    } else {
        None
    };
    // 会话级 idle-suspended 标志（与 idle_inbox 同源注入；await_wake 挂起期间
    // executor 置 true，宿主 dispatch_prompt_turn 据此把挂起期间到达的用户
    // prompt 注入 inbox 唤醒 loop，而非在 prompt lock 上阻塞）。
    let idle_suspended_flag: Option<Arc<std::sync::atomic::AtomicBool>> = if ctx.allow_await_wake {
        session_access
            .as_ref()
            .and_then(|sa| sa.idle_suspended_flag(&ctx.session_id))
    } else {
        None
    };
    // session 级 cron bridge 惰性启动器（SessionManager 路径；无则走
    // print 模式 turn 级 CronOwner——正式实现内部处理）
    let launch_cron_bridge: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>> =
        session_access.clone().map(|sa| {
            Arc::new(move |sid: &str| sa.cron_bridge_for(sid))
                as Arc<dyn Fn(&str) -> bool + Send + Sync>
        });
    // session 级 MCP 订阅 inbox 惰性注册器（SessionManager 路径；无
    // SessionManager 时安全 no-op——print 模式无会话 inbox 可注册）
    let launch_mcp_subscription: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>> =
        session_access.clone().map(|sa| {
            Arc::new(move |sid: &str| sa.mcp_subscription_for(sid))
                as Arc<dyn Fn(&str) -> bool + Send + Sync>
        });
    // 会话级 MCP skill 远端注册表（SessionManager 路径；None = print 模式，
    // 跳过发现与合并——与 shared_queue 同模式投影）
    let mcp_skill_registry: Option<Arc<McpSkillRegistry>> = session_access
        .as_ref()
        .and_then(|sa| sa.mcp_skill_registry(&ctx.session_id));
    // 会话级命令注册表（命令面，Phase 6 A3；SessionManager 路径；None =
    // print 模式，跳过 mcp 域命令发现投影——与 mcp_skill_registry 同模式）
    let command_registry: Option<Arc<CommandRegistry>> = session_access
        .as_ref()
        .and_then(|sa| sa.command_registry(&ctx.session_id));

    // ── 注入面：主 prompt 覆盖渲染（agent overrides 非空时调用）──
    let render_system_prompt: Arc<dyn Fn(Option<&AgentOverrides>, &str) -> String + Send + Sync> = {
        let agent_catalog = Arc::clone(&ctx.agent_catalog);
        // 冻结期 MetaHarness 状态（同源注入：重渲染与冻结渲染同一覆盖源，
        // 禁止双轨不一致——设计 §2.4）。
        let meta_harness = frozen.meta_harness.clone();
        // 冻结语言（C2 起语言段由 LangMiddleware 持有，重渲染与冻结渲染
        // 同源注入；修复 --agent override 路径语言段丢失的历史不一致）
        let language = frozen.language.as_ref().map(|s| s.to_string());
        let frozen_date = frozen.date.to_string();
        // 冻结运行环境（H3）：重渲染只消费快照；旧快照缺失时标记 unavailable，
        // 不在调用点重新探测（`.git` 状态/平台探测不得漂移）。
        let frozen_runtime_env = frozen.runtime_env.clone();
        Arc::new(move |ov: Option<&AgentOverrides>, cwd: &str| {
            // 波 4 演进（C2/C3）：收集结果 = 能力事实（冻结 disabled
            // 集合 + 主链装配条件）驱动的段落集合——与链收集同一事实源，
            // 禁止双轨。
            let collected =
                session::build_collected_sections(&meta_harness, ov, language.as_deref());
            let template = PromptTemplate::new(&meta_harness, &collected);
            let env = PromptEnv::frozen(cwd, &frozen_date, frozen_runtime_env.as_ref());
            template.render(&env, agent_catalog.as_ref())
        })
    };

    // ── 注入面：SubAgent system prompt 构建器 ──
    // frozen date / language 注入（16_workflow 已删除，无子面向 feature 差异）。
    let system_builder: SystemPromptBuilder = {
        let frozen_date_for_sub = frozen.date.to_string();
        let frozen_language_for_sub = frozen.language.as_ref().map(|s| s.to_string());
        let agent_catalog_for_sub = Arc::clone(&ctx.agent_catalog);
        // 冻结期 MetaHarness 状态（与主重渲染同源；禁止回退默认空状态）。
        let meta_harness_for_sub = frozen.meta_harness.clone();
        // 子链能力事实（H2）：子链不装配审批 / 提问 / 子代理持有者——子 Agent
        // （定义型 / fork）不得收到 10_hitl / 12_ask_user / 11_subagent 声明；
        // 基础段与语言段继承会话冻结决策，13_skills 按子链 SkillsMiddleware。
        let capabilities_for_sub = peri_acp_types::meta_harness::AssemblyPlan::new(
            &meta_harness_for_sub.disabled_middlewares,
            peri_acp_types::meta_harness::ExecutionProfile::Child,
        );
        // 冻结运行环境（H3）：子 Agent 重渲染同样只消费快照。
        let frozen_runtime_env_for_sub = frozen.runtime_env.clone();
        Arc::new(
            move |overrides: Option<&AgentOverrides>, cwd_dir: &str, skill_access, projection| {
                // C2：收集结果在调用期按 overrides 计算（persona 段内容依赖
                // overrides；与主重渲染同一事实源）。
                let t = crate::session::derived_prompt_template(
                    &meta_harness_for_sub,
                    overrides,
                    frozen_language_for_sub.as_deref(),
                    &capabilities_for_sub,
                    skill_access,
                );
                let env = PromptEnv::frozen(
                    cwd_dir,
                    &frozen_date_for_sub,
                    frozen_runtime_env_for_sub.as_ref(),
                );
                use peri_agent::session::factory::ChildPromptProjection;
                match projection {
                    ChildPromptProjection::Identity => {
                        t.render(&env, agent_catalog_for_sub.as_ref())
                    }
                    ChildPromptProjection::SkillsSection => t
                        .render_owned_section(
                            peri_acp_types::meta_harness::sections::SKILLS,
                            &env,
                            agent_catalog_for_sub.as_ref(),
                        )
                        .unwrap_or_default(),
                }
            },
        )
    };

    // ── 注入面：compact plugin hook 回调（宿主 host/prompt.rs
    //    build_compact_hooks 构造，经参数接入；语义同迁移前 stage_builder：
    //    tokio::spawn 转发 fire_pre_compact / fire_post_compact，不阻塞管线）──

    // ── StageBuildInput 投影（会话数据逐字段对应 + 注入面）──
    let input = StageBuildInput {
        // 会话数据
        cwd: ctx.cwd.clone(),
        kanban_root,
        session_id: ctx.session_id.clone(),
        cancel: ctx.cancel.clone(),
        broker: Arc::clone(&ctx.broker),
        permission_mode: Arc::clone(&ctx.permission_mode),
        coordinator_mode: Arc::clone(&ctx.coordinator_mode),
        plugin_skill_roots: ctx.plugin_skill_roots.clone(),
        agent_catalog: Arc::clone(&ctx.agent_catalog),
        plugin_loaded: ctx.plugin_loaded.clone(),
        hook_groups: ctx.hook_groups.clone(),
        session_start_source: ctx.session_start_source.clone(),
        cron_scheduler: ctx.cron_scheduler.clone(),
        mcp_pool: ctx.mcp_pool.clone(),
        session_mcp_catalog: ctx.session_mcp_catalog.clone(),
        tool_search_index: Arc::clone(&ctx.tool_search_index),
        shared_tools: Arc::clone(&ctx.shared_tools),
        session_resources: ctx.session_resources.clone(),
        thread_id: ctx.thread_id.clone(),
        async_result_mailbox: ctx.async_result_mailbox.clone(),
        compact_exposure: Arc::clone(&ctx.compact_exposure),
        // 注入面
        model_name: ctx.provider_model_name.clone(),
        provider_name: ctx.provider_name.clone(),
        context_window: ctx.effective_context_window,
        language: frozen.language.as_ref().map(|s| s.to_string()),
        compact_config: ctx.compact_config.clone(),
        retry_events: ctx
            .retry_events
            .as_ref()
            .map(|r| (**r).clone())
            .unwrap_or_default(),
        // LLM 构造闭包：宿主装配面（host/prompt.rs / host/stdio/...）构造，
        // 生产路径恒 Some（None 仅防御，不掩盖装配面缺失）。
        primary_llm_factory: ctx
            .primary_llm_factory
            .clone()
            .expect("stage projection: primary_llm_factory 必须由宿主装配面构造"),
        auto_classifier_factory: ctx
            .auto_classifier_factory
            .clone()
            .expect("stage projection: auto_classifier_factory 必须由宿主装配面构造"),
        llm_factory: ctx
            .subagent_llm_factory
            .clone()
            .expect("stage projection: subagent_llm_factory 必须由宿主装配面构造"),
        provider_fp: ctx.provider_fp.clone(),
        render_system_prompt,
        system_builder,
        langfuse_bridge_factory,
        shared_queue,
        idle_inbox,
        idle_suspended_flag,
        launch_cron_bridge,
        launch_mcp_subscription,
        mcp_skill_registry,
        command_registry,
        tool_invocation_resolver: Arc::clone(&ctx.tool_invocation_resolver),
        compact_pre_hook,
        compact_post_hook,
        // MetaHarness：装配期关闭集合与段落覆盖均从同一 frozen snapshot
        // 派生，禁止回退当轮 SessionContext/config（设计 §2.5）。
        meta_harness_disabled: frozen.meta_harness.disabled_middlewares.clone(),
    };

    // 调用 peri_agent 正式 stage 装配本体（透传 V2AgentOutput）
    stage_builder::build_stage_context(
        &input,
        assembler,
        cached_llm,
        frozen_session,
        event_handler,
        agent_overrides,
        preload_skills,
        child_handler_factory,
        auxiliary_model,
        thread_persistence,
        goal_controller,
        task_manager,
        on_bg_complete,
    )
}
