//! Ends the child run after a host-injected protocol tool reports success.

use std::collections::HashSet;

use peri_acp_types::system_reminder::TrustedSystemReminder;

use crate::agent::profile::StopReminder;
use crate::agent::react::{ToolCall, ToolResult};
use crate::error::AgentResult;
use crate::middleware::capabilities::AfterToolsBatchState;
use crate::middleware::Middleware;

pub(super) struct StopAfterToolMiddleware {
    names: HashSet<String>,
    reminder: StopReminder,
}

impl StopAfterToolMiddleware {
    pub(super) fn new(names: HashSet<String>, reminder: StopReminder) -> Self {
        Self { names, reminder }
    }

    fn trusted_reminder(&self) -> TrustedSystemReminder {
        crate::session::producer_reminders::trusted_reminder(
            self.reminder.category.clone(),
            &self.reminder.source,
            &self.reminder.kind,
            self.reminder.severity,
            self.reminder.delivery,
            self.reminder.body.clone(),
            self.reminder.summary.clone(),
            self.reminder.metadata.clone(),
        )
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
        state.enqueue_stop_intent(self.trusted_reminder());
        Ok(())
    }
}

#[cfg(test)]
#[path = "submit_stop_test.rs"]
mod tests;
