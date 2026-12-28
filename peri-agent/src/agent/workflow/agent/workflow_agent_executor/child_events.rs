use super::{
    subagent_stop_summary, AgentRunResult, ChildEventStream, ExecutorEvent, UnstampedEvent,
};
use crate::agent::workflow::factory::WorkflowPublishHook;

/// 父会话任务面板可见的子运行事件发射器。
///
/// Started 在 forwarder 启动前发出；正常退出经 [`Self::finish`] 在 forwarder
/// drain 之后发出 Stopped 并解除 Drop 兜底。异常早退（panic、future drop 等）
/// 由 Drop 补发一次失败终态，保证每个 run 恰好一对 Started/Stopped。
pub(super) struct ChildSubagentEvents {
    publish_hook: WorkflowPublishHook,
    parent_session_id: String,
    stream: ChildEventStream,
    source: UnstampedEvent,
    agent_name: String,
    child_thread_id: String,
    stopped: bool,
}

impl ChildSubagentEvents {
    pub(super) fn new(
        publish_hook: WorkflowPublishHook,
        parent_session_id: String,
        stream: ChildEventStream,
        source: UnstampedEvent,
        agent_name: String,
        child_thread_id: String,
    ) -> Self {
        Self {
            publish_hook,
            parent_session_id,
            stream,
            source,
            agent_name,
            child_thread_id,
            stopped: false,
        }
    }

    pub(super) fn emit_started(&mut self) {
        self.emit(ExecutorEvent::SubagentStarted {
            agent_name: self.agent_name.clone(),
            instance_id: self.child_thread_id.clone(),
            is_background: true,
            parent_tool_call_id: None,
        });
    }

    pub(super) fn finish(&mut self, result: &AgentRunResult) {
        let (summary, is_error) = subagent_stop_summary(result);
        self.emit_stopped(summary, is_error);
    }

    fn emit_stopped(&mut self, summary: String, is_error: bool) {
        if self.stopped {
            return;
        }
        // 先置位再调用钩子，避免钩子 panic 触发 Drop 二次发射。
        self.stopped = true;
        self.emit(ExecutorEvent::SubagentStopped {
            agent_name: self.agent_name.clone(),
            result: summary,
            is_error,
            instance_id: self.child_thread_id.clone(),
            subagent_failure: None,
        });
    }

    fn emit(&self, event: ExecutorEvent) {
        let wrapped = self.stream.wrap(event);
        (self.publish_hook)(&self.parent_session_id, &self.source, &wrapped);
    }
}

impl Drop for ChildSubagentEvents {
    fn drop(&mut self) {
        if !self.stopped {
            self.emit_stopped("Workflow agent failed".into(), true);
        }
    }
}
