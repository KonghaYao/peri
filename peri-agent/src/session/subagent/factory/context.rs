//! Shared child-session construction with frozen data and independent queue.
//! History ownership and first-run versus resume injection remain caller decisions.

use peri_acp_types::identity::AgentId;
use peri_acp_types::store::{InheritedContext, PersistedPayload};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::agent::{CompactConfig, ContextBudget};
use crate::session::subagent::types::{
    SubagentChainAssembler, SubagentChainContext, SubagentHost, SubagentLlmSource,
};

use crate::session::subagent::v2_bridge::V2SubagentContext;
use crate::session::tool_catalog::ToolFilterPolicy;
use crate::session::{FrozenContext, MessageQueue, Session};
use crate::tools::{BaseTool, ToolInvocationResolver};
use peri_acp_types::session_resources::SessionResources;

// ─── 共享 session 构造（spawn / resume 共用，D1） ───────────────────────────

/// 构造子 session + 链装配 + v2_ctx（[`super::spawn::spawn_subagent_impl`] 与
/// [`super::resume::resume_subagent_impl`] 共用的装配块）。
///
/// - session 以 `child_thread_id` 为 thread_id（subagent 必有持久化 thread；
///   thread_id = agent_id）；
/// - transcript 先装载只读 inherited snapshot、再装载当前 thread own history，
///   恢复各自 flags 后绑定持久化；装载不发送 append，避免跨 thread 的原 ID 写入；
/// - 链装配（skill_names / frozen 注入链上下文；链序由 assembler 实现方保持）；
/// - `build_v2_subagent_context` 构造 StageContext。
///
/// 父身份解析与消息注入（parent_messages / system_prompt / prompt）差异
/// 留在调用方；冻结快照与取消 token 的共享派生由本模块集中实现。
#[allow(clippy::too_many_arguments)]
pub(super) async fn build_subagent_session_v2(
    cwd: String,
    frozen: FrozenContext,
    cancel_token: CancellationToken,
    child_thread_id: String,
    parent_host: Option<Arc<SubagentHost>>,
    session_resources: Option<Arc<dyn SessionResources>>,
    inherited: InheritedContext,
    own: Vec<PersistedPayload>,
    llm: SubagentLlmSource,
    chain_assembler: Arc<dyn SubagentChainAssembler>,
    tools: Vec<Arc<dyn BaseTool>>,
    tool_filter: crate::session::tool_catalog::ToolFilter,
    session_mcp_catalog: Option<Arc<dyn peri_acp_types::ports::SessionMcpCatalogPort>>,
    skill_names: Vec<String>,
    frozen_claude_md: Option<String>,
    frozen_claude_local_md: Option<String>,
    frozen_skill_summary: Option<String>,
    tool_invocation_resolver: Option<Arc<dyn ToolInvocationResolver>>,
    compact_config: Option<CompactConfig>,
    context_budget: Option<ContextBudget>,
    compact_llm: Option<Arc<dyn peri_model::Model>>,
    agent_id: Option<AgentId>,
    persisted_identity: Option<crate::messages::MessageId>,
) -> Result<(Arc<Session>, V2SubagentContext), Box<dyn std::error::Error + Send + Sync>> {
    // 子身份（H1/M3）：唯一事实源 = 子 FrozenContext.system_prompt（子能力投影
    // 后的身份字节）。装配不重新探测、不复制父字节——父字节在 spawn/resume/cold
    // 三处入口就已换成子身份投影。
    let identity_system = frozen.system_prompt.to_string();
    let external_instructions = frozen.external_instructions.clone();
    let legacy_embedded_instructions = frozen.legacy_embedded_instructions;
    let cancel_arc: Arc<CancellationToken> = Arc::new(cancel_token.clone());
    let mut host = parent_host.as_deref().cloned().unwrap_or_default();
    let parent_manager = host.task_manager.clone();
    let existing_owner = parent_manager
        .as_ref()
        .and_then(|manager| manager.child_owner(&child_thread_id));
    let binding = existing_owner
        .as_ref()
        .map(|owner| {
            let inbox = peri_acp_types::session::SessionInbox::new(Arc::new(owner.queue.clone()));
            (
                inbox.handle(),
                owner.queue.clone(),
                owner.manager.clone() as Arc<dyn peri_acp_types::tasks::TaskManager>,
            )
        })
        .or_else(|| {
            host.mcp_pool
                .as_ref()
                .and_then(|pool| pool.agent_session_binding(&child_thread_id))
        });
    let queue = binding
        .as_ref()
        .map(|(_, queue, _)| queue.clone())
        // 没有可复用的既有绑定（冷恢复 / 首次 spawn）时按子 thread 绑定真实资源；
        // 内存后端会让 Receive 只写热态而不落历史（`docs/design/14-thread-mq.md`「收件人与责任」）。
        .unwrap_or_else(|| match &session_resources {
            Some(resources) => MessageQueue::bind(Arc::clone(resources), child_thread_id.clone()),
            None => MessageQueue::new(),
        });
    let session = Session::new_with_cancel_and_queue(
        Arc::from(cwd.as_str()),
        frozen,
        Some(child_thread_id.clone()),
        cancel_arc,
        queue,
    );
    session.set_frozen_local_md(frozen_claude_local_md.clone().map(Arc::from));
    host.session_resources = session_resources.clone();
    host.close_state = Arc::default();
    host.task_manager = Some(match binding {
        Some((_, _, manager)) => {
            let manager: Arc<dyn std::any::Any + Send + Sync> = manager;
            Arc::downcast::<crate::agent::async_tasks::TaskManager>(manager)
                .map_err(|_| "subagent session task directory has incompatible manager")?
        }
        None => Arc::new(crate::agent::async_tasks::TaskManager::new()),
    });
    host.child_owner = match existing_owner {
        Some(owner) => Some(owner),
        None => match &host.task_manager {
            Some(manager) => {
                let parent_id = host
                    .parent_thread_id
                    .clone()
                    .unwrap_or_else(|| child_thread_id.clone());
                let owner = crate::session::subagent::resource_owner::ParkedChildOwner::new(
                    child_thread_id.clone(),
                    parent_id,
                    manager.clone(),
                    session.queue().clone(),
                    session_resources.clone(),
                    host.mcp_pool.as_ref().map(Arc::downgrade),
                );
                // 父宿主可寻址即登记；嵌入/无父路径仍由 child host 自身持有 owner，
                // 关闭时可取消资源并显式报告缺失的 canonical 能力。
                if let Some(parent) = &parent_manager {
                    parent.register_child_owner(owner.clone())?;
                }
                Some(owner)
            }
            None => None,
        },
    };
    // 同一 child 的当前进程结果责任随资源 owner 保留，不与父会话共享。
    let mailbox = host
        .child_owner
        .as_ref()
        .map(|owner| Arc::clone(&owner.mailbox))
        .unwrap_or_else(|| {
            Arc::new(
                crate::session::async_result_mailbox::AsyncResultMailbox::new(
                    child_thread_id.clone(),
                    child_thread_id.clone(),
                ),
            )
        });
    session.set_async_result_mailbox(mailbox);
    host.parent_thread_id = Some(child_thread_id.clone());
    host.completion_target = Some(child_thread_id.clone());
    host.on_bg_complete = Some(crate::session::bg_complete::task_bg_complete_callback(
        crate::agent::async_tasks::delivery::SessionTerminalDelivery::for_queue_with_mailbox(
            session.queue().clone(),
            session.async_result_mailbox(),
        ),
    ));
    if let (Some(pool), Some(manager)) = (&host.mcp_pool, &host.task_manager) {
        let inbox = peri_acp_types::session::SessionInbox::new(Arc::new(session.queue().clone()));
        pool.bind_agent_session(
            &child_thread_id,
            inbox.handle(),
            session.queue().clone(),
            manager.clone(),
        );
    }

    // transcript 绑定（ancestor 先于 with_persistence，顺序不可反）
    {
        let transcript_arc = session.transcript();
        let mut transcript = transcript_arc.write();
        let old = std::mem::take(&mut *transcript);
        let mut with_ancestor = old
            .with_ancestor_payloads(inherited.payloads)
            .with_own_payloads(own);
        with_ancestor.set_flags_batch(inherited.flags);
        *transcript = match session_resources {
            Some(ref store) => {
                with_ancestor.with_persistence(Arc::clone(store), child_thread_id.clone())
            }
            None => with_ancestor,
        };
    }

    if let Some(owner) = &host.child_owner {
        let writer = session.transcript().read().persist_tx_handle();
        owner.set_writer(writer);
    }
    session.set_subagent_host(host);

    // 子链装配（frozen 数据注入链上下文；链序由 assembler 实现方保持）。
    // meta_harness_disabled 从 frozen 状态投影（spawn/resume 两条路径都复制
    // 父 meta_harness，子链独立装配必须同样过滤——设计 §2.5）。
    let chain = chain_assembler.assemble(&SubagentChainContext {
        cwd: cwd.clone(),
        skill_names,
        frozen_claude_md,
        frozen_claude_local_md,
        frozen_skill_summary,
        meta_harness_disabled: session
            .store()
            .frozen
            .meta_harness
            .disabled_middlewares
            .clone(),
        // Filled by the middlewares-side `SessionBoundAssembler` from the
        // `SubAgentTool` that owns this spawn. The agent layer itself has no
        // broker/permission facts and must not invent them.
        permission_mode: None,
        interaction_broker: None,
    });

    // H1：bridge 在有子链的一方装配——base system = 子身份投影；动态后缀由
    // 每次 ModelRequest 同步读取 `chain.collect_prompt_contributions()`
    // （与主链同一语义：before_agent 之后收集，不提前拍快照）。
    // `Prebuilt`（嵌入/测试已装配 ReactLLM）原样透传。
    let chain = Arc::new(chain);
    session.bind_live_frozen(chain.live_snapshot());
    let contribution_chain = Arc::clone(&chain);
    let llm = llm.with_session_id(child_thread_id.clone()).into_react_llm(
        &identity_system,
        external_instructions,
        session.store().frozen.environment_prompt.clone(),
        legacy_embedded_instructions,
        Arc::new(move || contribution_chain.collect_prompt_contributions()),
        // 归一化：身份 System 随 transcript 持久化（spawn 6b 写入；旧会话的历史
        // 同形），模型投影吸收与身份逐字相同的那一条（恰一条），身份在请求面
        // 只由 bridge base system 出现一次。其余 System 消息（命令反馈等）不受
        // 影响。
        persisted_identity,
    );

    // StageContext 构造（v2_bridge 迁移；tool_invocation_resolver 参数化；
    // 复用上面预创建的 session——transcript 已装载 ancestor 并绑定持久化）
    // bind_tools 也消费有效策略，避免工具发现/调用绑定先收到父会话已关闭的能力。
    let tool_filter = ToolFilterPolicy::with_mcp_policy(
        session
            .store()
            .frozen
            .meta_harness
            .disabled_middlewares
            .clone(),
        tool_filter,
        peri_acp_types::meta_harness::ExecutionProfile::Child,
    );
    let tools = tools
        .into_iter()
        .filter(|tool| tool_filter(tool.as_ref()))
        .collect();
    let v2_ctx = crate::session::subagent::v2_bridge::build_v2_subagent_context(
        Some(session.clone()),
        llm,
        Arc::clone(&chain),
        chain_assembler.bind_tools(&session, tools, Arc::clone(&tool_filter)),
        tool_filter,
        session_mcp_catalog,
        &cwd,
        cancel_token,
        tool_invocation_resolver,
        compact_config,
        context_budget,
        compact_llm,
        agent_id,
    );

    Ok((session, v2_ctx))
}

/// Build the immutable child snapshot from already-resolved parent/fallback values.
/// Local CLAUDE data remains a distinct chain input, just as in spawn/resume.
///
/// `identity_system`（H1/M3）= 子能力投影后的身份字节，来自注入的
/// `system_builder`（定义型带 overrides / fork 无 overrides）。子
/// `FrozenContext.system_prompt` 是身份的单一事实源：**不再复制父字节**——
/// 复制父 prompt 会把父能力声明（如 HITL/子代理）带进子请求面。
pub(super) fn inherited_frozen_context(
    parent: Option<&Arc<Session>>,
    identity_system: Option<&str>,
    frozen_claude_md: Option<&str>,
    frozen_skill_summary: Option<&str>,
    frozen_date: Option<&str>,
) -> FrozenContext {
    let parent_frozen = parent.map(|p| p.effective_frozen());
    FrozenContext {
        system_prompt: identity_system.map(Arc::from).unwrap_or_default(),
        external_instructions: parent_frozen
            .as_ref()
            .and_then(|f| f.external_instructions.clone()),
        environment_prompt: parent_frozen
            .as_ref()
            .and_then(|f| f.environment_prompt.clone()),
        legacy_embedded_environment: false,
        legacy_embedded_instructions: parent_frozen
            .as_ref()
            .is_some_and(|f| f.legacy_embedded_instructions),
        claude_md: frozen_claude_md.map(Arc::from).unwrap_or_default(),
        skill_summary: frozen_skill_summary.map(Arc::from).unwrap_or_default(),
        date: frozen_date.map(Arc::from).unwrap_or_default(),
        language: parent_frozen.as_ref().and_then(|f| f.language.clone()),
        // MetaHarness 冻结状态随父 session 复制（ARC-FROZEN-001：不重读配置/磁盘）
        meta_harness: parent_frozen
            .as_ref()
            .map(|f| f.meta_harness.clone())
            .unwrap_or_default(),
        // Beta flag 冻结值同样随父 session 复制：SubAgent 共享父会话的有效缺省，
        // 不在这里重读配置（见 `docs/design/05-beta-flags.md`「消费契约」）。
        beta_flags: parent_frozen
            .as_ref()
            .map(|f| f.beta_flags.clone())
            .unwrap_or_default(),
        builtin_assembly_mode: parent_frozen
            .as_ref()
            .map(|f| f.builtin_assembly_mode)
            .unwrap_or(peri_acp_types::builtin_mcp::BuiltinAssemblyMode::SingleExit),
        // 冻结运行环境同样随父 session 复制：子 Agent 只消费继承的冻结输入，
        // 不在恢复/派生时重探（H3）。
        runtime_env: parent_frozen.as_ref().and_then(|f| f.runtime_env.clone()),
    }
}

/// Derive a fresh child token; Independent never reuses the fallback parent token.
pub(super) fn derive_cancel_token(
    parent: Option<&Arc<Session>>,
    fallback: Option<CancellationToken>,
    policy: peri_acp_types::thread::CancelPolicy,
) -> CancellationToken {
    match policy {
        peri_acp_types::thread::CancelPolicy::Cascade => parent
            .map(|p| p.config().cancel_token.child_token())
            .or_else(|| fallback.map(|t| t.child_token()))
            .unwrap_or_default(),
        peri_acp_types::thread::CancelPolicy::Independent => CancellationToken::new(),
    }
}
