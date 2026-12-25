//! Interactive main-agent proposal only. The host acquires idle admission
//! later, when the user explicitly confirms through the TUI.
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::{
    coordinator::CoordinatorMode,
    interaction::InteractionAttribution,
    meta_harness::{ChainSlot, RESTART_WORKSPACE_TOOL},
    session::ExecutionBinding,
    system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    },
    tool_invocation::InvocationOrigin,
    workspace_execution::{WorkspaceProposal, WorkspaceSlot},
};
use peri_agent::{
    agent::react::{ToolCall, ToolResult},
    error::{AgentError, AgentResult},
    middleware::{capabilities::AfterToolsBatchState, r#trait::Middleware},
    tools::{BaseTool, ToolContext},
};
use serde_json::{json, Value};

struct Pending {
    binding: ExecutionBinding,
    call_id: String,
    proposal: WorkspaceProposal,
}

#[derive(Clone)]
struct RestartWorkspace {
    session_id: String,
    slot: WorkspaceSlot,
    coordinator: Arc<CoordinatorMode>,
    pending: Arc<Mutex<Option<Pending>>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    target_id: String,
}

#[async_trait]
impl BaseTool for RestartWorkspace {
    fn name(&self) -> &str {
        RESTART_WORKSPACE_TOOL
    }

    fn is_direct(&self) -> bool {
        true
    }

    fn namespace(&self) -> Option<&str> {
        Some("interaction")
    }

    fn description(&self) -> &str {
        "Propose switching this session to a registered workspace. Call alone and directly. The turn ends after the proposal. Wait for a user-confirmed workspace change before using the new target. Files and processes are not moved."
    }

    fn parameters(&self) -> Value {
        json!({
            "type":"object",
            "properties":{"targetId":{"type":"string","enum":self.slot.targets()}},
            "required":["targetId"],
            "additionalProperties":false
        })
    }

    async fn invoke(
        &self,
        input: Value,
        ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let Request { target_id } = serde_json::from_value(input)?;
        let (
            Some(InvocationOrigin::Model { tool_call_id }),
            Some(InteractionAttribution::ModelTurn {
                session_id,
                binding,
            }),
        ) = (ctx.origin, ctx.attribution)
        else {
            return Err("workspace proposals require a direct model turn".into());
        };
        if session_id != self.session_id
            || ctx.session_id.as_ref() != Some(&self.session_id)
            || ctx.tool_call_id.as_ref() != Some(&tool_call_id)
            || ctx.invocation_id.is_none()
            || ctx.cancellation.is_cancelled()
            || self.coordinator.is_active()
            || !self.slot.targets().contains(&target_id)
        {
            return Err("workspace proposal unavailable for this caller or target".into());
        }
        let lease = self.slot.try_acquire()?;
        if lease.target_id == target_id {
            return Ok(json!({"status":"already_active","targetId":target_id}).to_string());
        }
        let mut pending = self.pending.lock();
        // A failed commit may leave a staged proposal for the previous run.
        if pending.as_ref().is_some_and(|p| p.binding == binding) || self.slot.proposal().is_some()
        {
            return Err("workspace proposal already pending".into());
        }
        let proposal = WorkspaceProposal {
            target_id,
            request_id: uuid::Uuid::new_v4().to_string(),
        };
        let receipt = json!({
            "status":"proposed","targetId":proposal.target_id,"requestId":proposal.request_id,
        });
        *pending = Some(Pending {
            binding,
            call_id: tool_call_id.to_string(),
            proposal,
        });
        Ok(receipt.to_string())
    }
}

pub(crate) struct WorkspaceSwitchMiddleware(RestartWorkspace);

impl WorkspaceSwitchMiddleware {
    pub(crate) fn new(
        session_id: String,
        slot: WorkspaceSlot,
        coordinator: Arc<CoordinatorMode>,
    ) -> Self {
        Self(RestartWorkspace {
            session_id,
            slot,
            coordinator,
            pending: Arc::default(),
        })
    }
}

#[async_trait]
impl Middleware for WorkspaceSwitchMiddleware {
    fn name(&self) -> &str {
        ChainSlot::WorkspaceSwitch.name()
    }

    fn collect_tools(&self, _cwd: &str) -> Vec<Box<dyn BaseTool>> {
        if self.0.slot.targets().is_empty() || self.0.coordinator.is_active() {
            return Vec::new();
        }
        vec![Box::new(self.0.clone())]
    }

    async fn after_tools_batch(
        &self,
        state: &mut dyn AfterToolsBatchState,
        results: &[(ToolCall, ToolResult)],
    ) -> AgentResult<()> {
        // A failed transcript commit never reaches this hook. Only publish
        // our own successful staged proposal, never a same-named MCP result.
        let Some(pending) = self.0.pending.lock().take() else {
            return Ok(());
        };
        let [(call, result)] = results else {
            return Ok(());
        };
        if call.name != RESTART_WORKSPACE_TOOL
            || call.id != pending.call_id
            || result.tool_call_id != pending.call_id
            || result.is_error
            || state.session_id() != Some(self.0.session_id.as_str())
            || state.execution_binding().as_ref() != Some(&pending.binding)
        {
            return Ok(());
        }
        let error = |reason: String| AgentError::MiddlewareError {
            middleware: self.name().to_owned(),
            reason,
        };
        let reminder = TrustedSystemReminderFactory::for_producer()
            .construct(SystemReminder {
                version: SYSTEM_REMINDER_VERSION,
                category: ReminderCategory::Lifecycle,
                source: ReminderSource("workspace".into()),
                kind: "switch_proposed".into(),
                delivery: ReminderDelivery::Configurable,
                severity: ReminderSeverity::Info,
                audiences: ReminderAudiences(vec![ReminderAudience::Tui]),
                body: format!(
                    "Workspace switch proposed: {}. Awaiting user confirmation.",
                    pending.proposal.target_id
                ),
                summary: None,
                metadata: json!({"requestId":pending.proposal.request_id}),
            })
            .map_err(|e| error(e.to_string()))?;
        self.0
            .slot
            .publish_proposal(pending.proposal)
            .map_err(|e| error(e.to_string()))?;
        state.enqueue_stop_intent(reminder);
        Ok(())
    }
}

#[cfg(test)]
#[path = "workspace_switch_test.rs"]
mod tests;
