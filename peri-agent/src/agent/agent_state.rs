//! 按阶段借用运行事实，不持有可写消息、任务队列或独立执行身份。

use crate::agent::stages::StageContext;
use crate::messages::BaseMessage;

#[derive(Clone, Copy, Debug)]
pub struct AgentState<'a> {
    stage: &'a StageContext,
}

impl<'a> AgentState<'a> {
    #[must_use]
    pub fn from_stage(stage: &'a StageContext) -> Self {
        Self { stage }
    }

    #[must_use]
    pub fn cwd(&self) -> &'a str {
        &self.stage.session.turn.cwd
    }

    #[must_use]
    pub fn current_step(&self) -> usize {
        self.stage.session.turn.current_step()
    }

    #[must_use]
    pub fn execution_binding(&self) -> peri_acp_types::session::ExecutionBinding {
        self.stage.session.turn.execution_binding()
    }

    /// 只有明确请求可见消息时才从 Transcript 读取。
    #[must_use]
    pub fn visible_messages(&self) -> Vec<BaseMessage> {
        self.stage.visible_messages()
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "test_agent_state.rs"]
mod fixture;
#[cfg(any(test, feature = "test-support"))]
pub use fixture::TestAgentState;
