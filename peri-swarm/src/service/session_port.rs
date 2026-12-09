//! Per-session command port between the shared service and one executor.
//!
//! [`super::SwarmService`] owns the cross-session surface (`list`, `metrics`,
//! environments, `retrieve`). Everything addressed by a `logicalId` goes
//! through this port, so the same shared layer can hold a local executor
//! (Mini) or a remote dispatcher (Cluster).

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{
    ApprovalDecision, EventCursor, InputOutcome, InputSubmission, ItemPage, ItemsWindow, LogicalId,
    OfficialSubagent, OfficialTurn, SubagentPage, SubagentsWindow, SwarmError, TurnPage,
    TurnsWindow,
};

use super::{
    AcceptedInput, ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EventSubscription,
    PendingTurn, SessionUpdateCommand,
};

/// Live facts an executor holds that a session row cannot show.
///
/// `recovering` means the attached host is still resuming; `required_actions`
/// is the current approval snapshot of that host. Both are projected onto a
/// `sessions.list` page by the shared service. The camelCase wire shape is the
/// Cluster `overlay` action payload, so the executor and the dispatcher agree
/// on one encoding.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOverlay {
    pub recovering: bool,
    pub required_actions: Vec<Value>,
}

/// One session's command surface.
///
/// Implementations reject an unknown session with the same domain error the
/// public port uses; they never decide cross-session facts.
#[async_trait]
pub trait SessionCommands: Send + Sync {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError>;

    async fn get_session(&self, id: &LogicalId) -> Result<crate::domain::SessionView, SwarmError>;

    async fn update_session(
        &self,
        id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<crate::domain::SessionView, SwarmError>;

    async fn delete_session(&self, id: &LogicalId) -> Result<(), SwarmError>;

    async fn list_turns(&self, id: &LogicalId, window: TurnsWindow)
        -> Result<TurnPage, SwarmError>;

    async fn get_turn(&self, id: &LogicalId, turn_id: &str) -> Result<OfficialTurn, SwarmError>;

    async fn list_subagents(
        &self,
        id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError>;

    async fn get_subagent(
        &self,
        id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError>;

    async fn list_items(&self, id: &LogicalId, window: ItemsWindow)
        -> Result<ItemPage, SwarmError>;

    async fn accept_input(
        &self,
        id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<AcceptedInput, SwarmError>;

    /// Execute a turn this executor accepted.
    async fn run_pending_turn(&self, pending: PendingTurn) -> Result<(), SwarmError>;

    async fn respond_required_action(
        &self,
        id: &LogicalId,
        request_id: &str,
        decision: ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError>;

    /// Subscribe to an existing session; unknown sessions are `404`.
    async fn subscribe(
        &self,
        id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError>;

    /// Register a stream before create; must neither read rows nor activate.
    async fn open_stream(&self, id: &LogicalId) -> EventSubscription;

    /// Live approval snapshot for the list overlay; `None` when no host is live.
    ///
    /// A list probe is a read: it must not create a host, and an unreachable
    /// host is reported as `None` rather than failing the page.
    async fn live_overlay(&self, id: &LogicalId) -> Result<Option<SessionOverlay>, SwarmError>;

    /// Accept and execute in one call, the same convenience the public port
    /// offers. Production callers use the split form so `202` never waits.
    async fn submit_input(
        &self,
        id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        let accepted = self.accept_input(id, submission).await?;
        if let Some(pending) = accepted.pending_turn {
            self.run_pending_turn(pending).await?;
        }
        Ok(accepted.outcome)
    }
}

/// Handles are the unit of storage in [`super::ProductionSwarmService`]; this
/// impl forwards each command once instead of forcing every caller to unwrap.
#[async_trait]
impl<T: SessionCommands + ?Sized> SessionCommands for Arc<T> {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        (**self).create_session(command).await
    }

    async fn get_session(&self, id: &LogicalId) -> Result<crate::domain::SessionView, SwarmError> {
        (**self).get_session(id).await
    }

    async fn update_session(
        &self,
        id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<crate::domain::SessionView, SwarmError> {
        (**self).update_session(id, command).await
    }

    async fn delete_session(&self, id: &LogicalId) -> Result<(), SwarmError> {
        (**self).delete_session(id).await
    }

    async fn list_turns(
        &self,
        id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        (**self).list_turns(id, window).await
    }

    async fn get_turn(&self, id: &LogicalId, turn_id: &str) -> Result<OfficialTurn, SwarmError> {
        (**self).get_turn(id, turn_id).await
    }

    async fn list_subagents(
        &self,
        id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        (**self).list_subagents(id, window).await
    }

    async fn get_subagent(
        &self,
        id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        (**self).get_subagent(id, subagent_id).await
    }

    async fn list_items(
        &self,
        id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        (**self).list_items(id, window).await
    }

    async fn accept_input(
        &self,
        id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<AcceptedInput, SwarmError> {
        (**self).accept_input(id, submission).await
    }

    async fn run_pending_turn(&self, pending: PendingTurn) -> Result<(), SwarmError> {
        (**self).run_pending_turn(pending).await
    }

    async fn respond_required_action(
        &self,
        id: &LogicalId,
        request_id: &str,
        decision: ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        (**self)
            .respond_required_action(id, request_id, decision, input_id)
            .await
    }

    async fn subscribe(
        &self,
        id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        (**self).subscribe(id, start).await
    }

    async fn open_stream(&self, id: &LogicalId) -> EventSubscription {
        (**self).open_stream(id).await
    }

    async fn live_overlay(&self, id: &LogicalId) -> Result<Option<SessionOverlay>, SwarmError> {
        (**self).live_overlay(id).await
    }
}
