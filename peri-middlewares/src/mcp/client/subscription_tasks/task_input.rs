//! Answering `input_required` tasks through the existing interaction surface.
//!
//! SEP-2663 lets a task surface `inputRequests` in `tasks/get`; the client
//! fulfills them with `tasks/update`. Peri does not add a second interaction
//! channel: every request goes through the session's
//! [`UserInteractionBroker`](peri_acp_types::interaction::UserInteractionBroker)
//! exactly like an MRTR `tools/call` input request, so the existing elicitation
//! semantics (accept / decline / cancel, unavailable cause, timeout) and the
//! TUI/HITL surface are reused unchanged. Task questions use
//! [`UserInteractionBroker::request_task`] with the registered task identity so
//! they can still reach a live session endpoint after the initiating turn ends.
//!
//! Answering is idempotent per key: a key is prompted at most once, a failed
//! upload is retried with the same value, and a server rejection drops the
//! batch instead of re-prompting. The task itself is never settled here —
//! `tasks/get` remains the only source of terminal state.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::interaction::TaskInteractionRef;
use peri_acp_types::interaction::TrustedInteractionOwner;
use peri_acp_types::interaction::UserInteractionBroker;
use rmcp::model::ErrorCode;
use rmcp::model::InputRequests;
use rmcp::model::InputResponses;
use rmcp::model::RequestMetaObject;
use rmcp::model::UpdateTaskParams;
use rmcp::service::Peer;
use rmcp::service::RoleClient;
use rmcp::ServiceError;
use tokio_util::sync::CancellationToken;

use crate::mcp::client::InteractionRoute;
use crate::mcp::tool_request::answer_one;
use crate::mcp::tool_request::InputAnswer;

/// `tasks/update` is a small, eventually-consistent acknowledgement; a stuck
/// send must not stall the observation loop.
const TASK_UPDATE_TIMEOUT: Duration = Duration::from_secs(5);

/// Interaction ownership of one external task.
///
/// The broker/owner/server/tool come from the tool invocation that created the
/// task; `task_ref` carries that task's session and server-side id so answers
/// can still reach the user after the initiating turn ends. The cancellation
/// token is deliberately fresh: the tool call already finished, and reusing
/// `ctx.cancellation` would mark every later question as cancelled before the
/// user can answer.
#[derive(Clone)]
pub(crate) struct TaskInteraction {
    broker: Arc<dyn UserInteractionBroker>,
    owner: TrustedInteractionOwner,
    server: String,
    tool: String,
    task_ref: TaskInteractionRef,
    cancellation: CancellationToken,
}

impl TaskInteraction {
    pub(crate) fn from_route(route: &InteractionRoute, task_ref: TaskInteractionRef) -> Self {
        Self {
            broker: Arc::clone(&route.broker),
            owner: route.owner.clone(),
            server: route.server.clone(),
            tool: route.tool.clone(),
            task_ref,
            cancellation: CancellationToken::new(),
        }
    }

    fn route(&self) -> InteractionRoute {
        InteractionRoute {
            server: self.server.clone(),
            tool: self.tool.clone(),
            owner: self.owner.clone(),
            broker: Arc::clone(&self.broker),
            cancellation: self.cancellation.clone(),
            task: Some(self.task_ref.clone()),
        }
    }

    /// Withdraw the pending prompt through the broker's cancellation path.
    ///
    /// `ask_elicitation` races this token against `broker.request`, so the
    /// observer can settle a task whose answer will never be accepted without
    /// waiting for the user.
    pub(super) fn cancel_prompt(&self) {
        self.cancellation.cancel();
    }

    /// Cancel a still-open prompt whenever the observer stops.
    ///
    /// Covers exits that do not observe a terminal state (pool/session
    /// shutdown, tracked-task abort) where no explicit [`Self::cancel_prompt`]
    /// call runs.
    pub(super) fn close_on_drop(&self) -> TaskPromptGuard {
        TaskPromptGuard(self.cancellation.clone())
    }

    fn withdrawn(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    /// Answer every outstanding request and upload the responses.
    ///
    /// Returns `Some(reason)` when the caller should log one warning (channel
    /// failure, unsupported request kind, retryable upload failure). Returns
    /// `None` when everything outstanding was answered and accepted, or when
    /// there was nothing new to do.
    pub(super) async fn answer(
        &self,
        peer: &Peer<RoleClient>,
        raw_task_id: &str,
        owner_meta: Option<RequestMetaObject>,
        input_requests: &InputRequests,
        state: &mut TaskInputState,
    ) -> Option<String> {
        // A withdrawn prompt means the task settled or was abandoned while the
        // user was deciding: no outstanding or retried answer may reach the
        // server, and the cached batch is dropped with the interaction.
        if self.withdrawn() {
            return None;
        }
        // Retry the previous batch first: a previous upload may have failed at
        // the transport level while the answers themselves are final.
        if !state.pending_upload.is_empty() {
            if let Err(reason) = self
                .upload(peer, raw_task_id, owner_meta.clone(), state)
                .await
            {
                return Some(reason);
            }
        }
        let route = self.route();
        let mut warning = None;
        for (key, request) in input_requests {
            if state.answered.contains(key) {
                continue;
            }
            match answer_one(&route, request).await {
                Ok(InputAnswer::Responded(value)) => {
                    if self.withdrawn() {
                        return None;
                    }
                    state.answered.insert(key.clone());
                    state.pending_upload.insert(key.clone(), value);
                }
                Ok(InputAnswer::Unsupported) => {
                    if !state.warned_unsupported {
                        state.warned_unsupported = true;
                        warning = Some(format!(
                            "MCP task {raw_task_id} requested sampling/roots input; this client \
                             cannot answer it, so the request stays outstanding"
                        ));
                    }
                }
                Err(failure) => {
                    if !state.warned_channel {
                        state.warned_channel = true;
                        warning = Some(format!(
                            "MCP elicitation channel failed while answering task {raw_task_id}: {}",
                            failure.detail
                        ));
                    }
                    // The channel is broken; stop prompting the remaining keys
                    // this round but still upload the answers already given.
                    break;
                }
            }
        }
        if !state.pending_upload.is_empty() && !self.withdrawn() {
            if let Err(reason) = self.upload(peer, raw_task_id, owner_meta, state).await {
                return Some(reason);
            }
        }
        warning
    }

    async fn upload(
        &self,
        peer: &Peer<RoleClient>,
        raw_task_id: &str,
        owner_meta: Option<RequestMetaObject>,
        state: &mut TaskInputState,
    ) -> Result<(), String> {
        let mut params = UpdateTaskParams::new(raw_task_id, state.pending_upload.clone());
        params.meta = owner_meta;
        match peri_time::timeout(TASK_UPDATE_TIMEOUT, peer.update_task(params)).await {
            Ok(Ok(())) => {
                state.pending_upload.clear();
                Ok(())
            }
            // The server rejected the batch (`-32602`: unknown or already
            // answered key). Re-sending the same values cannot succeed, and the
            // keys stay marked answered so the user is not asked twice.
            Ok(Err(ServiceError::McpError(error))) if error.code == ErrorCode::INVALID_PARAMS => {
                state.pending_upload.clear();
                Err(format!(
                    "server rejected input responses for task {raw_task_id}: {error}"
                ))
            }
            Ok(Err(error)) => Err(format!(
                "tasks/update failed for task {raw_task_id}; retrying with the same answers: {error}"
            )),
            Err(_) => Err(format!(
                "tasks/update timed out for task {raw_task_id}; retrying with the same answers"
            )),
        }
    }
}

/// Cancels the task's still-open prompt when the observing loop stops.
pub(super) struct TaskPromptGuard(CancellationToken);

impl Drop for TaskPromptGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Per-task answer bookkeeping.
#[derive(Default)]
pub(super) struct TaskInputState {
    /// Keys already answered locally (prompted at most once).
    answered: BTreeSet<String>,
    /// Answers not yet accepted by the server; retried verbatim.
    pending_upload: InputResponses,
    warned_unsupported: bool,
    warned_channel: bool,
}

impl TaskInputState {
    /// Whether answering `input_requests` has anything left to do.
    ///
    /// A task that still reports already-answered keys must not spawn another
    /// prompt round on every observation.
    pub(super) fn has_pending_work(&self, input_requests: &InputRequests) -> bool {
        !self.pending_upload.is_empty()
            || input_requests
                .keys()
                .any(|key| !self.answered.contains(key))
    }
}

#[cfg(test)]
#[path = "task_input_test.rs"]
mod tests;
