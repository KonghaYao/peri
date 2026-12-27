use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;

use parking_lot::RwLock;
use peri_acp_types::identity::AgentId;
use tokio_util::sync::CancellationToken;

use crate::agent::events::AgentEventHandler;

use crate::agent::events_v2::EventBus;
use crate::agent::events_v2::EventBusConfig;
use crate::agent::events_v2::EventHandles;
use crate::agent::events_v2::ObserveEvent;
use crate::agent::react::ReactLLM;
use crate::agent::stages::{SharedToolMap, StageContext};
use crate::agent::{CompactConfig, ContextBudget};
use crate::middleware::chain::MiddlewareChain;
use crate::session::tool_catalog::{SessionToolCatalog, ToolFilterPolicy};
use crate::session::{FrozenContext, MessageQueue, Session};
use crate::tools::{BaseTool, DirectToolInvocationResolver, ToolInvocationResolver};
use peri_acp_types::identity::AttemptId;

#[cfg(test)]
#[path = "session_wait_test.rs"]
mod session_wait_tests;

// ─── v2 桥接（自 peri-middlewares/src/subagent/v2_bridge.rs 迁移） ──────────

/// SubAgent v2 上下文产物
pub struct V2SubagentContext {
    /// v2 StageContext（传给 run_react_loop）
    pub context: StageContext,
    /// v2 Session（调用方持有以读取 transcript）
    pub session: Arc<Session>,
    /// EventBus 消费端（调用方 spawn forwarder 用）
    pub event_handles: EventHandles,
    /// 统一后的 subagent 身份键（= child_thread_id 的 AgentId 形式）
    pub agent_id: AgentId,
    /// EventBus 生产端（补发 SubagentStart/Stop 等 ObserveEvent 用）
    pub event_bus: Arc<EventBus>,
}

/// 从 `child_thread_id`（UUID v7 字符串）解析统一身份键 `AgentId`（C1）。
///
/// 身份契约：`child_thread_id`、subagent session `AgentId`、`instance_id`、
/// forwarder `source_agent_id`、事件 `agent_id` 收敛为同一 UUID。
#[must_use]
pub fn agent_id_from_child_thread(child_thread_id: &str) -> AgentId {
    AgentId::from_uuid(
        uuid::Uuid::parse_str(child_thread_id)
            .expect("child_thread_id 由 Uuid::now_v7() 生成，必为合法 UUID"),
    )
}

/// 构造 v2 `SubagentStart` 事件（发射语义单一事实源）。
///
/// `agent_id` 为父视角归属身份：`parent_agent_id` 未注入（/bg、测试路径）时以
/// `child_agent_id` 占位——v1 协议化映射（`observe_event_to_executor`）不消费
/// 该字段，仅 v2 emit（Langfuse tracer 归属）需要真实父身份。
///
/// `parent_tool_call_id` 为发起本次子 agent 的父 Agent 工具调用 id（父侧
/// `ToolContext.tool_call_id`）；当前 invocation_id 不用于卡片配对。
pub(crate) fn build_subagent_start_v2(
    attempt_id: AttemptId,
    parent_agent_id: Option<AgentId>,
    child_agent_id: AgentId,
    agent_name: &str,
    is_background: bool,
    parent_tool_call_id: Option<String>,
) -> ObserveEvent {
    ObserveEvent::SubagentStart {
        attempt_id,
        agent_id: parent_agent_id.unwrap_or(child_agent_id),
        child_agent_id,
        agent_name: agent_name.to_string(),
        is_background,
        parent_tool_call_id,
    }
}

/// 经 child EventBus 发射 v2 `SubagentStart`（C2）。
///
/// `parent_agent_id` 为 None（未注入/测试路径）时不 emit，仅 tracing warn——
/// 防脏数据：缺父身份的事件会让 tracer 无法归属，宁可走 incomplete 分支。
/// （v1 协议化直发不依赖本函数：`forward_subagent_start_v1` 独立于父身份。）
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_subagent_start_v2(
    event_bus: &Arc<EventBus>,
    attempt_id: AttemptId,
    parent_agent_id: Option<AgentId>,
    child_agent_id: AgentId,
    agent_name: &str,
    is_background: bool,
    parent_tool_call_id: Option<String>,
) {
    if parent_agent_id.is_none() {
        tracing::warn!(
            target: "langfuse::subagent",
            child_agent_id = %child_agent_id,
            agent_name,
            "parent_agent_id 未注入，跳过 v2 SubagentStart emit（防脏数据）"
        );
        return;
    }
    event_bus.emit_observe(build_subagent_start_v2(
        attempt_id,
        parent_agent_id,
        child_agent_id,
        agent_name,
        is_background,
        parent_tool_call_id,
    ));
}

/// 构造 v2 `SubagentStop` 事件（发射语义单一事实源）。占位规则同
/// [`build_subagent_start_v2`]。
pub(crate) fn build_subagent_stop_v2(
    attempt_id: AttemptId,
    parent_agent_id: Option<AgentId>,
    child_agent_id: AgentId,
    agent_name: &str,
    result: &str,
    is_error: bool,
) -> ObserveEvent {
    build_subagent_stop_v2_with_failure(
        attempt_id,
        parent_agent_id,
        child_agent_id,
        agent_name,
        result,
        is_error,
        None,
    )
}

pub(crate) fn build_subagent_stop_v2_with_failure(
    attempt_id: AttemptId,
    parent_agent_id: Option<AgentId>,
    child_agent_id: AgentId,
    agent_name: &str,
    result: &str,
    is_error: bool,
    subagent_failure: Option<peri_acp_types::error::SafeSubagentFailure>,
) -> ObserveEvent {
    ObserveEvent::SubagentStop {
        attempt_id,
        agent_id: parent_agent_id.unwrap_or(child_agent_id),
        child_agent_id,
        agent_name: agent_name.to_string(),
        result: result.to_string(),
        is_error,
        subagent_failure,
    }
}

pub(crate) struct SubagentStopV2Input<'stop> {
    pub(crate) attempt_id: AttemptId,
    pub(crate) parent_agent_id: Option<AgentId>,
    pub(crate) child_agent_id: AgentId,
    pub(crate) agent_name: &'stop str,
    pub(crate) result: &'stop str,
    pub(crate) is_error: bool,
    pub(crate) subagent_failure: Option<peri_acp_types::error::SafeSubagentFailure>,
}

pub(crate) fn emit_subagent_stop_v2_with_failure(
    event_bus: &Arc<EventBus>,
    input: SubagentStopV2Input<'_>,
) {
    let SubagentStopV2Input {
        attempt_id,
        parent_agent_id,
        child_agent_id,
        agent_name,
        result,
        is_error,
        subagent_failure,
    } = input;
    if parent_agent_id.is_none() {
        tracing::warn!(
            target: "langfuse::subagent",
            child_agent_id = %child_agent_id,
            agent_name,
            "parent_agent_id 未注入，跳过 v2 SubagentStop emit（防脏数据）"
        );
        return;
    }
    event_bus.emit_observe(build_subagent_stop_v2_with_failure(
        attempt_id,
        parent_agent_id,
        child_agent_id,
        agent_name,
        result,
        is_error,
        subagent_failure,
    ));
}

// ─── v1 协议化载体直发（发射侧同步映射） ───────────────────────────────────
//
// v1 `ExecutorEvent` 中间态已退役（`2026-07-18-executor-event-retirement.md`）：
// SubagentStart/Stop 的发射语义单一事实源为 v2 事件构造，v1 仅作 ACP 协议化
// 载体——经 `peri-acp-types::event_v2::observe_event_to_executor`（协议序列化面
// 保留的最小映射）同步映射后直发父 handler / bg 泵。同步直发（非 forwarder
// 异步转发）保证 Started/Stopped 与 BackgroundTaskCompleted 的顺序契约；
// 转发器（`subagent_event_forwarder`）对 v2 SubagentStart/Stop 保持过滤（防双发）。

/// v1 协议化直发 `SubagentStarted`（从 v2 事件同步映射）。
///
/// `handler` 为 None（无父 handler / 无 bg 通道）时静默跳过。
pub(super) fn forward_subagent_start_v1(
    handler: Option<&Arc<dyn AgentEventHandler>>,
    ev: ObserveEvent,
) {
    let Some(h) = handler else { return };
    // SubagentStarted 无 source_agent_id 字段（TUI 按 instance_id 配对），
    // 无需 set_source_agent_id；instance_id 由 child_agent_id 身份透传（C1）。
    if let Some(exec_ev) = crate::agent::events_v2::observe_event_to_executor(ev) {
        h.on_event(exec_ev);
    }
}

/// v1 协议化直发 `SubagentStopped`（从 v2 事件同步映射）。语义同
/// [`forward_subagent_start_v1`]。
pub(super) fn forward_subagent_stop_v1(
    handler: Option<&Arc<dyn AgentEventHandler>>,
    ev: ObserveEvent,
) {
    let Some(h) = handler else { return };
    if let Some(exec_ev) = crate::agent::events_v2::observe_event_to_executor(ev) {
        h.on_event(exec_ev);
    }
}

/// 构造 SubAgent v2 上下文（自 `build_v2_subagent_context` 迁移；
/// `tool_invocation_resolver` 参数化避免 Agent 层反向依赖 middlewares）。
///
/// `session` 为调用方预创建的子 session（transcript 已绑定持久化、已注入
/// parent_messages / system_prompt）；None 时内部自建（测试/工具直调路径兜底，
/// 无持久化）。
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn build_v2_subagent_context(
    session: Option<Arc<Session>>,
    llm: Box<dyn ReactLLM + Send + Sync>,
    chain: Arc<MiddlewareChain>,
    tools: Vec<Arc<dyn BaseTool>>,
    tool_filter: crate::session::tool_catalog::ToolFilter,
    session_mcp_catalog: Option<Arc<dyn peri_acp_types::ports::SessionMcpCatalogPort>>,
    cwd: &str,
    cancel_token: CancellationToken,
    tool_invocation_resolver: Option<Arc<dyn ToolInvocationResolver>>,
    compact_config: Option<CompactConfig>,
    context_budget: Option<ContextBudget>,
    compact_llm: Option<Arc<dyn peri_model::Model>>,
    agent_id: Option<AgentId>,
) -> V2SubagentContext {
    let session = match session {
        Some(s) => s,
        None => {
            let cwd_arc: Arc<str> = Arc::from(cwd);
            let frozen = FrozenContext::builder().build();
            let cancel_arc = Arc::new(cancel_token);
            // 自建兜底：独立 MessageQueue，无持久化
            let queue = MessageQueue::new();
            Session::new_with_cancel_and_queue(cwd_arc, frozen, None, cancel_arc, queue)
        }
    };

    let host = session.subagent_host();
    let turn = session.start_attempt();
    let transcript = session.transcript();
    let queue_clone = session.queue().clone();
    let async_compact = session
        .effective_frozen()
        .beta_flags
        .is_enabled(peri_acp_types::beta_flags::ASYNC_COMPACT_V1);

    // 独立构造入口也以 Session 的冻结关闭集为准，不能依赖 factory 的预过滤。
    let disabled = session
        .effective_frozen()
        .meta_harness
        .disabled_middlewares
        .clone();
    let plan = peri_acp_types::meta_harness::AssemblyPlan::new(
        &disabled,
        peri_acp_types::meta_harness::ExecutionProfile::Child,
    );
    let mcp_enabled = plan.contains(peri_acp_types::meta_harness::ChainSlot::Mcp);
    let tool_filter = ToolFilterPolicy::with_mcp_policy(
        disabled,
        tool_filter,
        peri_acp_types::meta_harness::ExecutionProfile::Child,
    );

    // 先过滤再合并，关闭的旧 MCP 候选不得占用合法 core 工具的名字。
    let mut tools_map: std::collections::BTreeMap<String, Arc<dyn BaseTool>> =
        std::collections::BTreeMap::new();
    let tool_items = tools.into_iter().filter(|tool| tool_filter(tool.as_ref()));
    for tool in tool_items {
        tools_map.insert(tool.name().to_string(), tool);
    }
    for tool in chain.collect_tools(cwd) {
        let tool: Arc<dyn BaseTool> = Arc::from(tool);
        if !tool_filter(tool.as_ref()) {
            continue;
        }
        if let Some(winner) = tools_map.values().find(|existing| {
            crate::session::tool_catalog::tool_names_conflict(existing.as_ref(), tool.as_ref())
        }) {
            crate::session::tool_catalog::warn_tool_collision(winner.as_ref(), tool.as_ref());
            continue;
        }
        tools_map.insert(tool.name().to_string(), tool);
    }
    let tool_catalog = Arc::new(SessionToolCatalog::with_filter(
        tools_map,
        mcp_enabled.then_some(session_mcp_catalog).flatten(),
        tool_filter,
    ));
    let combined_shared_tools: SharedToolMap =
        Arc::new(RwLock::new(tool_catalog.snapshot().tool_map()));

    let (event_bus, event_handles) = EventBus::new(EventBusConfig::default());
    let event_bus_arc: Arc<EventBus> = Arc::new(event_bus);

    // 身份键统一（C1）：child_thread_id → AgentId；None（测试路径）内部生成。
    let resolved_agent_id = agent_id.unwrap_or_default();

    let mut session_values = std::collections::HashMap::new();
    if let Some(session_id) = &session.store().thread_id {
        session_values.insert("session_id".into(), session_id.clone());
    }
    let session_context = Arc::new(RwLock::new(session_values));
    let v2_llm: Arc<dyn ReactLLM + Send + Sync> = Arc::from(llm);

    let mut builder = StageContext::builder(turn, transcript, queue_clone)
        .with_agent_id(resolved_agent_id)
        .with_async_result_mailbox(session.async_result_mailbox())
        .with_compact_exposure(session.compact_exposure())
        .with_pending_compact(session.pending_compact())
        .with_llm(v2_llm)
        .with_tools(combined_shared_tools)
        .with_tool_catalog(tool_catalog)
        .with_tool_invocation_resolver(tool_invocation_resolver.unwrap_or_else(|| {
            Arc::new(DirectToolInvocationResolver) as Arc<dyn ToolInvocationResolver>
        }))
        .with_middleware_chain(chain)
        .with_event_bus(Arc::clone(&event_bus_arc))
        .with_session_context(session_context);

    if let Some(manager) = host.and_then(|host| host.task_manager.clone()) {
        let wait = crate::agent::async_tasks::handoff::BoundedWait::new(
            crate::agent::async_tasks::handoff::handoff_max_wait(),
        );
        builder = builder
            .with_task_manager(manager.clone())
            .with_idle_waiting()
            .with_idle_registry(manager.registry().subscribe_activity())
            .with_idle_should_wait({
                let manager = Arc::clone(&manager);
                let wait = Arc::clone(&wait);
                Arc::new(move || wait.should_wait(manager.active_count() > 0))
            })
            .with_handoff_deadline({
                let wait = Arc::clone(&wait);
                Arc::new(move || wait.deadline())
            })
            .with_pending_handoff(Arc::new(move || {
                if !wait.take_due() {
                    return None;
                }
                let tasks = manager.pending_handoff_tasks();
                (!tasks.is_empty()).then(|| {
                    crate::agent::async_tasks::handoff::PendingHandoff::bounded_wait(
                        tasks,
                        wait.waited(),
                    )
                })
            }));
    }

    if let Some(budget) = context_budget {
        builder = builder.with_context_budget(budget);
    }
    if let Some(cc) = compact_config {
        builder = builder.with_compact_config(cc);
    }
    builder = builder.with_async_compact(async_compact);
    if let Some(llm) = compact_llm {
        builder = builder.with_compact_llm(llm);
    }
    // system_prompt 由 spawn_subagent 以 BaseMessage::System 注入 transcript
    //（StageContext.system_prompt 为死字段，不写入）。

    let context = builder.build();

    V2SubagentContext {
        context,
        session,
        event_handles,
        agent_id: resolved_agent_id,
        event_bus: event_bus_arc,
    }
}

/// SubAgent v2 上下文构建器（3.0 批 2 注入面）。
///
/// `build_v2_subagent_context` 的 trait 封装：ACP workflow agent 等协议面
/// 经装配注入本 trait 调用（不直接引用本层实现），默认实现即委托
/// [`build_v2_subagent_context`]（[`DefaultSubagentV2ContextBuilder`]）。
#[allow(clippy::too_many_arguments)]
pub trait SubagentV2ContextBuilder: Send + Sync {
    /// 构造 SubAgent v2 上下文（参数与 [`build_v2_subagent_context`] 一致）。
    #[must_use]
    fn build(
        &self,
        session: Option<Arc<Session>>,
        llm: Box<dyn ReactLLM + Send + Sync>,
        chain: Arc<MiddlewareChain>,
        tools: Vec<Arc<dyn BaseTool>>,
        cwd: &str,
        cancel_token: CancellationToken,
        tool_invocation_resolver: Option<Arc<dyn ToolInvocationResolver>>,
        compact_config: Option<CompactConfig>,
        context_budget: Option<ContextBudget>,
        compact_llm: Option<Arc<dyn peri_model::Model>>,
        agent_id: Option<AgentId>,
    ) -> V2SubagentContext;
}

/// [`SubagentV2ContextBuilder`] 的默认实现：委托 [`build_v2_subagent_context`]。
#[derive(Debug)]
pub struct DefaultSubagentV2ContextBuilder;

#[allow(clippy::too_many_arguments)]
impl SubagentV2ContextBuilder for DefaultSubagentV2ContextBuilder {
    fn build(
        &self,
        session: Option<Arc<Session>>,
        llm: Box<dyn ReactLLM + Send + Sync>,
        chain: Arc<MiddlewareChain>,
        tools: Vec<Arc<dyn BaseTool>>,
        cwd: &str,
        cancel_token: CancellationToken,
        tool_invocation_resolver: Option<Arc<dyn ToolInvocationResolver>>,
        compact_config: Option<CompactConfig>,
        context_budget: Option<ContextBudget>,
        compact_llm: Option<Arc<dyn peri_model::Model>>,
        agent_id: Option<AgentId>,
    ) -> V2SubagentContext {
        build_v2_subagent_context(
            session,
            llm,
            chain,
            tools,
            Arc::new(|_| true),
            None,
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

impl Debug for V2SubagentContext {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("V2SubagentContext")
            .finish_non_exhaustive()
    }
}
