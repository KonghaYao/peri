//! collect_tools 前注入父身份、运行时宿主与同一份冻结快照。
use crate::agent::async_tasks::TaskManager;
use crate::session::exec::executor::FrozenSessionData;
use crate::session::exec::stage_builder::BgEventTx;
use crate::session::exec::stage_builder::StageBuildInput;
use crate::session::factory::OnBgCompleteFn;
use crate::session::factory::SubAgentMiddlewarePort;
use crate::session::subagent::SubagentHost;
use crate::session::Session;
use peri_acp_types::frozen::ThreadPersistence;
use peri_acp_types::identity::AgentId;
use std::sync::Arc;

pub(super) struct SubagentDependencies<'dependencies> {
    pub(super) frozen_session: &'dependencies FrozenSessionData,
    pub(super) thread_persistence: &'dependencies ThreadPersistence,
    pub(super) task_manager: &'dependencies Arc<TaskManager>,
    pub(super) on_bg_complete: &'dependencies Option<OnBgCompleteFn>,
    pub(super) bg_event_tx: BgEventTx,
    pub(super) compact_llm: Option<Arc<dyn peri_model::Model>>,
}

pub(super) fn attach_subagent_host(
    input: &StageBuildInput,
    session: &Arc<Session>,
    main_agent_id: AgentId,
    subagent_mw: Option<&Arc<dyn SubAgentMiddlewarePort>>,
    dependencies: SubagentDependencies<'_>,
) {
    let SubagentDependencies {
        frozen_session,
        thread_persistence,
        task_manager,
        on_bg_complete,
        bg_event_tx,
        compact_llm,
    } = dependencies;
    // 注入父 agent 身份（C2）：SubAgentTool 持有同一共享 cell，
    // invoke 时（必然晚于本调用）读到已 set 的值——共享 cell 消除顺序问题。
    if let Some(mw) = subagent_mw {
        mw.set_parent_agent_id(main_agent_id);
    }

    // L3：注入子 agent 运行时宿主（SubagentHost）并挂到主 session。
    // SubAgentTool 经 parent_session 读取运行时通道（thread_store / task_manager /
    // bg_event_sender / register / deregister / langfuse）与 frozen 数据回退，
    // SubAgentMiddleware 不再逐字段透传（管理权移出）。
    {
        let host = SubagentHost {
            close_state: Arc::default(),
            child_owner: None,
            mcp_pool: input.mcp_pool.clone(),
            session_resources: thread_persistence.session_resources.clone(),
            task_manager: Some(task_manager.clone()),
            bg_event_sender: Some(bg_event_tx),
            on_bg_complete: on_bg_complete.clone(),
            completion_target: thread_persistence.parent_thread_id.clone(),
            register_runtime: thread_persistence.register_runtime.clone(),
            deregister_runtime: thread_persistence.deregister_runtime.clone(),
            // SubAgent Langfuse bridge：注入工厂构造独立 LangfuseBridge 实例
            // （采样决策继承自父 agent）。
            langfuse_bridge: input.langfuse_bridge_factory.as_ref().map(|f| f()),
            // Frozen CLAUDE.local.md 不在 FrozenContext（父 session 无此字段），
            // 由 session/new 冻结数据注入（不重读磁盘）。
            frozen_claude_local_md: frozen_session
                .claude_local_md()
                .map(|s| Arc::new(s.to_string())),
            parent_thread_id: thread_persistence.parent_thread_id.clone(),
            frozen_claude_md: Some(Arc::new(frozen_session.v2_frozen().claude_md.to_string())),
            frozen_skill_summary: Some(Arc::new(
                frozen_session.v2_frozen().skill_summary.to_string(),
            )),
            session_mcp_catalog: input.session_mcp_catalog.clone(),
            frozen_decoder: input.frozen_decoder.clone(),
            compact_config: Some(input.compact_config.clone()),
            context_window: (input.context_window > 0).then_some(input.context_window),
            compact_llm,
        };
        session.set_subagent_host(host);
        // 父 v2 session 注入 SubAgentMiddleware（与 set_parent_agent_id 同点；
        // build_tool 必然晚于本调用，读到已 set 的 session）
        if let Some(mw) = subagent_mw {
            mw.set_parent_session(session.clone());
        }
    }
}
