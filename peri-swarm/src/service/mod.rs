//! Service port consumed by the HTTP layer.
//!
//! S3 ships [`InMemorySwarmService`] as a deterministic fake. S4 replaces it
//! with an ACP-backed actor service that implements the same trait; the HTTP
//! layer never branches on which implementation is present.

pub mod agents;
pub(crate) mod automation_agent;
pub mod automations;
pub(crate) mod catalog;
pub(crate) mod environments;
mod in_memory;
pub(crate) mod official_items;
mod production;
#[path = "replay.rs"]
mod replay;
pub(crate) mod session_agent;
pub use crate::dispatch::{SessionCommands, SessionOverlay};
pub(crate) mod session_vaults;
pub(crate) mod subagents;
pub(crate) mod templates;
pub(crate) mod usage;

pub use in_memory::{InMemorySwarmService, ServiceCall, ServiceConfig, TurnPolicy};
pub use production::ProductionSwarmService;
#[cfg(test)]
pub(crate) use replay::{classify_row, ReplayTurn, RowFrame};
pub use replay::{replay_backlog, resolve_window_after};
pub(crate) use replay::{
    settle_orphan_approvals, turn_at_cursor, user_opens_turn, TURN_LOOKBACK_LIMIT,
};

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

pub use crate::domain::approval::ApprovalReceipt;

use crate::domain::{
    AgentMetrics, EnvironmentFilePage, EnvironmentFileRequest, EnvironmentFilesWindow,
    EnvironmentKind, EnvironmentPage, EnvironmentsWindow, EventCursor, InputOutcome,
    InputSubmission, ItemPage, ItemsWindow, LogicalId, McpToolSpec, MetricsWindow,
    OfficialEnvironment, OfficialEnvironmentFile, OfficialEvent, OfficialMessageItem,
    OfficialSession, OfficialSubagent, OfficialTurn, PromptCacheOptions, SessionPage, SessionState,
    SessionStatus, SessionView, SessionsWindow, StreamEvent, SubagentPage, SubagentsWindow,
    SwarmError, TurnPage, TurnStatus, TurnsWindow,
};
use crate::store::{store_failure, SwarmSessionRow, SwarmStore};

/// Fully validated create command. The HTTP layer owns request parsing and cwd
/// normalization; the service owns identity and turn semantics.
#[derive(Clone, Debug)]
pub struct CreateSessionCommand {
    pub logical_id: LogicalId,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub instructions: Option<String>,
    /// Caller-declared MCP tools, already normalized by the HTTP layer. S8a
    /// persists and compares them; ACP injection is S8a2 (`design §5.1`).
    pub mcp_tools: Vec<McpToolSpec>,
    /// Caller metadata, validated by the HTTP layer.
    ///
    /// Tri-state so an attach can tell an omitted field (keep the stored
    /// value) from an explicit `{}`/`null` (assert "no metadata"). Only a
    /// provided value that differs from the stored one is an identity
    /// conflict.
    pub metadata: UpdateField<BTreeMap<String, String>>,
    /// Session-default prompt cache lifetime, validated by the HTTP layer.
    /// Same omission/clear/value distinction as [`Self::metadata`].
    pub prompt_cache_options: UpdateField<PromptCacheOptions>,
    pub initial_input: Option<String>,
    /// Idempotency receipt key of [`Self::initial_input`]. A replay with the
    /// same key records no second user item and opens no second turn; `None`
    /// keeps the best-effort semantics of an interactive create.
    pub initial_input_id: Option<String>,
    /// Saved-agent selector resolved against the registry inside the session
    /// owner. `None` keeps the historical inline/root create.
    pub saved_agent: Option<crate::domain::SavedAgentSelection>,
    pub environment: EnvironmentKind,
    /// Caller-supplied hosted environment id (`environment.environment_id`).
    /// Only meaningful with [`EnvironmentKind::OpenAiHosted`]; an omitted id
    /// mints `env_<uuid>` at the actor.
    pub environment_id: Option<String>,
    pub vault_ids: crate::vaults::session::VaultIds,
    pub vault_allowed_domains: Option<Vec<String>>,
    /// Root ACP session id reserved by the caller (S5 gateway). A trusted host
    /// generates it before routing to the actor so a retried create addresses
    /// the same identity; `None` keeps the S4 behavior (service generates one).
    pub root_session_id: Option<String>,
    /// Internal `stream:true` switch: record and hand off the initial input,
    /// then answer without waiting for the turn. Every other create waits for
    /// the first turn's terminal, so its errors surface as the HTTP status.
    ///
    /// Both modes write the same receipt (`initial:<rootSessionId>` for a
    /// create without a caller key), deterministic user item and queued turn
    /// reservation; only the wait differs.
    pub defer_initial_turn: bool,
}

impl CreateSessionCommand {
    /// Metadata to persist for a new row: omission, explicit `null` and `{}`
    /// all mean "no metadata" on create.
    #[must_use]
    pub fn metadata_for_new_row(&self) -> BTreeMap<String, String> {
        match &self.metadata {
            UpdateField::Set(metadata) => metadata.clone(),
            UpdateField::Keep | UpdateField::Clear => BTreeMap::new(),
        }
    }

    /// Prompt cache options to persist for a new row (same rule as
    /// [`Self::metadata_for_new_row`]).
    #[must_use]
    pub fn prompt_cache_options_for_new_row(&self) -> Option<PromptCacheOptions> {
        match &self.prompt_cache_options {
            UpdateField::Set(options) => Some(*options),
            UpdateField::Keep | UpdateField::Clear => None,
        }
    }

    /// Whether an attach request's metadata disagrees with the stored value.
    ///
    /// Omission keeps the stored value (`false`). An explicit value, including
    /// `null`/`{}`, must equal it; only a difference is an identity conflict.
    #[must_use]
    pub fn metadata_conflicts_with(&self, stored: &BTreeMap<String, String>) -> bool {
        match &self.metadata {
            UpdateField::Keep => false,
            UpdateField::Clear => !stored.is_empty(),
            UpdateField::Set(metadata) => metadata != stored,
        }
    }

    /// Whether an attach request's prompt cache options disagree with the
    /// stored value; `null` means "unset".
    #[must_use]
    pub fn prompt_cache_options_conflict_with(&self, stored: &Option<PromptCacheOptions>) -> bool {
        match &self.prompt_cache_options {
            UpdateField::Keep => false,
            UpdateField::Clear => stored.is_some(),
            UpdateField::Set(options) => stored.as_ref() != Some(options),
        }
    }
}

/// Tri-state write shared with the Agents resources.
///
/// Defined in [`crate::domain::patch`] so the domain row types do not depend on
/// this service module; re-exported here because `sessions.update` has always
/// named it through [`crate::service`].
pub use crate::domain::UpdateField;

/// Fully validated `sessions.update` command (official `SessionUpdateParams`).
///
/// `None` keeps the stored value for `model`/`mcp_tools`; the tri-state fields
/// distinguish omission, explicit `null` (clear) and a replacement.
#[derive(Clone, Debug, Default)]
pub struct SessionUpdateCommand {
    pub model: Option<String>,
    pub mcp_tools: Option<Vec<McpToolSpec>>,
    pub metadata: UpdateField<BTreeMap<String, String>>,
    pub prompt_cache_options: UpdateField<PromptCacheOptions>,
    pub vault_ids: crate::vaults::session::VaultIds,
}

impl SessionUpdateCommand {
    /// Whether the update changes the ACP host configuration (`model` or
    /// `mcpServers`). Such a change requires a host restart to take effect.
    #[must_use]
    pub fn changes_host(&self) -> bool {
        self.model.is_some() || self.mcp_tools.is_some()
    }

    /// Store-level prompt cache write.
    #[must_use]
    pub fn prompt_cache_patch(&self) -> Option<Option<PromptCacheOptions>> {
        match self.prompt_cache_options {
            UpdateField::Keep => None,
            UpdateField::Clear => Some(None),
            UpdateField::Set(options) => Some(Some(options)),
        }
    }

    /// Store-level metadata write; `Clear` becomes an empty replacement.
    #[must_use]
    pub fn metadata_patch(&self) -> Option<BTreeMap<String, String>> {
        match &self.metadata {
            UpdateField::Keep => None,
            UpdateField::Clear => Some(BTreeMap::new()),
            UpdateField::Set(metadata) => Some(metadata.clone()),
        }
    }
}

/// Create response payload shared by the in-memory fake and the actor.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionResult {
    pub session: SessionView,
    pub created: bool,
}

/// Per-session active subscription budget (D6).
///
/// It counts live viewers of one session and is independent of the engine's
/// live-callback start limit: a session may hold 32 streams while the actor
/// still admits callbacks at its own pace.
pub const DEFAULT_MAX_SUBSCRIPTIONS: usize = 32;

/// Live receiver of one [`EventSubscription`].
///
/// The receiver owns the streaming half of the subscription. When the session
/// generation ends (delete, sleep, or a replaced host), the hub signals through
/// [`Self::ending`]'s watch channel, so the stream ends promptly even if a
/// stale writer (the item log of a runtime that is being torn down) still
/// holds a broadcast sender clone. The watch value is the terminal `gap`
/// reason: `None` means a plain EOF (the process is simply going away).
///
/// `release` is the scoped-activity callback of the owning session executor:
/// it must run when this receiver goes away, including a dropped HTTP body.
pub struct SubscriptionStream {
    live: broadcast::Receiver<StreamEvent>,
    end: Option<tokio::sync::watch::Receiver<Option<crate::domain::GapReason>>>,
    release: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Process-level lag counter; `None` for detached readers (transport hop,
    /// tests) that do not belong to a session executor.
    lag: Option<crate::observability::LifecycleCounters>,
}

impl std::fmt::Debug for SubscriptionStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SubscriptionStream")
            .field("ending", &self.end.is_some())
            .field("released", &self.release.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for SubscriptionStream {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

impl SubscriptionStream {
    /// A receiver without a generation signal; the broadcast sender going away
    /// is the only end condition (test doubles and detached readers).
    #[must_use]
    pub fn detached(live: broadcast::Receiver<StreamEvent>) -> Self {
        Self {
            live,
            end: None,
            release: None,
            lag: None,
        }
    }

    /// A receiver that ends as soon as `end` flips or its sender is dropped.
    #[must_use]
    pub(crate) fn ending(
        live: broadcast::Receiver<StreamEvent>,
        end: tokio::sync::watch::Receiver<Option<crate::domain::GapReason>>,
    ) -> Self {
        Self {
            live,
            end: Some(end),
            release: None,
            lag: None,
        }
    }

    /// Run `release` once when this receiver is dropped (owner activity scope).
    #[must_use]
    pub(crate) fn with_release(mut self, release: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.release = Some(release);
        self
    }

    /// Report broadcast lag into the process-level counter.
    #[must_use]
    pub(crate) fn with_lag_counter(
        mut self,
        counters: crate::observability::LifecycleCounters,
    ) -> Self {
        self.lag = Some(counters);
        self
    }

    /// The terminal reason written by the generation owner, if any.
    ///
    /// Read after [`Self::recv`] returned `Closed`: the stream reports a
    /// terminal `gap` when a reason exists and a plain EOF otherwise.
    #[must_use]
    pub(crate) fn end_reason(&self) -> Option<crate::domain::GapReason> {
        self.end.as_ref().and_then(|end| *end.borrow())
    }

    /// Next live event; `Closed` once the sender or the generation ends.
    pub async fn recv(&mut self) -> Result<StreamEvent, broadcast::error::RecvError> {
        let Self { live, end, lag, .. } = self;
        let Some(end) = end.as_mut() else {
            return record_lag(lag.as_ref(), live.recv().await);
        };
        if end.borrow().is_some() {
            return Err(broadcast::error::RecvError::Closed);
        }
        let received = tokio::select! {
            biased;
            // 代次结束优先于队列中尚未消费的帧：删除/休眠必须立刻 EOF。
            changed = end.changed() => {
                let _ = changed;
                Err(broadcast::error::RecvError::Closed)
            }
            received = live.recv() => received,
        };
        record_lag(lag.as_ref(), received)
    }

    /// Non-blocking variant of [`Self::recv`].
    pub fn try_recv(&mut self) -> Result<StreamEvent, broadcast::error::TryRecvError> {
        if let Some(end) = self.end.as_ref() {
            if end.borrow().is_some() {
                return Err(broadcast::error::TryRecvError::Closed);
            }
        }
        let received = self.live.try_recv();
        if let Err(broadcast::error::TryRecvError::Lagged(skipped)) = &received {
            if let Some(counters) = &self.lag {
                counters.lag_recorded(*skipped);
            }
        }
        received
    }
}

fn record_lag(
    counters: Option<&crate::observability::LifecycleCounters>,
    received: Result<StreamEvent, broadcast::error::RecvError>,
) -> Result<StreamEvent, broadcast::error::RecvError> {
    if let Err(broadcast::error::RecvError::Lagged(skipped)) = &received {
        if let Some(counters) = counters {
            counters.lag_recorded(*skipped);
        }
    }
    received
}

/// A live SSE subscription: persisted backlog first, then broadcast events.
///
/// Implementations must create the broadcast receiver **before** reading the
/// backlog so no event can fall between replay and live delivery.
///
/// `start` is the durable position the caller registered with; it is the
/// initial dedupe cursor. The caller's cursor is never re-derived from the
/// tail: `tail` is progress information only.
///
/// `tail` is the session's current `MAX(seq)`, shared with the writer that
/// appends items. The SSE heartbeat reports it, so a client can distinguish
/// "no new items" from "the session is still progressing". It is progress
/// information only: the resume cursor stays the `seq` of a delivered item.
#[derive(Debug)]
pub struct EventSubscription {
    backlog: Vec<StreamEvent>,
    live: SubscriptionStream,
    tail: Arc<AtomicU64>,
    start: u64,
}

impl EventSubscription {
    #[must_use]
    pub fn new(
        backlog: Vec<StreamEvent>,
        live: broadcast::Receiver<StreamEvent>,
        tail: Arc<AtomicU64>,
    ) -> Self {
        Self::starting_at(backlog, SubscriptionStream::detached(live), tail, 0)
    }

    /// Same as [`Self::new`] with an explicit durable start position.
    #[must_use]
    pub(crate) fn starting_at(
        backlog: Vec<StreamEvent>,
        live: SubscriptionStream,
        tail: Arc<AtomicU64>,
        start: u64,
    ) -> Self {
        Self {
            backlog,
            live,
            tail,
            start,
        }
    }

    /// Shared handle to the session tail; readers observe appends live.
    #[must_use]
    pub fn tail(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.tail)
    }

    /// Durable position the subscription was registered with.
    #[must_use]
    pub(crate) fn start(&self) -> u64 {
        self.start
    }

    #[must_use]
    pub fn into_parts(self) -> (Vec<StreamEvent>, SubscriptionStream) {
        (self.backlog, self.live)
    }

    #[must_use]
    pub fn backlog(&self) -> &[StreamEvent] {
        &self.backlog
    }
}

/// Project one persisted row into the public session shape.
///
/// `turn` is the live in-process turn slot: its presence is what makes
/// `status=in_progress` even before the row state catches up.
#[must_use]
pub(crate) fn project_session(
    row: &SwarmSessionRow,
    turn: Option<crate::domain::TurnView>,
    sandbox: Option<crate::domain::SandboxView>,
    required_actions: Vec<serde_json::Value>,
    vault_ids: Vec<String>,
) -> SessionView {
    let status = crate::domain::SessionStatus::project(
        row.state,
        turn.is_some(),
        !required_actions.is_empty(),
    );
    // Older rows stored the logical id even for `none`; the official shape has
    // only `type`, so normalize on projection instead of leaking that id.
    let mut environment = row.environment.clone();
    if environment.kind == EnvironmentKind::None {
        environment.id = None;
    }
    // 公开的 `cwd` 是工具实际执行目录：hosted 会话绑定沙箱后就是
    // `sandbox.workspacePath`。持久行的 `cwd` 仍是内部运行目录（子进程 cwd、
    // `session/new.cwd` 与身份冲突判定），只在没有沙箱绑定时回落。
    let cwd = sandbox
        .as_ref()
        .and_then(|view| view.workspace_path.clone())
        .unwrap_or_else(|| row.cwd.clone());
    SessionView {
        id: row.logical_id.clone(),
        object: "agent.session".to_owned(),
        logical_id: row.logical_id.clone(),
        root_session_id: row.root_session_id.clone(),
        cwd,
        state: row.state,
        status,
        turn: turn.unwrap_or_default(),
        last_item_seq: row.last_item_seq,
        created_at: crate::domain::official::unix_from_rfc3339(&row.created_at),
        last_active_at: crate::domain::official::unix_from_rfc3339(&row.last_activity_at),
        agent: row.agent_resource(),
        environment,
        sandbox,
        required_actions,
        vault_ids,
        spend_control: Default::default(),
        usage: None,
        error: None,
        metadata: row.metadata.clone(),
        prompt_cache_options: row.prompt_cache_options,
    }
}

/// Project the booked sandbox environment without contacting the service
/// (`design §4.5`).
pub(crate) async fn sandbox_view(
    store: &dyn SwarmStore,
    row: &SwarmSessionRow,
) -> Result<Option<crate::domain::SandboxView>, SwarmError> {
    if row.environment.kind != EnvironmentKind::OpenAiHosted {
        return Ok(None);
    }
    let Some(env_id) = row.environment.id.as_deref() else {
        return Ok(None);
    };
    let binding = store
        .swarm_get_binding(env_id)
        .await
        .map_err(|error| store_failure("get_binding", error))?;
    Ok(binding.map(|binding| crate::domain::SandboxView {
        logical_env_id: binding.logical_env_id,
        sandbox_id: Some(binding.sandbox_id),
        run_id: binding.last_run_id,
        state: None,
        workspace_path: Some(binding.workspace_path),
    }))
}

/// One `sessions.list` page from the store (shared by both services).
pub(crate) async fn list_sessions_from_store(
    store: &dyn SwarmStore,
    window: &SessionsWindow,
) -> Result<SessionPage, SwarmError> {
    if window.limit == 0 || window.limit > SessionsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            SessionsWindow::MAX_LIMIT
        )));
    }
    let mut rows = store
        .swarm_list_sessions(window)
        .await
        .map_err(|error| store_failure("list_sessions", error))?;
    let probe = rows.len();
    rows.truncate(window.limit as usize);
    let has_more = probe > rows.len();
    let next_cursor = has_more
        .then(|| rows.last().map(|row| row.logical_id.clone()))
        .flatten();
    let mut mounts = session_vaults::public_mounts(store, &rows).await;
    let mut data = Vec::with_capacity(rows.len());
    for row in &rows {
        let sandbox = sandbox_view(store, row).await?;
        let vault_ids = mounts.remove(&row.logical_id).unwrap_or_default();
        data.push(
            project_session_with_error(store, row, None, sandbox, Vec::new(), vault_ids).await,
        );
    }
    Ok(SessionPage::new(data, has_more, next_cursor))
}

/// One `turns.list` page from the store (shared by both services).
pub(crate) async fn list_turns_from_store(
    store: &dyn SwarmStore,
    logical_id: &str,
    window: &TurnsWindow,
) -> Result<TurnPage, SwarmError> {
    if window.limit == 0 || window.limit > TurnsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            TurnsWindow::MAX_LIMIT
        )));
    }
    if let Some(after) = window.after.as_deref() {
        let exists = store
            .swarm_get_turn(logical_id, after)
            .await
            .map_err(|error| store_failure("get_turn", error))?
            .is_some();
        if !exists {
            return Err(
                SwarmError::invalid_query("after must name a turn of this session")
                    .with_details(json!({ "field": "after", "received": after })),
            );
        }
    }
    let mut rows = store
        .swarm_turn_page(logical_id, window)
        .await
        .map_err(|error| store_failure("turn_page", error))?;
    let probe = rows.len();
    rows.truncate(window.limit as usize);
    let has_more = probe > rows.len();
    let next_cursor = has_more
        .then(|| rows.last().map(|row| row.turn_id.clone()))
        .flatten();
    let data = rows
        .iter()
        .map(crate::store::SwarmTurnRow::to_official)
        .collect();
    Ok(TurnPage::new(data, has_more, next_cursor))
}

/// One `turns.retrieve` read; a turn of another session is not found.
pub(crate) async fn get_turn_from_store(
    store: &dyn SwarmStore,
    logical_id: &str,
    turn_id: &str,
) -> Result<OfficialTurn, SwarmError> {
    store
        .swarm_get_turn(logical_id, turn_id)
        .await
        .map_err(|error| store_failure("get_turn", error))?
        .map(|row| row.to_official())
        .ok_or_else(|| {
            SwarmError::new(
                crate::domain::ErrorKind::NotFound,
                crate::domain::ErrorCode::UnknownAgent,
                "unknown turn for this session",
            )
            .with_details(json!({ "logicalId": logical_id, "turnId": turn_id }))
        })
}

/// Whether the persisted session still owns an unfinished turn.
///
/// A crash between the opening write and the terminal leaves `state=running`; a
/// crash that reset the session row first can leave an open turn row behind.
/// Either fact means the session must be resumed, not mutated or deleted.
///
/// This is the single admission rule shared by `ensure_live` and the
/// update/delete paths: callers that already hold a live turn answer
/// `409 turn_in_progress` themselves and only reach this probe when the runtime
/// has no turn.
pub(crate) async fn persisted_turn_resume_required(
    store: &dyn SwarmStore,
    row: &SwarmSessionRow,
) -> Result<bool, SwarmError> {
    if row.state == SessionState::Running {
        return Ok(true);
    }
    store
        .swarm_has_open_turn(&row.logical_id)
        .await
        .map_err(|error| store_failure("has_open_turn", error))
}

/// Why an open turn lost its owner. The message is the public `turn.error`
/// text; both causes use the existing `internal_error` code so callers keep one
/// shape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TurnSettlement {
    /// The lost host's turns: the next attach settles them before ACP resumes.
    Interrupted,
    /// A single-process host exited or restarted; no runner can still own them.
    HostExited,
}

impl TurnSettlement {
    #[must_use]
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Interrupted => "the turn was interrupted before it reached a terminal",
            Self::HostExited => "the host exited before the turn reached a terminal",
        }
    }

    #[must_use]
    fn error(self) -> serde_json::Value {
        json!({ "code": "internal_error", "message": self.message() })
    }
}

/// Close every open turn of one session and, when the row was left `running`,
/// return it to `idle`.
///
/// This is the single settlement rule shared by interrupted host attachment, read-side
/// reconciliation, and the Mini startup/shutdown scans. Ownership proof stays
/// with the caller: call this only when the process can show that no live turn
/// owns the rows (a single-process restart, a closed host, or a runtime whose
/// live slot and in-memory turn are both empty).
///
/// `force_idle` matches the attach path's historical contract: it returns the
/// row to `idle` even when no turn row was open. Other callers pass `false` and
/// only reset a durable `running` row.
pub(crate) async fn settle_ownerless_turns(
    store: &dyn SwarmStore,
    row: &SwarmSessionRow,
    cause: TurnSettlement,
    force_idle: bool,
) -> Result<u64, SwarmError> {
    let closed = store
        .swarm_close_open_turns(
            &row.logical_id,
            TurnStatus::Failed,
            crate::domain::official::unix_now(),
            Some(cause.error()),
        )
        .await
        .map_err(|error| store_failure("close_open_turns", error))?;
    if force_idle || row.state == SessionState::Running {
        let last_item_seq = store
            .swarm_last_seq(&row.logical_id)
            .await
            .map_err(|error| store_failure("last_seq", error))?;
        store
            .swarm_update_session(crate::store::SwarmSessionUpdate {
                logical_id: row.logical_id.clone(),
                state: SessionState::Idle,
                last_item_seq,
                last_activity_at: peri_time::now_utc_rfc3339(),
            })
            .await
            .map_err(|error| store_failure("update_session", error))?;
    }
    Ok(closed)
}

/// Upper bound of the projected `session.error`.
///
/// The field is a diagnostic, not a transcript: it keeps the message only, drops
/// control characters, and never grows with a provider stack trace.
const MAX_SESSION_ERROR_CHARS: usize = 512;

/// Bounded public text of one persisted turn error (`{code, message}`).
#[must_use]
pub(crate) fn turn_error_message(error: &serde_json::Value) -> Option<String> {
    let message = error.get("message")?.as_str()?;
    let bounded: String = message
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(MAX_SESSION_ERROR_CHARS)
        .collect();
    (!bounded.trim().is_empty()).then(|| bounded.trim().to_owned())
}

/// Project one persisted row and fill `error` from its latest failed turn.
///
/// Official `AgentSession.error` is `null` unless the session is failed; before
/// this projection a failed row still reported `null`. The lookup is
/// best-effort: losing the diagnostic must not make `sessions.retrieve`/`list`
/// fail, so a store error is logged and the field stays `null`.
pub(crate) async fn project_session_with_error(
    store: &dyn SwarmStore,
    row: &SwarmSessionRow,
    turn: Option<crate::domain::TurnView>,
    sandbox: Option<crate::domain::SandboxView>,
    required_actions: Vec<serde_json::Value>,
    vault_ids: Vec<String>,
) -> SessionView {
    let mut view = project_session(row, turn, sandbox, required_actions, vault_ids);
    if view.status == SessionStatus::Failed {
        match store.swarm_latest_failed_turn(&row.logical_id).await {
            Ok(Some(turn)) => {
                view.error = turn.error.as_ref().and_then(turn_error_message);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(
                logical_id = %row.logical_id,
                error = %error,
                "swarm session error projection could not read the latest failed turn"
            ),
        }
    }
    view
}

/// Streaming body of one hosted environment file read for `upload_artifact`.
pub type EnvironmentFileStream = BoxStream<'static, Result<bytes::Bytes, std::io::Error>>;

/// Typed port between HTTP and the session runtime (S4 actor / S3 fake).
#[async_trait]
pub trait SwarmService: Send + Sync {
    /// Create or reuse the session.
    ///
    /// [`CreateSessionCommand::defer_initial_turn`] still writes the receipt,
    /// user item and turn reservation; only the caller's wait differs. The
    /// first turn is owned by the executor's managed handoff and is never
    /// returned across the port.
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError>;

    async fn get_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError>;

    /// HTTP retrieve 可补充有界的沙箱实时状态，其它会话投影不访问桥。
    async fn retrieve_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        self.get_session(logical_id).await
    }

    /// `sessions.list`: one id-keyset page with optional metadata/agent filters.
    async fn list_sessions(&self, window: SessionsWindow) -> Result<SessionPage, SwarmError>;

    /// `sessions.update`: replace the mutable official fields.
    ///
    /// A live turn owns the session (`409 turn_in_progress`). A model or MCP
    /// tools change restarts the ACP host, because both are fixed at
    /// `session/new`; the next interaction reattaches with the new values.
    async fn update_session(
        &self,
        logical_id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError>;

    /// `sessions.delete`: remove every Swarm row and invalidate live runtime
    /// state so a later create with the same id starts clean.
    async fn delete_session(&self, logical_id: &LogicalId) -> Result<(), SwarmError>;

    /// `sessions.turns.list`: one `(created_at, turn_id)` keyset page.
    async fn list_turns(
        &self,
        logical_id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError>;

    /// `sessions.turns.retrieve`; a turn of another session is `404`.
    async fn get_turn(
        &self,
        logical_id: &LogicalId,
        turn_id: &str,
    ) -> Result<OfficialTurn, SwarmError>;

    /// `sessions.subagents.list`: one `(opened_at, id)` keyset page over the
    /// root's whole child tree, including nested and closed children.
    async fn list_subagents(
        &self,
        logical_id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError>;

    async fn read_history(
        &self,
        _id: &LogicalId,
        query: crate::domain::HistoryQuery,
    ) -> Result<crate::domain::HistoryPage, SwarmError> {
        Err(SwarmError::unsupported_resource(query.resource()))
    }

    /// `sessions.subagents.retrieve`; an id outside this session is `404`.
    async fn get_subagent(
        &self,
        logical_id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError>;

    /// `GET /v1/agents/metrics`: per-session token totals for one bounded
    /// window. The aggregate comes from persisted turn usage, so it survives
    /// restarts and never counts a replayed `usage_update` twice.
    async fn agent_metrics(&self, window: MetricsWindow) -> Result<AgentMetrics, SwarmError>;

    /// Durably accept one input: idempotency resolution, receipt write, the
    /// user item, and the turn reservation.
    ///
    /// The response is a receipt: execution belongs to the session executor's
    /// managed turn task, which the port never exposes. A same-key replay
    /// returns the original outcome without executing or appending a second
    /// item.
    async fn accept_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError>;

    /// Accept and wait for the turn terminal (Mini), or return once the input
    /// is handed off when the implementation is a remote dispatcher.
    async fn submit_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError>;

    async fn list_items(
        &self,
        logical_id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError>;

    /// Subscribe to an existing session; unknown sessions are `404 unknown_agent`.
    ///
    /// [`EventCursor::Tail`] means the caller supplied no cursor: the
    /// subscription carries live events only and never replays an older turn.
    async fn subscribe(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError>;

    /// Register a stream before `POST /sessions` executes the first turn.
    /// Must not create or touch session rows.
    ///
    /// Failure is reported **before** the create runs, so the HTTP layer can
    /// answer with a JSON error instead of a `200` SSE body that ends at once.
    /// A session over its subscription budget fails with `503
    /// upstream_unavailable` and `reason=subscription_budget_exhausted`.
    async fn open_stream(&self, logical_id: &LogicalId) -> Result<EventSubscription, SwarmError>;

    /// Answer one pending MCP approval (`agent.session.input.mcp_approval_request_result`).
    ///
    /// Implementations that never project `requires_action` (the in-memory fake)
    /// reject every id as unknown instead of pretending to settle it.
    async fn respond_required_action(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        decision: crate::domain::ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError>;

    /// Official `environments.create`: reserve one standalone hosted
    /// environment (`env_<uuidv7>`) without starting SRT.
    ///
    /// The default refuses with `503 sandbox_bridge_unavailable`: the
    /// in-memory fake owns no sandbox service, and an environment must never be
    /// invented without the bridge that hosts its workspace.
    async fn create_environment(&self) -> Result<OfficialEnvironment, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable("create_environment"))
    }

    /// Official `environments.retrieve`: observe one known environment.
    ///
    /// An unknown id is `404 unknown_environment`; an existing binding whose
    /// bridge entry is gone projects as `failed` (`sandbox_not_found`).
    async fn get_environment(
        &self,
        _environment_id: &str,
    ) -> Result<OfficialEnvironment, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable("get_environment"))
    }

    /// Peri 扩展：停止并移除没有 hosted session 引用的环境。
    async fn delete_environment(&self, environment_id: &str) -> Result<(), SwarmError> {
        Err(SwarmError::unknown_environment(environment_id))
    }

    /// Official `environments.list`: one id-keyset page.
    ///
    /// Every item is observed through the bridge, so a bridge failure fails the
    /// page with `503` instead of returning a partly invented status.
    async fn list_environments(
        &self,
        _window: EnvironmentsWindow,
    ) -> Result<EnvironmentPage, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable("list_environments"))
    }

    /// Official `environments.files.create` (inline only).
    ///
    /// The default refuses with `503 sandbox_bridge_unavailable`: a file can
    /// only be written through the bridge that owns the workspace.
    async fn create_environment_file(
        &self,
        _environment_id: &str,
        _request: EnvironmentFileRequest,
    ) -> Result<OfficialEnvironmentFile, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable(
            "create_environment_file",
        ))
    }

    /// Official `environments.files.list`.
    async fn list_environment_files(
        &self,
        _environment_id: &str,
        _window: EnvironmentFilesWindow,
    ) -> Result<EnvironmentFilePage, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable(
            "list_environment_files",
        ))
    }

    /// Stream one file from a hosted environment workspace for
    /// `upload_artifact`.
    ///
    /// The default refuses with `503 sandbox_bridge_unavailable`: an offline
    /// fake owns no sandbox service and must not invent file bytes.
    async fn download_environment_file(
        &self,
        _environment_id: &str,
        _path: &str,
    ) -> Result<EnvironmentFileStream, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable(
            "download_environment_file",
        ))
    }
}

#[cfg(test)]
#[path = "mod_test.rs"]
mod tests;
