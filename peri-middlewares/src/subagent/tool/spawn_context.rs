//! Lifecycle adapters and creation/resume intent for the Agent-owned factory.
use crate::tool_search::ExecuteExtraToolResolver;
use peri_acp_types::session_resources::SessionResources;
use peri_agent::messages::BaseMessage;
use peri_agent::session::subagent::{
    SessionFactory, SubagentLlmSource, SubagentResumeConfig, SubagentSpawnConfig, SubagentSpawned,
};
use peri_agent::tools::BaseTool;
use std::sync::Arc;

impl super::SubAgentTool {
    /// 组装 [`SubagentSpawnConfig`](peri_agent::session::subagent::SubagentSpawnConfig) 的公共部分（父侧通道 + 意图骨架）。
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    pub(crate) fn spawn_config_base(
        &self,
        agent_name: String,
        prompt: String,
        parent_messages: Vec<BaseMessage>,
        cancel_policy: peri_agent::session::subagent::SubagentCancelPolicy,
        max_iterations: usize,
        fork_directive_kind: Option<peri_agent::session::subagent::ForkDirectiveKind>,
        llm: SubagentLlmSource,
        tools: Vec<Arc<dyn BaseTool>>,
        tool_filter: peri_agent::session::tool_catalog::ToolFilter,
        system_prompt: Option<String>,
        skill_names: Vec<String>,
        cwd: String,
        parent_tool_call_id: Option<String>,
    ) -> SubagentSpawnConfig {
        let host = self.host();
        let inherited_filter = Arc::clone(&self.inherited_tool_filter);
        let tool_filter =
            Arc::new(move |tool: &dyn BaseTool| inherited_filter(tool) && tool_filter(tool));
        SubagentSpawnConfig {
            agent_name,
            prompt,
            parent_messages,
            cancel_policy,
            max_iterations,
            fork_directive_kind,
            skill_names,
            llm,
            chain_assembler: Arc::new(super::session_binding::SessionBoundAssembler::new(self)),
            tools,
            tool_filter,
            system_prompt,
            tool_invocation_resolver: Some(Arc::new(ExecuteExtraToolResolver::default())),
            compact_config: None,
            context_budget: None,
            compact_llm: None,
            session_resources: host.session_resources.clone(),
            event_handler: self.event_handler.clone(),
            bg_event_sender: host.bg_event_sender.clone(),
            task_manager: host.task_manager.clone(),
            on_bg_complete: host.on_bg_complete.clone(),
            langfuse_bridge: host.langfuse_bridge.clone(),
            register_runtime: host.register_runtime.clone(),
            deregister_runtime: host.deregister_runtime.clone(),
            parent_agent_id: *self.parent_agent_id.read(),
            parent_tool_call_id,
            // 父侧数据回退（parent session 存在时由 spawn_subagent 覆盖）
            cancel_token: self.cancel.clone(),
            cwd: Some(cwd),
            parent_thread_id: host.parent_thread_id.clone(),
            frozen_claude_md: host.frozen_claude_md.as_deref().map(|s| s.to_string()),
            frozen_claude_local_md: host
                .frozen_claude_local_md
                .as_deref()
                .map(|s| s.to_string()),
            frozen_skill_summary: host.frozen_skill_summary.as_deref().map(|s| s.to_string()),
            frozen_date: None,
        }
    }

    /// 调用统一入口（parent 存在时 frozen/thread 父子链自 parent session 读取）。
    pub(crate) async fn spawn(
        &self,
        config: SubagentSpawnConfig,
    ) -> Result<SubagentSpawned, Box<dyn std::error::Error + Send + Sync>> {
        let parent = self.parent_session.read().clone();
        SessionFactory::spawn_subagent(parent.as_ref(), config).await
    }
    /// 组装 [`SubagentResumeConfig`](peri_agent::session::subagent::SubagentResumeConfig) 公共部分（通道段逐字段对照
    /// [`Self::spawn_config_base`]：compact_config / context_budget / compact_llm 恒 None 与 spawn 一致；
    /// `tool_invocation_resolver: Some(ExecuteExtraToolResolver::default())`
    /// 显式设置保持包装层语义，R2 补充）。
    ///
    /// `agent_name` 恒传 None——由 agent 层从 `meta.title` 取（R2 补充：避免
    /// 双源；thread 创建时 title 已固化 = spawn 时的 agent_name）。
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    pub(crate) fn resume_config_base(
        &self,
        thread_id: String,
        prompt: Option<String>,
        max_iterations: usize,
        llm: SubagentLlmSource,
        tools: Vec<Arc<dyn BaseTool>>,
        tool_filter: peri_agent::session::tool_catalog::ToolFilter,
        session_resources: Arc<dyn SessionResources>,
        cwd: String,
        parent_tool_call_id: Option<String>,
    ) -> SubagentResumeConfig {
        let host = self.host();
        let inherited_filter = Arc::clone(&self.inherited_tool_filter);
        let tool_filter =
            Arc::new(move |tool: &dyn BaseTool| inherited_filter(tool) && tool_filter(tool));
        SubagentResumeConfig {
            thread_id,
            prompt,
            agent_name: None,
            max_iterations,
            llm,
            chain_assembler: Arc::new(super::session_binding::SessionBoundAssembler::new(self)),
            tools,
            tool_filter,
            tool_invocation_resolver: Some(Arc::new(ExecuteExtraToolResolver::default())),
            compact_config: None,
            context_budget: None,
            compact_llm: None,
            session_resources,
            event_handler: self.event_handler.clone(),
            bg_event_sender: host.bg_event_sender.clone(),
            task_manager: host.task_manager.clone(),
            on_bg_complete: host.on_bg_complete.clone(),
            langfuse_bridge: host.langfuse_bridge.clone(),
            register_runtime: host.register_runtime.clone(),
            deregister_runtime: host.deregister_runtime.clone(),
            parent_agent_id: *self.parent_agent_id.read(),
            parent_tool_call_id,
            // 父侧数据回退（parent session 存在时由 resume_subagent 覆盖）
            cancel_token: self.cancel.clone(),
            cwd: Some(cwd),
            frozen_claude_md: host.frozen_claude_md.as_deref().map(|s| s.to_string()),
            frozen_claude_local_md: host
                .frozen_claude_local_md
                .as_deref()
                .map(|s| s.to_string()),
            frozen_skill_summary: host.frozen_skill_summary.as_deref().map(|s| s.to_string()),
            frozen_date: None,
        }
    }

    /// 调用统一恢复入口（parent 存在时 frozen copy 自 parent session 读取；
    /// 与 [`Self::spawn`] 同款包装，parent 链校验由 Agent 层恢复入口负责）。
    pub(crate) async fn resume(
        &self,
        config: SubagentResumeConfig,
    ) -> Result<SubagentSpawned, Box<dyn std::error::Error + Send + Sync>> {
        let parent = self.parent_session.read().clone();
        SessionFactory::resume_subagent(parent.as_ref(), config).await
    }
}
