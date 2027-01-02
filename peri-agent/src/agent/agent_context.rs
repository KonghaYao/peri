//! 生产 v2 middleware 状态适配。
//!
//! messages 是 hook 链开始时的可见消息快照；add_message 双写 transcript
//! 与缓存，replace_message 按稳定 ID 修改缓存，再由输入准备 runner
//! 在链结束后统一 reconcile（包括错误路径）。recall 由 runner drain。
//! cwd/step 委托 AttemptContext，queue 与 local_tools 委托 session/runtime。
//! 不暴露无法回写的 token/context 快照或 cwd/step setter。

use crate::agent::stages::StageContext;
use crate::messages::{BaseMessage, MessageId};
use crate::middleware::state::MiddlewareState;
use crate::session::MessageQueue;

/// MiddlewareState 的 StageContext 薄封装
#[derive(Debug)]
pub struct AgentContext<'context> {
    /// 委托给 StageContext（实时状态）
    ctx: &'context StageContext,

    /// 从 transcript.visible_messages() 克隆的消息缓存
    messages_cache: Vec<BaseMessage>,

    /// 本次 Receive 的输入身份，只供本批输入准备链读取。
    first_input_batch: bool,
    input_message_ids: Option<&'context [MessageId]>,

    /// 标记已有消息是否被替换（用于输入准备 runner reconcile）
    messages_modified: bool,

    /// canonical session 身份投影（`StageContext::project_session_id` 的快照；
    /// 与 `execution_binding` 同源，供交互归属铸造）。
    ///
    /// `None` = 本 hook 没有真实会话身份（如子 agent 自建 session）：需要交互归属
    /// 的 middleware 必须据此显式拒绝，不得用 agent_id 伪造会话身份。
    session_id: Option<String>,

    /// 内部 recall 缓冲区，每个 hook 执行后 drain 到 ctx.recall_buffer
    recall_buffer: Vec<String>,
}

impl<'context> AgentContext<'context> {
    /// 从 StageContext 构造 AgentContext
    ///
    /// - 一次性克隆 transcript 的 visible_messages 到 messages_cache
    #[must_use]
    pub fn from_stage(ctx: &'context StageContext) -> Self {
        let messages_cache = crate::agent::AgentState::from_stage(ctx).visible_messages();
        Self {
            messages_cache,
            ..Self::for_catalog(ctx)
        }
    }

    /// 目录准备不需要复制整份会话历史。
    pub(crate) fn for_catalog(ctx: &'context StageContext) -> Self {
        Self {
            ctx,
            messages_cache: Vec::new(),
            input_message_ids: None,
            first_input_batch: false,
            messages_modified: false,
            session_id: ctx.project_session_id(),
            recall_buffer: Vec::new(),
        }
    }

    /// Receive 已确定本批身份，按索引投影，避免反复复制历史或误改旧附件。
    pub(crate) fn for_input(
        ctx: &'context StageContext,
        ids: &'context [MessageId],
        first: bool,
    ) -> Self {
        let messages_cache = {
            let transcript = ctx.session.transcript.read();
            ids.iter()
                .filter_map(|&id| {
                    if transcript.flags(id).excluded {
                        return None;
                    }
                    transcript.get(id)?.as_message().cloned()
                })
                .collect()
        };
        Self {
            messages_cache,
            input_message_ids: Some(ids),
            first_input_batch: first,
            ..Self::for_catalog(ctx)
        }
    }

    /// 获取消息缓存快照（供 runner reconcile 到 transcript 使用）
    #[must_use]
    pub fn messages_cache(&self) -> &[BaseMessage] {
        &self.messages_cache
    }

    /// 已有消息是否被替换（供输入准备 runner 决定是否需要 reconcile）
    #[must_use]
    pub fn messages_modified(&self) -> bool {
        self.messages_modified
    }

    /// 将缓存变更同步回 transcript（调用 replace_by_id 逐条更新）
    pub fn reconcile_to_transcript(
        &self,
        transcript: &mut crate::session::transcript::MessageTranscript,
    ) {
        if !self.messages_modified {
            return;
        }
        for msg in &self.messages_cache {
            if self
                .input_message_ids
                .is_none_or(|ids| ids.contains(&msg.id()))
            {
                transcript.replace_by_id(msg.clone());
            }
        }
    }
}

impl MiddlewareState for AgentContext<'_> {
    fn execution_binding(&self) -> Option<peri_acp_types::session::ExecutionBinding> {
        Some(crate::agent::AgentState::from_stage(self.ctx).execution_binding())
    }

    fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn cwd(&self) -> &str {
        crate::agent::AgentState::from_stage(self.ctx).cwd()
    }

    fn messages(&self) -> &[BaseMessage] {
        &self.messages_cache
    }

    fn first_input_batch(&self) -> bool {
        self.first_input_batch
    }

    fn input_message_ids(&self) -> Option<&[MessageId]> {
        self.input_message_ids
    }

    /// 双写 transcript + cache。
    ///
    /// INVARIANT：transcript.append 和 cache.push 必须同时成功或同时失败。
    /// 当前 `Vec::push` 在内存耗尽外不会失败，因此无需 rollback。
    fn add_message(&mut self, message: BaseMessage) {
        // INVARIANT: transcript.append 和 cache.push 必须同时成功或同时失败
        self.ctx.session.transcript.write().append(message.clone());
        self.messages_cache.push(message);
    }

    fn replace_message(&mut self, message: BaseMessage) -> bool {
        if self
            .input_message_ids
            .is_some_and(|ids| !ids.contains(&message.id()))
        {
            return false;
        }
        let Some(existing) = self
            .messages_cache
            .iter_mut()
            .find(|existing| existing.id() == message.id())
        else {
            return false;
        };
        *existing = message;
        self.messages_modified = true;
        true
    }

    fn current_step(&self) -> usize {
        crate::agent::AgentState::from_stage(self.ctx).current_step()
    }

    /// 阶段级适配器只有模型 turn 事实：归属恒为 `ModelTurn`（session + turn 绑定）。
    ///
    /// 真实会话身份取自 `project_session_id`（缺失即 `None`：不伪造身份、也不
    /// 回退到 agent_id）。
    fn interaction_attribution(
        &self,
    ) -> Option<peri_acp_types::interaction::InteractionAttribution> {
        let session_id = self.ctx.project_session_id()?;
        Some(
            peri_acp_types::interaction::InteractionAttribution::model_turn(
                session_id,
                self.ctx.session.turn.execution_binding(),
            ),
        )
    }

    fn push_recall(&mut self, item: String) {
        self.recall_buffer.push(item);
    }

    fn drain_recall(&mut self) -> Vec<String> {
        std::mem::take(&mut self.recall_buffer)
    }

    fn v2_queue(&self) -> &MessageQueue {
        &self.ctx.session.queue
    }

    fn has_active_background_tasks(&self) -> bool {
        // 有界等待到期只影响 turn 是否退出，Todo/Goal 仍要读取后台活动事实。
        self.ctx
            .async_ctx
            .background_activity
            .as_ref()
            .is_some_and(|probe| probe())
    }

    fn local_tools(&self) -> Option<&crate::agent::stages::SharedToolMap> {
        Some(&self.ctx.runtime.tools)
    }
    fn tool_source(&self, name: &str) -> Option<crate::session::tool_catalog::ToolSource> {
        self.ctx
            .runtime
            .tool_catalog
            .snapshot()
            .tools
            .get(name)
            .map(|entry| entry.source.clone())
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "agent_context_test.rs"]
mod tests;
