//! Ends the child run after a host-injected protocol tool reports success.

use std::collections::HashSet;

use crate::agent::react::{ToolCall, ToolResult};
use crate::error::AgentResult;
use crate::middleware::capabilities::AfterToolsBatchState;
use crate::middleware::Middleware;

pub(super) struct StopAfterToolMiddleware {
    names: HashSet<String>,
}

impl StopAfterToolMiddleware {
    pub(super) fn new(names: HashSet<String>) -> Self {
        Self { names }
    }
}

#[async_trait::async_trait]
impl Middleware for StopAfterToolMiddleware {
    fn name(&self) -> &str {
        "protocol_tool_stop"
    }

    async fn after_tools_batch(
        &self,
        state: &mut dyn AfterToolsBatchState,
        results: &[(ToolCall, ToolResult)],
    ) -> AgentResult<()> {
        let submitted = results
            .iter()
            .any(|(call, result)| self.names.contains(&call.name) && !result.is_error);
        if !submitted {
            return Ok(());
        }
        use peri_acp_types::system_reminder::{
            ReminderCategory, ReminderDelivery, ReminderSeverity,
        };
        state.enqueue_stop_intent(crate::session::producer_reminders::trusted_reminder(
            ReminderCategory::Lifecycle,
            "board",
            "board_submit_stop",
            ReminderSeverity::Info,
            ReminderDelivery::Configurable,
            "Board result submitted; ending this run.".into(),
            Some("Board result submitted".into()),
            serde_json::json!({"continue": false}),
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::BaseMessage;
    use crate::middleware::state::MiddlewareState;
    use crate::session::MessageQueue;

    struct TestState {
        queue: MessageQueue,
        messages: Vec<BaseMessage>,
    }

    impl MiddlewareState for TestState {
        fn cwd(&self) -> &str {
            ""
        }
        fn messages(&self) -> &[BaseMessage] {
            &self.messages
        }
        fn add_message(&mut self, _: BaseMessage) {}
        fn replace_message(&mut self, _: BaseMessage) -> bool {
            false
        }
        fn current_step(&self) -> usize {
            0
        }
        fn push_recall(&mut self, _: String) {}
        fn drain_recall(&mut self) -> Vec<String> {
            vec![]
        }
        fn v2_queue(&self) -> &MessageQueue {
            &self.queue
        }
    }

    fn middleware() -> StopAfterToolMiddleware {
        StopAfterToolMiddleware::new(HashSet::from(["BoardSubmit".to_string()]))
    }

    fn batch(name: &str, is_error: bool) -> Vec<(ToolCall, ToolResult)> {
        let call = ToolCall::new("call-1", name, serde_json::json!({}));
        let result = if is_error {
            ToolResult::error("call-1", name, "failed")
        } else {
            ToolResult::success("call-1", name, "{}")
        };
        vec![(call, result)]
    }

    #[tokio::test]
    async fn successful_protocol_tool_enqueues_stop_intent() {
        let queue = MessageQueue::new();
        let mut state = TestState {
            queue: queue.clone(),
            messages: Vec::new(),
        };
        middleware()
            .after_tools_batch(&mut state, &batch("BoardSubmit", false))
            .await
            .expect("hook must succeed");
        assert_eq!(queue.len_sync(), 1);
    }

    #[tokio::test]
    async fn failed_or_unrelated_tool_does_not_stop() {
        for results in [batch("BoardSubmit", true), batch("Read", false)] {
            let queue = MessageQueue::new();
            let mut state = TestState {
                queue: queue.clone(),
                messages: Vec::new(),
            };
            middleware()
                .after_tools_batch(&mut state, &results)
                .await
                .expect("hook must succeed");
            assert_eq!(queue.len_sync(), 0);
        }
    }
}
