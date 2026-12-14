use std::sync::Arc;

use parking_lot::RwLock;
use peri_agent::middleware::chain::MiddlewareChain;
use peri_agent::session::subagent::{SubagentChainAssembler, SubagentChainContext};
use peri_agent::session::Session;
use peri_agent::tools::BaseTool;

use super::SubAgentTool;

pub(super) struct SessionBoundAssembler {
    template: SubAgentTool,
}

impl SessionBoundAssembler {
    pub(super) fn new(tool: &SubAgentTool) -> Self {
        Self {
            template: tool.clone(),
        }
    }
}

impl SubAgentTool {
    /// Only a newly created top-level lead can own worker sessions. Rebuilding
    /// a tool catalog on resume never promotes a thread based on its title.
    ///
    /// `result_large_err`：调用方 `invoke_background_agent` 对外只剩 `Box<dyn Error>`，
    /// lint 只是看穿了 `?` 的装箱转换；错误类型属于 Agent 工具契约，不在这里额外装箱。
    #[allow(clippy::result_large_err)]
    pub(super) fn bind_new_child(
        &self,
        id: &str,
        definition: &peri_mcp_core::agent_definition::ClaudeAgent,
        child: &mut super::build_agent::AgentBuildResult,
    ) -> Result<(), peri_agent::tools::EffectiveToolError> {
        use peri_agent::tools::{EffectiveToolError, EffectiveToolErrorCode};

        if id != "lead" {
            return Ok(());
        }
        let policy = crate::subagent::fork::definition_filter(
            &definition.frontmatter.tools,
            &definition.frontmatter.disallowed_tools,
            true,
        );
        if self.host().child_owner.is_some() || !policy(self) || !(self.inherited_tool_filter)(self)
        {
            return Err(EffectiveToolError::new(
                EffectiveToolErrorCode::PermissionDenied,
                "A lead must be started from the root with Agent enabled",
            ));
        }
        child.tool_filter = policy;
        child.tools.push(Box::new(self.clone()));
        Ok(())
    }
}

impl SubagentChainAssembler for SessionBoundAssembler {
    fn assemble(&self, context: &SubagentChainContext) -> MiddlewareChain {
        // 父会话的审批范围是会话事实，必须随委派传给子链；agent 层没有这些
        // 事实，只由持有工具的 middlewares 装配面补齐。
        let mut context = context.clone();
        context.permission_mode = self.template.permission_mode.clone();
        context.interaction_broker = self.template.broker.clone();
        self.template.chain_assembler.assemble(&context)
    }

    fn project_resumed_identity(
        &self,
        identity: &str,
        cwd: &str,
        recorded: Option<peri_acp_types::skills::SkillToolAccess>,
        frozen: Option<&peri_acp_types::meta_harness::MetaHarnessState>,
        tool_filter: peri_agent::session::tool_catalog::ToolFilter,
    ) -> Result<(String, peri_agent::session::tool_catalog::ToolFilter), String> {
        let Some(builder) = self.template.system_builder.as_ref() else {
            return Ok((identity.to_owned(), tool_filter));
        };
        let rendered = recorded.and_then(|_| {
            frozen?
                .section_overrides
                .get(peri_acp_types::meta_harness::sections::SKILLS.id)?;
            Some(builder(
                None,
                cwd,
                peri_acp_types::skills::SkillToolAccess::Full,
                peri_agent::session::factory::ChildPromptProjection::SkillsSection,
            ))
        });
        let access = crate::skills::SkillsMiddleware::access_for_filter(|tool| tool_filter(tool));
        let (identity, access) = crate::skills::SkillsMiddleware::project_resumed_identity(
            identity,
            recorded,
            frozen,
            access,
            rendered.as_deref(),
        )?;
        Ok((
            identity,
            Arc::new(move |tool| tool_filter(tool) && access.permits(tool)),
        ))
    }

    fn bind_tools(
        &self,
        session: &Arc<Session>,
        tools: Vec<Arc<dyn BaseTool>>,
        tool_filter: peri_agent::session::tool_catalog::ToolFilter,
    ) -> Vec<Arc<dyn BaseTool>> {
        let name = self.template.name();
        if !tools.iter().any(|tool| tool.name() == name) {
            return tools;
        }
        let mut bound = self.template.clone();
        bound.parent_session = Arc::new(RwLock::new(Some(Arc::clone(session))));
        bound.parent_agent_id = Arc::new(RwLock::new(
            session
                .store()
                .thread_id
                .as_deref()
                .map(peri_agent::session::subagent::agent_id_from_child_thread),
        ));
        bound.parent_cwd = session.store().cwd.to_string();
        bound.cancel = Some(session.config().cancel_token.as_ref().clone());
        bound.parent_messages = None;
        bound.inherited_tool_filter = tool_filter;
        // 只把有效的执行工具给下一层，不能把尚指向顶层的 Agent 模板带给 worker。
        bound.parent_tools = Arc::new(
            tools
                .iter()
                .filter(|tool| tool.name() != name)
                .cloned()
                .collect(),
        );
        let replacement: Arc<dyn BaseTool> = Arc::new(bound);
        tools
            .into_iter()
            .map(|tool| {
                if tool.name() == replacement.name() {
                    Arc::clone(&replacement)
                } else {
                    tool
                }
            })
            .collect()
    }
}
