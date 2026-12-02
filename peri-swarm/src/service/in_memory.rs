use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::{broadcast, Mutex as AsyncMutex};
use uuid::Uuid;

use super::official_items::item_page;
use super::{
    AcceptedInput, CreateSessionCommand, CreateSessionResult, EventSubscription, PendingTurn,
    SessionUpdateCommand, SwarmService,
};
use crate::config::SwarmConfig;
use crate::domain::official::{unix_from_rfc3339, unix_now};
use crate::domain::{
    new_root_session_id, turn_id_for_item, ActorKey, AgentMetrics, Disposition, EnvironmentKind,
    EnvironmentRef, ErrorCode, ErrorKind, EventCursor, InputKind, InputMode, InputOutcome,
    InputState, InputSubmission, ItemKind, ItemPage, ItemSource, ItemView, ItemsWindow, LogicalId,
    MetricsWindow, OfficialEvent, OfficialMessageItem, OfficialSession, OfficialSubagent,
    OfficialTurn, SessionPage, SessionState, SessionStatus, SessionView, SessionsWindow,
    StreamEvent, SubagentPage, SubagentsWindow, SwarmError, TurnEvent, TurnPage, TurnStatus,
    TurnView, TurnsWindow,
};
use crate::store::{
    store_failure, InputPut, StoreError, SwarmInputRow, SwarmItemRow, SwarmSessionPatch,
    SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
};

#[path = "in_memory_service_ops.rs"]
mod service_ops;

/// Deterministic fake turn policy. `Manual` leaves the turn `running` so tests
/// can exercise `turn_in_progress` and steer paths without a real model.
/// `Deferred` returns the pending turn from acceptance without executing it, so
/// tests can observe the `202`-before-terminal boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TurnPolicy {
    Immediate,
    Manual,
    Deferred,
}

#[derive(Clone, Debug)]
pub struct ServiceConfig {
    /// Deployment default model; a request that names a different model is
    /// rejected (`design §0.4-3`: one model per actor).
    pub model: Option<String>,
    pub turn_policy: TurnPolicy,
    pub channel_capacity: usize,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            model: None,
            turn_policy: TurnPolicy::Immediate,
            channel_capacity: 256,
        }
    }
}

impl ServiceConfig {
    #[must_use]
    pub fn from_deployment(config: &SwarmConfig) -> Self {
        Self {
            model: config.model.default_model.clone(),
            ..Self::default()
        }
    }
}

/// Observable call order for the fake; used by the `stream:true` ordering test.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ServiceCall {
    OpenStream(String),
    CreateSession(String),
    Subscribe(String),
    SubmitInput(String),
    ListItems(String),
}

#[derive(Clone, Debug)]
struct ActiveTurn {
    request_id: String,
    /// Internal turn identity derived from the user item that opened the turn.
    turn_id: String,
    started_at: String,
    /// Unix second when the turn opened; persisted and used for `turn.created`.
    created_at: i64,
}

#[derive(Clone, Debug)]
struct StreamHub {
    sender: broadcast::Sender<StreamEvent>,
    /// Session tail reported by SSE heartbeats; updated on every append.
    tail: Arc<AtomicU64>,
}

#[derive(Debug, Default)]
struct ServiceInner {
    channels: HashMap<String, StreamHub>,
    turns: HashMap<String, ActiveTurn>,
    calls: Vec<ServiceCall>,
}

/// S3 fake. Persists through any [`SwarmStore`], so the same test can swap in a
/// failing or remote implementation.
pub struct InMemorySwarmService {
    store: std::sync::Arc<dyn SwarmStore>,
    config: ServiceConfig,
    inner: Mutex<ServiceInner>,
    seq_lock: AsyncMutex<()>,
    // 防止 fake 的开轮写入与取消终态交错。
    turn_lock: AsyncMutex<()>,
}

impl std::fmt::Debug for InMemorySwarmService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InMemorySwarmService")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl SwarmService for InMemorySwarmService {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        self.record(ServiceCall::CreateSession(
            command.logical_id.as_str().to_owned(),
        ));
        let model = self.resolve_model(command.model.as_deref())?;
        let cwd = command.cwd.to_string_lossy().into_owned();

        if let Some(row) = self
            .store
            .swarm_get_session(command.logical_id.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?
        {
            if row.cwd != cwd {
                return Err(SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId already exists with a different cwd",
                )
                .with_details(json!({ "field": "cwd" })));
            }
            if let Some(requested) = command.instructions.as_deref() {
                if row.instructions.as_deref() != Some(requested) {
                    return Err(SwarmError::new(
                        ErrorKind::Conflict,
                        ErrorCode::IdentityConflict,
                        "logicalId already exists with different instructions",
                    )
                    .with_details(json!({ "field": "instructions" })));
                }
            }
            if command.mcp_tools != row.mcp_tools {
                return Err(SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId already exists with a different MCP tool declaration",
                )
                .with_details(json!({ "field": "tools" })));
            }
            if command.metadata_conflicts_with(&row.metadata) {
                return Err(SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId already exists with different metadata",
                )
                .with_details(json!({ "field": "metadata" })));
            }
            if command.prompt_cache_options_conflict_with(&row.prompt_cache_options) {
                return Err(SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId already exists with different prompt cache options",
                )
                .with_details(json!({ "field": "prompt_cache_options" })));
            }
            if model != row.model {
                return Err(SwarmError::new(
                    ErrorKind::BadRequest,
                    ErrorCode::ModelNotSupported,
                    "requested model differs from the session model",
                )
                .with_details(json!({
                    "configured": row.model,
                    "requested": model,
                })));
            }
            let mut pending_initial = None;
            if let Some(text) = command.initial_input.as_deref() {
                if row.state == SessionState::Running {
                    return Err(SwarmError::turn_in_progress());
                }
                pending_initial = self
                    .accept_initial_turn(
                        &command.logical_id,
                        text,
                        command.initial_input_id.as_deref(),
                        command.defer_initial_turn,
                    )
                    .await?;
            }
            let session = self.view_by_id(&command.logical_id).await?;
            return Ok(CreateSessionResult {
                session,
                created: false,
                pending_initial,
            });
        }

        let now = peri_time::now_utc_rfc3339();
        // The fake records the requested environment but never contacts Bun;
        // hosted allocation and workspace injection are actor behavior.
        let environment = match command.environment {
            EnvironmentKind::None => EnvironmentRef::none(),
            EnvironmentKind::OpenAiHosted => EnvironmentRef {
                kind: EnvironmentKind::OpenAiHosted,
                id: Some(
                    command
                        .environment_id
                        .clone()
                        .unwrap_or_else(|| format!("env_{}", Uuid::now_v7())),
                ),
            },
        };
        let row = SwarmSessionRow {
            logical_id: command.logical_id.as_str().to_owned(),
            root_session_id: command
                .root_session_id
                .clone()
                .unwrap_or_else(new_root_session_id),
            actor_key: ActorKey::new(command.logical_id.clone()).storage_key(),
            cwd,
            state: SessionState::Idle,
            model,
            instructions: command.instructions.clone(),
            mcp_tools: command.mcp_tools.clone(),
            agent_id: crate::domain::SESSION_AGENT_ROOT_ID.to_owned(),
            agent: crate::domain::SessionAgentAttributes::default(),
            environment,
            metadata: command.metadata_for_new_row(),
            prompt_cache_options: command.prompt_cache_options_for_new_row(),
            created_at: now.clone(),
            last_activity_at: now,
            last_item_seq: 0,
        };
        match self.store.swarm_upsert_session(row).await {
            Ok(()) => {}
            Err(StoreError::Conflict(_)) => {
                return Err(SwarmError::new(
                    ErrorKind::Conflict,
                    ErrorCode::IdentityConflict,
                    "logicalId was created concurrently with a different identity",
                )
                .with_details(json!({ "field": "logicalId" })));
            }
            Err(error) => return Err(store_failure("upsert_session", error)),
        }

        let mut pending_initial = None;
        if let Some(text) = command.initial_input.as_deref() {
            pending_initial = self
                .accept_initial_turn(
                    &command.logical_id,
                    text,
                    command.initial_input_id.as_deref(),
                    command.defer_initial_turn,
                )
                .await?;
        }
        let session = self.view_by_id(&command.logical_id).await?;
        Ok(CreateSessionResult {
            session,
            created: true,
            pending_initial,
        })
    }

    async fn get_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        self.view_by_id(logical_id).await
    }

    async fn list_sessions(&self, window: SessionsWindow) -> Result<SessionPage, SwarmError> {
        super::list_sessions_from_store(self.store.as_ref(), &window).await
    }

    async fn agent_metrics(&self, window: MetricsWindow) -> Result<AgentMetrics, SwarmError> {
        // The aggregate reads the same store the turns are persisted into, so
        // the fake service reports exactly what a real actor would.
        super::usage::agent_metrics(self.store.as_ref(), &window).await
    }

    async fn update_session(
        &self,
        logical_id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        let row = self.require_session(logical_id).await?;
        if self.with_inner(|inner| inner.turns.contains_key(logical_id.as_str())) {
            return Err(SwarmError::turn_in_progress_for_mutation(
                logical_id.as_str(),
            ));
        }
        if super::persisted_turn_resume_required(self.store.as_ref(), &row).await? {
            return Err(SwarmError::upstream_unavailable("session_resume_required"));
        }
        let model = match command.model.as_deref() {
            Some(requested) => {
                if requested.trim().is_empty() {
                    return Err(SwarmError::invalid_input("model must not be empty")
                        .with_details(json!({ "field": "agent.model" })));
                }
                self.resolve_model(Some(requested))?
            }
            None => None,
        };
        let metadata = command.metadata_patch();
        let prompt_cache_options = command.prompt_cache_patch();
        self.store
            .swarm_patch_session(SwarmSessionPatch {
                logical_id: logical_id.as_str().to_owned(),
                model,
                mcp_tools: command.mcp_tools,
                metadata,
                prompt_cache_options,
                last_activity_at: Some(peri_time::now_utc_rfc3339()),
            })
            .await
            .map_err(|error| store_failure("patch_session", error))?;
        self.view_by_id(logical_id).await
    }

    async fn delete_session(&self, logical_id: &LogicalId) -> Result<(), SwarmError> {
        let row = self.require_session(logical_id).await?;
        if self.with_inner(|inner| inner.turns.contains_key(logical_id.as_str())) {
            return Err(SwarmError::turn_in_progress_for_mutation(
                logical_id.as_str(),
            ));
        }
        if super::persisted_turn_resume_required(self.store.as_ref(), &row).await? {
            return Err(SwarmError::upstream_unavailable("session_resume_required"));
        }
        self.store
            .swarm_delete_session(logical_id.as_str())
            .await
            .map_err(|error| store_failure("delete_session", error))?;
        self.with_inner(|inner| {
            inner.turns.remove(logical_id.as_str());
            inner.channels.remove(logical_id.as_str());
        });
        Ok(())
    }

    async fn list_turns(
        &self,
        logical_id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        self.require_session(logical_id).await?;
        super::list_turns_from_store(self.store.as_ref(), logical_id.as_str(), &window).await
    }

    async fn get_turn(
        &self,
        logical_id: &LogicalId,
        turn_id: &str,
    ) -> Result<OfficialTurn, SwarmError> {
        self.require_session(logical_id).await?;
        super::get_turn_from_store(self.store.as_ref(), logical_id.as_str(), turn_id).await
    }

    /// The in-memory fake owns no Peri session store, so a known session has no
    /// subagents. It still validates the window (limit/order/after) the same way
    /// the actor path does.
    async fn list_subagents(
        &self,
        logical_id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        self.require_session(logical_id).await?;
        super::subagents::subagent_page(Vec::new(), logical_id.as_str(), "", &window)
    }

    async fn get_subagent(
        &self,
        logical_id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        self.require_session(logical_id).await?;
        super::subagents::subagent_by_id(Vec::new(), logical_id.as_str(), "", subagent_id)
    }

    async fn accept_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<AcceptedInput, SwarmError> {
        self.record(ServiceCall::SubmitInput(logical_id.as_str().to_owned()));
        self.require_session(logical_id).await?;
        if submission.is_empty() {
            return Err(SwarmError::empty_input());
        }
        let fingerprint = submission.fingerprint();
        let input_id = submission.input_id.clone();

        if let Some(existing) = self
            .store
            .swarm_get_input(logical_id.as_str(), &input_id)
            .await
            .map_err(|error| store_failure("get_input", error))?
        {
            if existing.fingerprint == fingerprint {
                let last_item_seq = self.last_seq(logical_id).await?;
                return Ok(AcceptedInput::settled(InputOutcome::new(
                    input_id,
                    Disposition::Existing,
                    submission.mode,
                    last_item_seq,
                )));
            }
            return Err(SwarmError::input_conflict(&input_id));
        }

        let row = self.require_session(logical_id).await?;
        let cancel_request = if submission.is_cancel() {
            self.with_inner(|inner| {
                inner
                    .turns
                    .get(logical_id.as_str())
                    .map(|active| active.request_id.clone())
            })
        } else {
            None
        };
        if submission.is_cancel() && cancel_request.is_none() {
            // 与 actor 的取消门禁一致：没有 live turn 但持久 turn 仍未完成时，
            // `session/cancel` 没有可达目标，不能只写一张“已受理”的收据。
            if super::persisted_turn_resume_required(self.store.as_ref(), &row).await? {
                return Err(SwarmError::upstream_unavailable("session_resume_required"));
            }
        }
        if submission.mode == InputMode::Turn
            && submission.kind == InputKind::User
            && row.state == SessionState::Running
        {
            return Err(SwarmError::turn_in_progress());
        }

        let receipt = SwarmInputRow {
            logical_id: logical_id.as_str().to_owned(),
            input_id: input_id.clone(),
            fingerprint: fingerprint.clone(),
            state: InputState::Accepted,
            created_at: peri_time::now_utc_rfc3339(),
        };
        match self.store.swarm_put_input(receipt).await {
            Ok(InputPut::Inserted) => {}
            Ok(InputPut::Existing(existing)) => {
                if existing.fingerprint != fingerprint {
                    return Err(SwarmError::input_conflict(&input_id));
                }
                let last_item_seq = self.last_seq(logical_id).await?;
                return Ok(AcceptedInput::settled(InputOutcome::new(
                    input_id,
                    Disposition::Existing,
                    submission.mode,
                    last_item_seq,
                )));
            }
            Err(error) => {
                tracing::warn!(error = %error, "swarm input receipt write failed");
                return Err(SwarmError::queue_unavailable("put_input"));
            }
        }

        let mut turn_id = None;
        if submission.kind == InputKind::User {
            // Recorded at acceptance, once per inputId (a replayed id takes the
            // `Existing` branch above). The fake never projects host history, so
            // this is the only user frame in the log.
            let (_, item_id) = self
                .record_user_input(logical_id, Some(&input_id), &submission.effective_text())
                .await?;
            turn_id = Some(turn_id_for_item(&item_id));
        }

        if let Some(request_id) = cancel_request {
            self.cancel_turn(logical_id, &request_id).await?;
        }
        if submission.kind == InputKind::Control || row.state == SessionState::Running {
            let last_item_seq = self.last_seq(logical_id).await?;
            return Ok(AcceptedInput::settled(InputOutcome::new(
                input_id,
                Disposition::Inserted,
                submission.mode,
                last_item_seq,
            )));
        }

        let Some(turn_id) = turn_id else {
            // A non-user input never opens a turn; the branch above returned it.
            let last_item_seq = self.last_seq(logical_id).await?;
            return Ok(AcceptedInput::settled(InputOutcome::new(
                input_id,
                Disposition::Inserted,
                submission.mode,
                last_item_seq,
            )));
        };
        // The deterministic fake completes the turn inside acceptance; its
        // HTTP response still reports `202` (there is no external model wait).
        // `Deferred` returns the work instead, so a test can observe that the
        // response does not wait for the terminal.
        if self.config.turn_policy == TurnPolicy::Deferred {
            let last_item_seq = self.last_seq(logical_id).await?;
            return Ok(AcceptedInput {
                outcome: InputOutcome::new(
                    input_id,
                    Disposition::Inserted,
                    submission.mode,
                    last_item_seq,
                ),
                pending_turn: Some(PendingTurn {
                    logical_id: logical_id.clone(),
                    text: submission.effective_text(),
                    turn_id,
                    vault_hold: None,
                }),
            });
        }
        let seq = self
            .run_turn(logical_id, &submission.effective_text(), &turn_id)
            .await?;
        Ok(AcceptedInput::settled(InputOutcome::new(
            input_id,
            Disposition::Inserted,
            submission.mode,
            seq,
        )))
    }

    async fn run_pending_turn(&self, pending: PendingTurn) -> Result<(), SwarmError> {
        self.run_turn(&pending.logical_id, &pending.text, &pending.turn_id)
            .await
            .map(|_| ())
    }

    async fn list_items(
        &self,
        logical_id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        self.record(ServiceCall::ListItems(logical_id.as_str().to_owned()));
        self.require_session(logical_id).await?;
        if window.limit == 0 || window.limit > ItemsWindow::MAX_LIMIT {
            return Err(SwarmError::invalid_query("limit must be within 1..=500"));
        }
        let last_item_seq = self.last_seq(logical_id).await?;
        item_page(self.store.as_ref(), logical_id, window, last_item_seq).await
    }

    async fn subscribe(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        self.record(ServiceCall::Subscribe(logical_id.as_str().to_owned()));
        self.require_session(logical_id).await?;
        let hub = self.hub_for(logical_id.as_str());
        let live = hub.sender.subscribe();
        let backlog = self.replay_after(logical_id, start).await?;
        hub.tail
            .fetch_max(self.last_seq(logical_id).await?, Ordering::Relaxed);
        Ok(EventSubscription::new(backlog, live, hub.tail))
    }

    async fn open_stream(&self, logical_id: &LogicalId) -> EventSubscription {
        self.record(ServiceCall::OpenStream(logical_id.as_str().to_owned()));
        let hub = self.hub_for(logical_id.as_str());
        // Best effort: a new session has no items; an existing one may have
        // history from before this stream was opened (`stream:true` create).
        if let Ok(last_seq) = self.store.swarm_last_seq(logical_id.as_str()).await {
            hub.tail.fetch_max(last_seq, Ordering::Relaxed);
        }
        let live = hub.sender.subscribe();
        EventSubscription::new(Vec::new(), live, hub.tail)
    }

    async fn respond_required_action(
        &self,
        _logical_id: &LogicalId,
        request_id: &str,
        _decision: crate::domain::ApprovalDecision,
        _input_id: Option<String>,
    ) -> Result<super::ApprovalReceipt, SwarmError> {
        // The fake never emits `requires_action`; an id can only be a stale or
        // fabricated one.
        Err(SwarmError::unknown_required_action(request_id))
    }
}

#[cfg(test)]
#[path = "in_memory_test.rs"]
mod tests;
