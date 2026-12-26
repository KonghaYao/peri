//! Shared production [`SwarmService`] over a session command port.
//!
//! Cross-session facts (`sessions.list`, metrics, environments, the live
//! sandbox overlay of `retrieve`) are decided here exactly once. Session
//! commands are handed to [`SessionCommands`], which is a local executor on
//! Mini and a Rivet dispatcher on Cluster; neither adapter decides them.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::{stream, StreamExt};

use crate::domain::{
    AgentMetrics, EnvironmentFilePage, EnvironmentFileRequest, EnvironmentFilesWindow,
    EnvironmentPage, EnvironmentsWindow, EventCursor, InputOutcome, InputSubmission, ItemPage,
    ItemsWindow, LogicalId, MetricsWindow, OfficialEnvironment, OfficialEnvironmentFile,
    OfficialSubagent, OfficialTurn, SessionPage, SessionState, SessionStatus, SessionView,
    SessionsWindow, SubagentPage, SubagentsWindow, SwarmError, TurnPage, TurnsWindow,
};
use crate::sandbox::SandboxClient;
use crate::service::{environments, usage};
use crate::store::{store_failure, SwarmStore};

use super::{
    ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EnvironmentFileStream,
    EventSubscription, SessionUpdateCommand, SwarmService,
};
use crate::dispatch::SessionCommands;

/// One production service for HTTP and Automation.
pub struct ProductionSwarmService<C> {
    store: Arc<dyn SwarmStore>,
    sandbox: Option<SandboxClient>,
    commands: C,
}

impl<C> ProductionSwarmService<C> {
    /// The executor rechecks the row under its own lock, including a delete
    /// concurrent with this read. Pre-create streaming deliberately skips this.
    async fn require_persisted(&self, logical_id: &LogicalId) -> Result<(), SwarmError> {
        let row = self
            .store
            .swarm_get_session(logical_id.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?;
        if row.is_none() {
            return Err(SwarmError::unknown_agent(logical_id.as_str()));
        }
        Ok(())
    }

    /// `commands` is the deployment's executor access: a local directory or a
    /// remote dispatcher. `store` and `sandbox` are the same deployment
    /// resources both use.
    #[must_use]
    pub fn with_commands(
        store: Arc<dyn SwarmStore>,
        sandbox: Option<SandboxClient>,
        commands: C,
    ) -> Self {
        Self {
            store,
            sandbox,
            commands,
        }
    }
}

impl<C: std::fmt::Debug> std::fmt::Debug for ProductionSwarmService<C> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProductionSwarmService")
            .field("sandbox", &self.sandbox.is_some())
            .field("commands", &self.commands)
            .finish_non_exhaustive()
    }
}

/// One `sessions.list` page probes at most this many live rows.
///
/// The overlay is a convenience projection and `retrieve` stays authoritative,
/// so a large page must not fan out one actor round trip per row.
const MAX_LIST_OVERLAY: usize = 32;

/// A stalled actor must not hold the whole list page open.
const LIST_OVERLAY_TIMEOUT: Duration = Duration::from_secs(1);

/// Only a row that can still own a live host carries overlay facts. Probing
/// `idle`/`stopped`/vault states would wake an executor just to answer `None`.
fn overlay_candidate(state: SessionState) -> bool {
    matches!(state, SessionState::Running | SessionState::Recovering)
}

#[async_trait]
impl<C: SessionCommands + 'static> SwarmService for ProductionSwarmService<C> {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        self.commands.create_session(command).await
    }

    async fn get_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        // An absent key must not create a new actor or directory generation.
        // In particular a completed DELETE can still be deregistering on a
        // different replica. A lookup failure is never proof of absence.
        self.require_persisted(logical_id).await?;
        self.commands.get_session(logical_id).await
    }

    /// `retrieve` adds the live sandbox state; no other projection probes it.
    async fn retrieve_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        let session = self.get_session(logical_id).await?;
        Ok(environments::with_live_sandbox(self.sandbox.as_ref(), session).await)
    }

    async fn list_sessions(&self, window: SessionsWindow) -> Result<SessionPage, SwarmError> {
        let mut page =
            crate::service::list_sessions_from_store(self.store.as_ref(), &window).await?;
        // A page owns a single deadline. Slow replicas must not multiply the
        // public latency by the number of sessions. Futures borrow the service
        // and are cancelled when the request is dropped.
        let deadline = tokio::time::Instant::now() + LIST_OVERLAY_TIMEOUT;
        let candidates: Vec<_> = page
            .data
            .iter()
            .enumerate()
            .filter(|(_, view)| overlay_candidate(view.state))
            .filter_map(|(index, view)| {
                LogicalId::parse(&view.logical_id)
                    .ok()
                    .map(|id| (index, id))
            })
            .take(MAX_LIST_OVERLAY)
            .collect();
        let mut probes = stream::iter(candidates)
            .map(|(index, id)| async move {
                let result =
                    tokio::time::timeout_at(deadline, self.commands.live_overlay(&id)).await;
                (index, id, result)
            })
            .buffer_unordered(MAX_LIST_OVERLAY);
        while let Some((index, id, result)) = probes.next().await {
            let view = &mut page.data[index];
            let overlay = match result {
                Ok(Ok(overlay)) => overlay,
                Ok(Err(error)) => {
                    tracing::warn!(logical_id = id.as_str(), code = error.code().as_str(), %error,
                        "list overlay failed; keeping persisted projection");
                    continue;
                }
                Err(_) => {
                    tracing::warn!(
                        logical_id = id.as_str(),
                        "list overlay reached page deadline"
                    );
                    continue;
                }
            };
            let Some(overlay) = overlay else {
                continue;
            };
            if overlay.recovering {
                view.state = SessionState::Running;
                view.status = SessionStatus::InProgress;
            }
            if overlay.required_actions.is_empty() {
                continue;
            }
            view.status = SessionStatus::RequiresAction;
            view.required_actions = overlay.required_actions;
        }
        Ok(page)
    }

    async fn update_session(
        &self,
        logical_id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        self.commands.update_session(logical_id, command).await
    }

    async fn delete_session(&self, logical_id: &LogicalId) -> Result<(), SwarmError> {
        self.commands.delete_session(logical_id).await
    }

    async fn list_turns(
        &self,
        logical_id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        self.commands.list_turns(logical_id, window).await
    }

    async fn get_turn(
        &self,
        logical_id: &LogicalId,
        turn_id: &str,
    ) -> Result<OfficialTurn, SwarmError> {
        self.commands.get_turn(logical_id, turn_id).await
    }

    async fn list_subagents(
        &self,
        logical_id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        self.commands.list_subagents(logical_id, window).await
    }

    async fn read_history(
        &self,
        id: &LogicalId,
        query: crate::domain::HistoryQuery,
    ) -> Result<crate::domain::HistoryPage, SwarmError> {
        self.commands.read_history(id, query).await
    }

    async fn get_subagent(
        &self,
        logical_id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        self.commands.get_subagent(logical_id, subagent_id).await
    }

    async fn agent_metrics(&self, window: MetricsWindow) -> Result<AgentMetrics, SwarmError> {
        usage::agent_metrics(self.store.as_ref(), &window).await
    }

    async fn accept_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.commands.accept_input(logical_id, submission).await
    }

    async fn submit_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.commands.submit_input(logical_id, submission).await
    }

    async fn list_items(
        &self,
        logical_id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        self.commands.list_items(logical_id, window).await
    }

    /// Unknown sessions are rejected here before any stream is opened; the
    /// executor checks again so a delete racing with the subscribe still 404s.
    async fn subscribe(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        self.require_persisted(logical_id).await?;
        self.commands.subscribe(logical_id, start).await
    }

    /// Pre-subscribe before create: no row read, no existence check, no
    /// activation. The executor only registers its channel; a registration
    /// failure is returned before the create can run.
    async fn open_stream(&self, logical_id: &LogicalId) -> Result<EventSubscription, SwarmError> {
        self.commands.open_stream(logical_id).await
    }

    async fn respond_required_action(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        decision: crate::domain::ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        self.commands
            .respond_required_action(logical_id, request_id, decision, input_id)
            .await
    }

    async fn create_environment(&self) -> Result<OfficialEnvironment, SwarmError> {
        environments::create(self.store.as_ref(), self.sandbox.as_ref()).await
    }

    async fn get_environment(
        &self,
        environment_id: &str,
    ) -> Result<OfficialEnvironment, SwarmError> {
        environments::get(self.store.as_ref(), self.sandbox.as_ref(), environment_id).await
    }

    async fn delete_environment(&self, environment_id: &str) -> Result<(), SwarmError> {
        environments::delete(self.store.as_ref(), self.sandbox.as_ref(), environment_id).await
    }

    async fn list_environments(
        &self,
        window: EnvironmentsWindow,
    ) -> Result<EnvironmentPage, SwarmError> {
        environments::list(self.store.as_ref(), self.sandbox.as_ref(), &window).await
    }

    async fn create_environment_file(
        &self,
        environment_id: &str,
        request: EnvironmentFileRequest,
    ) -> Result<OfficialEnvironmentFile, SwarmError> {
        environments::create_file(
            self.store.as_ref(),
            self.sandbox.as_ref(),
            environment_id,
            request,
        )
        .await
    }

    async fn list_environment_files(
        &self,
        environment_id: &str,
        window: EnvironmentFilesWindow,
    ) -> Result<EnvironmentFilePage, SwarmError> {
        environments::list_files(
            self.store.as_ref(),
            self.sandbox.as_ref(),
            environment_id,
            &window,
        )
        .await
    }

    async fn download_environment_file(
        &self,
        environment_id: &str,
        path: &str,
    ) -> Result<EnvironmentFileStream, SwarmError> {
        environments::download_file(
            self.store.as_ref(),
            self.sandbox.as_ref(),
            environment_id,
            path,
        )
        .await
    }
}

#[cfg(test)]
#[path = "production_test.rs"]
mod tests;
