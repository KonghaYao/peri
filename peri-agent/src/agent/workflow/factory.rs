//! Workflow agent 装配注入端口（p1-wa 收口）。
//!
//! §0 边 8（Agent 禁入 Middleware）：workflow agent 执行体（`agent.rs`）所需的
//! 中间件链 / 工具列表 / tool resolver 装配全部经本端口参数化，
//! 由实现方（`peri-middlewares`，§0 Middleware → Agent 声明边）构造具体实例，
//! ACP 宿主装配点（`assemble.rs` / `stdio/init.rs`，经 TUI 部署装配点注入）
//! 负责把实现 upcast 为端口后注入 [`crate::agent::workflow::WorkflowAgentContext`]。
//!
//! 参照既有 `TaskManager`（`peri-acp-types::tasks`）/ `MiddlewareChainAssembler`
//! （`crate::session::factory`）注入先例：本模块只声明端口，不持有实现。

use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;

use peri_acp_types::agents::AgentOverrides;

use crate::middleware::r#trait::Middleware;
use crate::tools::{BaseTool, ToolInvocationResolver};

use crate::agent::workflow::agent::WorkflowAgentContext;

/// 单次 workflow run 生效的冻结视图（启动时从最新已发布快照或初始字段定格）。
///
/// 渲染闭包只消费本视图；run 启动后父会话刷新不影响已有 run。
#[derive(Clone)]
pub struct WorkflowFrozenView {
    pub claude_md: Option<String>,
    pub claude_local_md: Option<String>,
    pub skill_summary: Option<String>,
    pub date: Option<String>,
    pub language: Option<String>,
    pub meta_harness_disabled: std::collections::HashSet<String>,
    pub meta_harness: peri_acp_types::meta_harness::MetaHarnessState,
    pub runtime_env: Option<peri_acp_types::frozen::FrozenRuntimeEnv>,
    pub beta_flags: peri_acp_types::beta_flags::BetaFlags,
    pub external_instructions: Option<Arc<str>>,
    pub environment_prompt: Option<Arc<str>>,
    pub legacy_embedded_instructions: bool,
}

impl WorkflowFrozenView {
    /// 从完整冻结快照投影单次 run 渲染所需的全部输入。
    #[must_use]
    pub fn from_snapshot(snapshot: &crate::session::exec::executor::FrozenSessionData) -> Self {
        let frozen = snapshot.v2_frozen();
        Self {
            claude_md: snapshot.claude_md().map(str::to_string),
            claude_local_md: snapshot.claude_local_md().map(str::to_string),
            skill_summary: snapshot.skill_summary().map(str::to_string),
            date: Some(snapshot.date().to_string()),
            language: snapshot.language().map(str::to_string),
            meta_harness_disabled: frozen.meta_harness.disabled_middlewares.clone(),
            meta_harness: frozen.meta_harness.clone(),
            runtime_env: frozen.runtime_env.clone(),
            beta_flags: frozen.beta_flags.clone(),
            external_instructions: frozen.external_instructions.clone(),
            environment_prompt: frozen.environment_prompt.clone(),
            legacy_embedded_instructions: frozen.legacy_embedded_instructions,
        }
    }
}

/// Workflow agent 从 `agentType` 解析出的 subagent 定义投影。
///
/// 解析、文件优先级和工具实例化保留在 `peri-middlewares`；本结构只携带 Agent
/// 执行单元需要的无行为数据，避免反向依赖 Middleware。
#[derive(Debug, Clone, Default)]
pub struct WorkflowAgentDefinition {
    /// agent.md 指定的模型档位；`None` / `inherit` 表示继承 workflow 请求。
    pub model: Option<String>,
    /// `tools` 的显式白名单。`None` 表示继承 workflow 的基础工具；Some(empty)
    /// 表示严格零工具边界。
    pub allowed_tools: Option<Vec<String>>,
    /// 在白名单/继承结果上继续移除的工具。
    pub disallowed_tools: Vec<String>,
    /// agent.md 声明、需要预加载的 skills。
    pub skill_names: Vec<String>,
    /// agent.md 的 ReAct 最大轮数；0 表示使用默认值。
    pub max_iterations: usize,
    /// agent.md 对标准 subagent prompt 的 persona/tone/proactiveness 覆盖。
    pub prompt_overrides: Option<AgentOverrides>,
}

/// Workflow agent 中间件/工具装配端口。
///
/// `peri-middlewares` 实现（`assembly::WorkflowAgentMiddlewareFactory`）；
/// 方法面 = workflow agent 执行体所需的全部中间件/工具装配，返回类型一律为
/// Agent 层/契约层类型（实现方经 re-export 构造，不产生 ACP/Middleware 依赖）。
///
/// W5：`resolve_agent_definition` 改为异步——Agent 定义的唯一来源是 MCP
/// `resources/read`（builtin `workspace` 实例的 `agent://…/agent.md`），正文
/// 读取是异步 I/O，不允许 `block_on`（ARC-MIDDLEWARE-CAPABILITY-001）。
#[async_trait::async_trait]
pub trait WorkflowAgentFactory: Send + Sync {
    fn mcp_pool(&self) -> Option<Arc<dyn peri_acp_types::ports::McpPoolPort>> {
        None
    }

    /// 按普通 subagent 的同一优先级（E13 project → builtin → plugin）解析
    /// `agentType`（本地来源经 builtin `workspace` 实例的资源面读取）。
    async fn resolve_agent_definition(
        &self,
        agent_type: &str,
        cwd: &str,
    ) -> Result<WorkflowAgentDefinition, String>;

    /// 装配 workflow agent 工具列表（filesystem / terminal / web / skills tools；
    /// 仅 project-level skills，与迁移前行为一致）。
    ///
    /// `disabled` 为装配期关闭的 middleware 名集合（源自父会话冻结状态
    /// `WorkflowAgentContext::meta_harness_disabled`，设计 §2.5）——关闭的
    /// middleware 连坐，其工具不进入列表。
    /// `mcp_skill_registry` = 会话级 MCP skill registry（W4b/F4）：workflow agent
    /// 的技能目录与正文只来自它（本地扫描已删除，J5）；None = 未装配技能面，
    /// 技能工具为空，不回落磁盘。
    #[must_use]
    fn build_tools(
        &self,
        cwd: &str,
        disabled: &std::collections::HashSet<String>,
        execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
        mcp_skill_registry: Option<Arc<peri_acp_types::mcp_skills::McpSkillRegistry>>,
    ) -> Vec<Box<dyn BaseTool>>;

    /// 装配 workflow agent 中间件链（frozen CLAUDE.md / skills summary / HITL
    /// broker+permission_mode 语义自 `ctx` 读取；`frozen` 为本次 run 生效的
    /// 冻结字段；`model_name` 供 GitAttribution 使用——alias 解析后的有效模型名）。
    #[must_use]
    fn build_middlewares(
        &self,
        ctx: &WorkflowAgentContext,
        frozen: &WorkflowFrozenView,
        model_name: &str,
        skill_names: &[String],
        execution_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
    ) -> Vec<Box<dyn Middleware>>;

    /// 构造 tool invocation resolver（迁移前语义 =
    /// `ExecuteExtraToolResolver::default()`）。
    #[must_use]
    fn build_tool_resolver(&self) -> Arc<dyn ToolInvocationResolver>;
}

/// Workflow agent 模型构造产物：模型实例 + 有效模型名（GitAttribution 装配用，
/// 语义同迁移前 `effective_provider.model_name()`）。
pub struct WorkflowModel {
    pub model: Arc<dyn peri_model::Model>,
    pub model_name: String,
    /// 请求的模型档位（alias，如 sonnet/haiku）；请求参数是合法 alias 且
    /// 解析成功时有值，否则 None。TUI 面板显示档位而非解析后的真实模型名。
    pub tier: Option<String>,
}

/// Workflow agent 模型工厂（ACP 宿主构造：alias 解析 + `maxTokens` 覆盖 + retry
/// observer 烘焙 + AgentPool 缓存；`peri-agent` 侧不持有 provider 实现）。
///
/// 参数依次为有效模型选择（None = provider 默认）、本次调用的输出 token 上限
/// （None = profile/provider 默认）和 retry observer。每次调用返回新实例——compact
/// 与 base 各持一份，与迁移前 `create_executor` 行为一致。
pub type WorkflowModelFactory = Arc<
    dyn Fn(Option<&str>, Option<u32>, Arc<dyn peri_model::RetryObserver>) -> WorkflowModel
        + Send
        + Sync,
>;

use peri_acp_types::skills::SkillToolAccess;

/// Workflow agent 的 subagent prompt 渲染端口。
///
/// agent type 指定时使用其 `agent.md` overrides 渲染；无 agent type 时继续使用
/// session 冻结的默认 subagent prompt。
pub type WorkflowAgentPromptBuilder = Arc<
    dyn Fn(Option<&AgentOverrides>, &WorkflowFrozenView, &str, SkillToolAccess) -> String
        + Send
        + Sync,
>;

/// Workflow agent system prompt fallback 渲染闭包（ACP 宿主构造：`PromptTemplate`
/// 渲染面；参数 = 本次 run 冻结视图 / cwd / skill access）。
///
/// 仅 `WorkflowAgentContext.system_prompt = None` 时调用（workflow 链不注册
/// WorkflowTool，fallback 渲染关闭 workflow section——P2-2026-08-02）。
pub type WorkflowSystemPromptFallback =
    Arc<dyn Fn(&WorkflowFrozenView, &str, SkillToolAccess) -> String + Send + Sync>;

/// Workflow agent 事件发射钩子（ACP 宿主构造：`Controller::publish_event` 适配；
/// 事件三层化统一出口，与主 executor 同一发射路径）。
pub type WorkflowPublishHook = Arc<
    dyn Fn(&str, &peri_acp_types::runtime::UnstampedEvent, &peri_acp_types::event::ExecutorEvent)
        + Send
        + Sync,
>;

impl Debug for WorkflowModel {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkflowModel")
            .field("model_name", &self.model_name)
            .field("tier_present", &self.tier.is_some())
            .finish_non_exhaustive()
    }
}
