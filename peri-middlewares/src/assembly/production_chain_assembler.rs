use peri_acp_types::meta_harness::{AssemblyPlan, ExecutionProfile};
use peri_agent::session::factory::AssemblyError;

use super::{
    default_requires_approval, hooks, mcp, preparation, prompt, AgentEventHandler, Arc,
    AssemblyContext, AtMentionMiddleware, BaseMessage, BaseTool, ChainAssembly, ChainSlot,
    CoordinatorMiddleware, DefaultSystemPromptMiddleware, GitAttributionMiddleware, GoalMiddleware,
    HumanInTheLoopMiddleware, ImageMiddleware, LangMiddleware, MiddlewareChain,
    MiddlewareChainAssembler, PermissionMiddleware, PluginMiddleware, RwLock, SubAgentMiddleware,
    SubAgentMiddlewarePort, TodoMiddleware, ToolSearchMiddleware,
};

/// `SubAgentMiddleware` 链槽关闭键（A24 关闭集的 MetaHarness 键之一）。
///
/// **单一事实源**（W5）：链装配的跳过判据、Agent registry 的本地面关闭位
/// （`McpAgentRegistry::for_session` 内派生）与宿主装配的派生都引用本常量，
/// 不在别处第三次写字面量。
pub const SUB_AGENT_FACE_CLOSED_KEY: &str = ChainSlot::SubAgent.name();

/// `PluginMiddleware` 链槽关闭键（M6 插件来源闭合位）。
///
/// **单一事实源**：链槽跳过判据（`ChainSlot::Plugin` 分支）、宿主装配的资源
/// roots / 命令 / hooks / MCP 合并 / 继承面派生与插件来源准入
/// （`plugin::PluginSourceAdmission`）都引用本常量，不在别处重复字面量。
pub const PLUGIN_FACE_CLOSED_KEY: &str = ChainSlot::Plugin.name();

/// 插件来源注入是否关闭（M6）：`PLUGIN_FACE_CLOSED_KEY ∈ disabled_middlewares`。
///
/// 语义 = 关闭**插件来源注入面**（skill/agent roots、commands、hooks、MCP 配置
/// 贡献与子 Agent 继承）。插件管理面（安装 / 卸载 / marketplace / 面板）不受影响
/// ——那是管理权，不是执行注入面。
#[must_use]
pub fn plugin_face_closed(disabled_middlewares: &std::collections::HashSet<String>) -> bool {
    disabled_middlewares.contains(PLUGIN_FACE_CLOSED_KEY)
}

/// A24 关闭集：`policy_key ∈ disabled_middlewares` 的实例名（BTreeSet，稳定顺序）。
///
/// **只委托、不复制逻辑**：唯一实现是 `crate::mcp::builtin::closed_instances`，本函数让
/// 宿主装配经公开面派生关闭集（随 [`crate::mcp::builtin::context::BuiltinInstanceContext`] 一起注入），不必 import
/// `peri_middlewares::mcp::builtin`。
#[must_use]
pub fn builtin_closed_instances(
    disabled_middlewares: &std::collections::HashSet<String>,
) -> std::collections::BTreeSet<String> {
    crate::mcp::builtin::closed_instances(disabled_middlewares)
}

/// 关闭集的能力身份（v5 名字）：供 router / readiness / 诊断消费。
pub fn builtin_closed_capabilities(
    disabled_middlewares: &std::collections::HashSet<String>,
) -> std::collections::BTreeSet<&'static str> {
    crate::mcp::builtin::closed_capabilities(disabled_middlewares)
}

/// 生产链装配器（当前唯一装配实现，见模块文档）。
#[derive(Debug)]
pub struct ProductionChainAssembler;

impl MiddlewareChainAssembler for ProductionChainAssembler {
    type Context = AssemblyContext;
    type Output = ChainAssembly;

    /// 按 Agent 层 `production_blueprint` 的槽位顺序构造中间件链。
    ///
    /// 链序由蓝本保证（ARC-MIDDLEWARE-001 事实源在 Agent 层工厂）；
    /// 本实现只负责逐槽位构造实例，条件注册（MCP/Workflow/Goal）
    /// 与 Hook 组展开按上下文判断，行为与迁移前
    /// `peri-acp/src/agent/builder.rs` 完全一致。
    fn assemble(
        &self,
        blueprint: &[ChainSlot],
        ctx: &Self::Context,
    ) -> Result<Self::Output, AssemblyError> {
        let mut seen = std::collections::HashSet::new();
        for &slot in blueprint {
            if !seen.insert(slot) {
                return Err(AssemblyError::DuplicateSlot { slot });
            }
        }
        let disabled = &ctx.meta_harness_disabled;
        let plan = AssemblyPlan::new(disabled, ExecutionProfile::Main);
        let selected: Vec<_> = blueprint
            .iter()
            .copied()
            .filter(|slot| plan.contains(*slot))
            .filter(|slot| {
                *slot != ChainSlot::SkillPreload
                    || (seen.contains(&ChainSlot::Skills) && plan.contains(ChainSlot::Skills))
                    || !ctx.preload_skills.is_empty()
            })
            .collect();
        let AssemblyContext {
            cwd: _,
            cancel,
            broker,
            permission_mode,
            model_name,
            auxiliary_model,
            plugin_loaded,
            event_handler,
            child_handler_factory,
            llm_factory,
            system_builder,
            todo_tx,
            goal_controller,
            agent_overrides,
            language,
            shared_tools,
            hook_groups,
            ..
        } = ctx;

        let preparation::ResolvedPorts {
            mcp_pool_concrete,
            mcp_agent_registry,
            tool_search_index_concrete,
            auto_classifier,
        } = preparation::resolve_ports(ctx, &selected)?;

        // AskUser 工具（2026-08-15 拆分后）由链上 HumanInTheLoopMiddleware
        // 的 collect_tools 提供；宿主级 shared_tools 不再注册任何工具。

        // SubAgent middleware（L3 瘦身：只声明工具与发起意图）。
        // [TRAP] SubAgent 复用 main agent 在 session/new 时捕获的 frozen CLAUDE.md/Skills
        // （L3 起由 Agent 层 spawn_subagent 从父 session copy，此处不再透传）；
        // 运行时通道（thread_store / task_manager / bg_event_sender / register /
        // deregister / langfuse_bridge / frozen 回退）统一经 SubagentHost 注入
        // 主 session（builder 侧构造），此处只留工具声明字段。
        // MetaHarness：SubAgentMiddleware 关闭 → 关联构造联动置空
        // （parent_tools 不注入、subagent_mw 槽位 None、链上不注册——禁止半开
        // 状态，设计 §2.5"联动清理"）。
        // 子 agent 生命周期 hook（SubagentStart/Stop）：唯一装配准入下按事件过滤，
        // 经 HookDispatcher 分发（matcher/if/once/async/超时/取消/进程树 owner），
        // 默认非阻断。空组保持空（不造半开接线）。
        let mut subagent: Option<SubAgentMiddleware> = if selected.contains(&ChainSlot::SubAgent) {
            let subagent_lifecycle_hooks = if selected.contains(&ChainSlot::Hook) {
                hook_groups
                    .iter()
                    .flatten()
                    .filter(|hook| {
                        matches!(
                            hook.event,
                            crate::hooks::types::HookEvent::SubagentStart
                                | crate::hooks::types::HookEvent::SubagentStop
                        )
                    })
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            Some(
                SubAgentMiddleware::new(
                    preparation::build_parent_tools(
                        ctx,
                        mcp_pool_concrete
                            .as_ref()
                            .filter(|_| selected.contains(&ChainSlot::Mcp)),
                    ),
                    Some(Arc::clone(event_handler) as Arc<dyn AgentEventHandler>),
                    llm_factory.clone(),
                )
                .with_mcp_agents(mcp_agent_registry.clone(), Arc::clone(broker))
                .with_permission_mode(Some(Arc::clone(permission_mode)))
                .with_mcp_skills(ctx.mcp_skill_registry.clone())
                .with_system_builder(system_builder.clone())
                .with_cancel(cancel.clone())
                .with_parent_messages(Arc::new(RwLock::new(Vec::<BaseMessage>::new())))
                .with_registered_hooks(subagent_lifecycle_hooks),
            )
        } else {
            None
        };
        if let Some(ref mut mw) = subagent {
            if let Some(factory) = child_handler_factory {
                *mw = mw.clone().with_child_handler_factory(Arc::clone(factory));
            }
            // 能力声明：task_manager 可用时注册 AgentResultTool（collect_tools 阶段
            // 尚无 parent session，只能以布尔标记判定）
            // AssemblyContext.task_manager 为必填 Arc（上层已回退为临时实例），
            // 因此恒为可用——AgentResultTool 注册条件与迁移前（SubAgentMiddleware
            // 持 task_manager）生产路径一致。
            mw.set_task_manager_available(true);
        }

        // 直接构造 MiddlewareChain（顺序由 Agent 层 production_blueprint 保证）。
        // 中间件顺序是 [TRAP] 守护契约（禁止重排），详见 docs/code-index/peri-middlewares.md。
        let mut chain = MiddlewareChain::new();
        for slot in selected.iter().copied() {
            match slot {
                // ── MetaHarness（设计 §2.5）：关闭的 middleware 不构造、不进链。
                // 判断先于构造——关闭语义要求构造副作用也不存在。
                // ── 波 4 演进 2：基础系统提示词段持有者（内容载体；渲染走
                // PromptTemplate 段落装配，链序不参与渲染排序——契约 2）──
                ChainSlot::DefaultSystemPrompt => {
                    chain.add(Box::new(DefaultSystemPromptMiddleware::new(
                        agent_overrides.clone(),
                    )));
                }
                ChainSlot::Lang => {
                    chain.add(Box::new(LangMiddleware::new(language.clone())));
                }
                // ── 第一组：上下文注入器（system prompt 段落 / agent 定义 / 插件 / skills） ──
                ChainSlot::AgentsMd => {
                    prompt::add_agents_md(ctx, &mut chain);
                }
                // M6：关闭位与插件来源准入同一常量（`plugin_face_closed`），
                // 装配面不再重复字面量。
                ChainSlot::Plugin => {
                    chain.add(Box::new(PluginMiddleware::new(plugin_loaded.clone())));
                }
                // 构造 SkillsMiddleware：collect_tools 提供统一 skill 协议
                // （SkillTool(skill_name) + DiscoverSkillsTool）；旧 Skill(skill, args)
                // 双协议已按 D3 移除，不再单独注册 SkillToolMiddleware。
                ChainSlot::Skills => {
                    prompt::add_skills(ctx, &mut chain);
                }
                // 主 Agent 的 slash token 自动预载属于宿主技能面；关闭该面时
                // 不装配自动预载，显式声明的子任务名单仍按原契约处理。
                ChainSlot::SkillPreload => {
                    prompt::add_skill_preload(ctx, &mut chain);
                }
                ChainSlot::AtMention => {
                    let reader = Arc::new(crate::workspace_io::McpWorkspaceFileReader::new(
                        mcp_pool_concrete.clone(),
                        Some(ctx.session_id.clone()),
                        disabled,
                    ));
                    chain.add(Box::new(AtMentionMiddleware::new(reader)));
                }
                // 新增：图片附件处理（在 @mention 之后，将 @image <path> 转换为 ContentBlock::Image）
                ChainSlot::Image => {
                    let image = match mcp_pool_concrete.as_ref() {
                        Some(pool) => ImageMiddleware::new().with_mcp_pool(
                            Arc::clone(pool),
                            ctx.session_id.clone(),
                            disabled,
                        ),
                        None => ImageMiddleware::new(),
                    };
                    chain.add(Box::new(image));
                }
                // ── 第二组：工作区观察类注入器 ──
                // v4-part-4 W3-C1：原 Filesystem / Terminal 槽位已删除——7 个文件/终端
                // 工具的唯一提供面是 builtin `workspace` 实例的 bridge（模型面使用原名，
                // 经 McpMiddleware 槽位的 `open_builtin_bridges` 进入链）。
                // v4 wave 4：原 GitWatch 槽位已删除——git ref 变化改由 builtin `workspace`
                // 实例的 `workspace://git/ref` 资源 + MCP 2026-07-28 订阅回传（提醒映射
                // 内置在宿主订阅消费侧），本组只剩留名中间件（ARC-MIDDLEWARE-001）。
                ChainSlot::GitAttribution => {
                    let reader = Arc::new(crate::workspace_io::McpWorkspaceFileReader::new(
                        mcp_pool_concrete.clone(),
                        Some(ctx.session_id.clone()),
                        disabled,
                    ));
                    chain.add(Box::new(GitAttributionMiddleware::new(model_name, reader)));
                }
                // ── 第三组：Todo ──
                ChainSlot::Todo => {
                    chain.add(Box::new(TodoMiddleware::new(todo_tx.clone())));
                }
                // ── 第四组：Hook 中间件（插件 hooks + 自定义 hooks） ──
                // MetaHarness：Hook 关闭 → 全部 hook group 都不构造。
                ChainSlot::Hook => {
                    hooks::add_hooks(ctx, &mut chain, selected.contains(&ChainSlot::Permission));
                }
                // ── 第五组：Permission + AskUser(HITL) + SubAgent（条件中间件） ──
                // PermissionMiddleware = 审批钩子（10_hitl 段落）；新
                // HumanInTheLoopMiddleware = 提问通道（AskUserQuestion 工具 +
                // 12_ask_user 段落），各自独立关闭——关闭提问 → AskUserQuestion
                // 不进链 → 每 turn 本地视图不含（"关闭不掉"修复）。
                ChainSlot::Permission => {
                    chain.add(Box::new(PermissionMiddleware::with_shared_mode(
                        broker.clone(),
                        default_requires_approval,
                        permission_mode.clone(),
                        auto_classifier.clone(),
                    )));
                }
                ChainSlot::AskUser => {
                    chain.add(Box::new(HumanInTheLoopMiddleware::new(broker.clone())));
                }
                // chain 与上层各持一份 SubAgentMiddleware clone：
                // 链中实例负责 collect_tools 提供 SubAgentTool；原实例由上层
                // 注入主 agent 身份（共享 cell，见 set_parent_agent_id）。
                // MetaHarness：SubAgentMiddleware 关闭 → 链上不注册（subagent_mw
                // 槽位在下方联动置 None）。
                ChainSlot::SubAgent => {
                    if let Some(mw) = subagent.as_ref() {
                        let subagent_for_chain = mw.clone();
                        chain.add(Box::new(subagent_for_chain));
                    }
                }
                // ── 第六组：MCP / Workflow / ToolSearch（工具提供器） ──
                // MetaHarness：McpMiddleware 关闭 → 即使 pool 存在也不构造、
                // 不设置 notifier（构造副作用消失）。
                ChainSlot::Mcp => {
                    mcp::add_mcp(
                        ctx,
                        &mut chain,
                        mcp_pool_concrete.as_ref(),
                        !selected.contains(&ChainSlot::SubAgent),
                    );
                }
                // ToolSearch 中间件
                ChainSlot::ToolSearch => {
                    let mode_for_active = Arc::clone(&ctx.coordinator_mode);
                    let allowed: Arc<dyn Fn(&dyn BaseTool) -> bool + Send + Sync> =
                        Arc::new(crate::coordinator::coordinator_tool_allowed);
                    chain.add(Box::new(
                        ToolSearchMiddleware::new(
                            Arc::clone(
                                tool_search_index_concrete
                                    .as_ref()
                                    .expect("selected ToolSearch slot resolved its index"),
                            ),
                            Arc::clone(shared_tools),
                        )
                        .with_face(Arc::new(move || mode_for_active.is_active()), allowed),
                    ));
                }
                // ── 第七组：Goal（辅助诊断） ──
                // MetaHarness：Goal 关闭 → 即使运行条件满足也不构造。
                ChainSlot::Goal => {
                    // goal active 时注入递增紧迫感 steering + 设 block_continue 让 agent 自驱续跑
                    if let Some(controller) = goal_controller {
                        let goal_mw =
                            GoalMiddleware::new(Arc::clone(controller), auxiliary_model.clone());
                        chain.add(Box::new(goal_mw));
                    }
                }
                // ── 第八组：Coordinator（链末过滤） ──
                // Coordinator 必须最后装配，才能看到 ToolSearch / SubAgent 等上游
                // 完成后的最终工具视图。Kanban 已迁为 builtin `kanban` 能力。
                ChainSlot::Coordinator => {
                    let coordinator = CoordinatorMiddleware::new(Arc::clone(&ctx.coordinator_mode))
                        .with_goal_controller(
                            goal_controller
                                .as_ref()
                                .filter(|_| selected.contains(&ChainSlot::Goal))
                                .cloned(),
                        );
                    chain.add(Box::new(coordinator));
                }
            }
        }

        Ok(ChainAssembly {
            chain,
            // MetaHarness：SubAgentMiddleware 关闭 → 槽位联动置空（禁止半开状态）。
            subagent_mw: subagent.map(|mw| Arc::new(mw) as Arc<dyn SubAgentMiddlewarePort>),
        })
    }
}

// 装配触发点收敛：不再提供本层便捷入口。装配一律经 Agent 层 session 工厂的
// `build_middleware_chain`（唯一触发点，ARC-MIDDLEWARE-001）触发，
// 本模块仅保留 trait 实现（`ProductionChainAssembler`）。

/// builtin 实例的 **direct** bridge 提供面（A6 面②/③；IF-D10 面②/③）。
///
/// Web / Artifact 能力由 builtin bridge 以原名存在于 MCP 目录：
/// `build_typed_tool_bridges` 应用注册表声明的 direct（IF-D13），本函数再按
/// 同一份 frozen policy 去掉关闭的 builtin 实例（按 bridge 的来源身份判定，
/// 不能按 server 名误关接管同名 Workspace 的远端 MCP）。
///
/// 只保留 direct：workflow agent 没有 ToolSearch；SubAgent 装配时使用本面
/// 作为初始工具集，在父 Reason 发布时再绑定当前会话的完整静态 MCP 目录。
pub(crate) fn open_builtin_bridges(
    pool: &Arc<crate::mcp::McpClientPool>,
    disabled: &std::collections::HashSet<String>,
    profile: ExecutionProfile,
) -> Vec<Box<dyn BaseTool>> {
    let closed = crate::mcp::builtin::closed_capabilities(disabled);
    crate::mcp::tool_bridge::build_typed_tool_bridges(pool)
        .into_iter()
        .filter(|bridge| {
            let Some(instance) = bridge.builtin_mcp_instance() else {
                return true;
            };
            let capability = if peri_acp_types::builtin_mcp::is_v5_server_name(instance) {
                bridge
                    .mcp_tool_name()
                    .and_then(peri_acp_types::builtin_mcp::capability_of_original_tool)
                    .map(|(capability, _)| capability)
            } else {
                peri_acp_types::builtin_mcp::find(instance)
                    .and_then(|declared| peri_acp_types::builtin_mcp::capability(declared.name))
            };
            capability.is_none_or(|capability| {
                !closed.contains(capability.name) && capability.inherited_in(profile)
            })
        })
        .filter(|bridge| bridge.is_direct())
        .map(|bridge| Box::new(bridge) as Box<dyn BaseTool>)
        .collect()
}
