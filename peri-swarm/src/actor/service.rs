//! In-process ACP-backed session executor ([`SessionCommands`], S4).
//!
//! One [`SessionRuntime`] owns one [`AcpChild`] and its [`ItemLog`]. Turn
//! admission is serialized per session so that:
//!
//! - an idle `mode=turn` input runs `session/prompt` and awaits its reply;
//! - an input submitted while a turn is running goes through the host's
//!   user-input queue (`session/input/enqueue` → `session/input/dispatch`) and
//!   is appended to the running turn;
//! - `kind=control` `cancel` is bound to the turn observed at admission and
//!   waits for that turn to end before returning, so a late cancel can never
//!   stop the next turn.
//!
//! The last point is why `session/cancel` is sent **untargeted**: the host only
//! honors a targeted cancel for queue-managed attempts
//! (`UserInputMailbox::stop_matching` requires `active.managed`), while a root
//! `session/prompt` registers an external, unmanaged attempt. Binding is
//! therefore enforced here — the running turn holds the slot, a new turn needs
//! the slot to be empty, and cancel waits for the slot to leave its turn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::session_resources::SessionResources;
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch, Mutex as AsyncMutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod api;
mod factory;
mod host;
mod lifecycle;
mod turns;
mod vault_sessions;

pub use factory::SessionFactory;

use super::reader::{
    ApprovalClaim, ApprovalCompletion, ApprovalReceipt, ItemLog, SteerReservation, TurnOutcome,
};
use super::runtime::{
    local_session_store, records_from, AcpChild, ChildConfig, ChildError, ChildShutdown,
    SessionStoreDeployment, SubagentReader, WORKSPACE_MCP_SERVER_NAME,
};
use super::vault_mount::{
    is_vault_session, stop_unconfirmed, VaultHold, VaultHostEntry, VaultLive, VaultRuntimeConfig,
};
use crate::domain::{
    new_root_session_id, turn_id_for_item, ActorKey, ApprovalDecision, Disposition,
    EnvironmentKind, EnvironmentRef, ErrorCode, ErrorKind, EventCursor, InputKind, InputMode,
    InputOutcome, InputState, InputSubmission, ItemPage, ItemsWindow, LogicalId, McpToolSpec,
    OfficialSubagent, OfficialTurn, SandboxView, SessionState, SessionView, StreamEvent,
    SubagentPage, SubagentRecord, SubagentsWindow, SwarmError, TurnPage, TurnView, TurnsWindow,
};
use crate::sandbox::{SandboxClient, SandboxClientError, SandboxMcpBinding};
use crate::service::official_items::item_page;
use crate::service::{
    AcceptedInput, CreateSessionCommand, CreateSessionResult, EventSubscription, PendingTurn,
    SessionCommands, SessionUpdateCommand,
};
use crate::store::{
    store_failure, InputPut, SwarmBindingRow, SwarmInputRow, SwarmSessionPatch, SwarmSessionRow,
    SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
};

/// Upper bound for a steered turn to be continued by the host's queued run.
///
/// The continuation is a full agent run (tools, child agents), so the bound is
/// only a safety net against a lost terminal, not a turn deadline.
const STEER_CONTINUATION_TIMEOUT: Duration = Duration::from_secs(300);

/// Upper bound while an attempt-level prompt reply (no `stopReason`) waits for
/// the turn's real terminal. The agent may legitimately run for minutes, so
/// this is only a safety net against a lost `peri/agent_event_done`.
const ATTEMPT_REPLY_TERMINAL_TIMEOUT: Duration = Duration::from_secs(1800);

/// How long `cancel_turn` waits for the host to leave the slot after
/// `session/cancel`.
///
/// A cancel that was delivered is delivered even if the host does not confirm
/// in time: the 202 still means "delivered", and a same-key replay re-sends the
/// notification while the target turn still owns the slot.
const CANCEL_SETTLE_WAIT: Duration = Duration::from_secs(30);

/// Test-only override for [`CANCEL_SETTLE_WAIT`] (milliseconds, 0 = default).
#[cfg(test)]
static CANCEL_SETTLE_WAIT_MS: AtomicU64 = AtomicU64::new(0);

fn cancel_settle_wait() -> Duration {
    #[cfg(test)]
    match CANCEL_SETTLE_WAIT_MS.load(Ordering::Relaxed) {
        0 => CANCEL_SETTLE_WAIT,
        ms => Duration::from_millis(ms),
    }
    #[cfg(not(test))]
    CANCEL_SETTLE_WAIT
}

/// Shorten the settle wait for one test (unit tests only).
#[cfg(test)]
pub(crate) fn set_cancel_settle_wait(wait: Duration) {
    CANCEL_SETTLE_WAIT_MS.store(
        u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
}

/// Turn identity visible to `GET /sessions` while the turn runs.
#[derive(Clone, Debug)]
struct TurnSlot {
    request_id: String,
    started_at: String,
    steer_holds: Vec<Arc<VaultHold>>,
}

/// Configuration of the in-process runtime.
#[derive(Clone, Debug)]
pub struct ActorServiceConfig {
    /// Trusted settings document (tests / SDK). `None` loads the layered
    /// configuration from `cwd`; either way credentials come from the
    /// deployment configuration, never from a request.
    pub settings_json: Option<String>,
    /// Local Peri session store used by the host. `None` uses the deployment
    /// default (`~/.peri/threads/threads.db`). Ignored when
    /// [`Self::session_store`] is set.
    pub session_store_path: Option<PathBuf>,
    /// Remote Peri session store for the child hosts (S6b). When set, a child
    /// opens this deployment remotely (`design §4.1`); it never falls back to
    /// the local SQLite file.
    pub session_store: Option<SessionStoreDeployment>,
    /// Stable machine UUID required by the remote/virtual-workspace open.
    pub machine_id: Option<Uuid>,
    /// Absolute, normalized virtual workspace root for the remote open.
    pub workspace_root: Option<PathBuf>,
    /// Deployment default model. A request that names a different model is
    /// rejected: one model per actor (`design §0.4-3`).
    pub model: Option<String>,
    pub channel_capacity: usize,
    /// Rust sandbox service (S8a3a). `None` makes `openai_hosted` fail with a
    /// diagnosable error; `none` sessions never touch it.
    pub sandbox: Option<SandboxClient>,
    /// 只经受信 bridge 装配专用会话；不使用普通 sandbox transport。
    pub vaults: VaultRuntimeConfig,
}

impl Default for ActorServiceConfig {
    fn default() -> Self {
        Self {
            settings_json: None,
            session_store_path: None,
            session_store: None,
            machine_id: None,
            workspace_root: None,
            model: None,
            channel_capacity: 256,
            sandbox: None,
            vaults: VaultRuntimeConfig::default(),
        }
    }
}

/// One resolution of the deployment's session store, shared by host assembly
/// and the read-only subagent reader. A remote deployment never falls back to
/// the local SQLite file here; the open path decides that.
fn configured_session_store(config: &ActorServiceConfig) -> SessionStoreDeployment {
    config
        .session_store
        .clone()
        .unwrap_or_else(|| local_session_store(config.session_store_path.clone()))
}

/// Build the lazy read-only reader shared by every executor of one factory.
fn subagent_reader_for(config: &ActorServiceConfig) -> SubagentReader {
    SubagentReader::new(
        configured_session_store(config),
        config.machine_id,
        config.workspace_root.clone(),
    )
}

/// Everything [`AcpSwarmService::spawn_runtime`] needs to assemble one host.
///
/// The create path fills it from the validated command; the interrupted-create
/// recovery fills it from the persisted row, so a retry cannot drift from the
/// identity and declaration that row already records.
struct SpawnRequest<'a> {
    logical_id: &'a LogicalId,
    cwd: &'a Path,
    model: Option<String>,
    instructions: Option<String>,
    mcp_tools: &'a [McpToolSpec],
    workspace: Option<&'a SandboxMcpBinding>,
    root_session_id: String,
}

/// One live root session: child host, item log, turn slot and SSE channel.
struct SessionRuntime {
    child: Arc<AcpChild>,
    log: Arc<ItemLog>,
    vault: Option<VaultLive>,
    /// Serializes turn admission checks; never held across a model turn.
    admission: AsyncMutex<()>,
    /// Serializes one steer's reservation with its handoff: `note_steer_for` →
    /// `session/input/enqueue` → `session/input/dispatch`, and the rollback
    /// when the handoff fails. The reader claims the oldest unclaimed
    /// generation for the next run that starts, so the reservation order must
    /// be the enqueue order; without this lock two concurrent steers can
    /// enqueue in the opposite order and the earlier dispatch's rollback can
    /// no longer release the generation the later run claimed, leaving that
    /// generation unresolved forever.
    ///
    /// The reservation also names the turn the input was admitted into, and
    /// the check runs under this lock, because the turn can close and a
    /// replacement start while a steer waits here; a steer admitted for the
    /// closed turn must not be dispatched into its replacement.
    ///
    /// 调用方在释放 `admission` 后排队取锁，再把 guard 交给独立任务。
    /// 此锁不覆盖模型 turn；`NoTurn` 也要先释放它才能重新进入 `admission`。
    steer: Arc<AsyncMutex<()>>,
    /// 仅供测试观察准入快照已读取；生产路径没有此通知，不改变生产时序。
    #[cfg(test)]
    steer_waiting: tokio::sync::Notify,
    /// Active turn identity. `Some` means "a turn is running"; the value is
    /// cleared by the turn owner only.
    turn: watch::Sender<Option<TurnSlot>>,
}

impl SessionRuntime {
    fn new(child: Arc<AcpChild>, log: Arc<ItemLog>) -> Self {
        let (turn, _receiver) = watch::channel(None);
        Self {
            child,
            log,
            vault: None,
            admission: AsyncMutex::new(()),
            steer: Arc::new(AsyncMutex::new(())),
            #[cfg(test)]
            steer_waiting: tokio::sync::Notify::new(),
            turn,
        }
    }

    async fn ready_for_input(&self) -> Result<(), SwarmError> {
        if self.child.wait_for_recovery().await.map_err(child_error)? {
            return Ok(());
        }
        Err(SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::TurnInProgress,
            "the recovered session is processing durable work; retry this input after the turn",
        ))
    }

    fn is_running(&self) -> bool {
        self.turn.borrow().is_some()
    }
}

/// `409` for `sessions.update`/`sessions.delete`, or `None` when the mutation is
/// admitted.
///
/// `suggest=cancel` is only a real entry point while an admitted slot exists:
/// `accept_input` sends `session/cancel` only for that slot. The recovery window
/// (`child.recovering()`) and an open turn whose slot is already gone point at
/// `retry_later`: the former lets the next input wait for the recovery terminal,
/// while the latter only rejects new input until the host writes the terminal.
fn mutation_blocked(runtime: &SessionRuntime, logical_id: &LogicalId) -> Option<SwarmError> {
    if !(runtime.is_running() || runtime.log.has_open_turn() || runtime.child.recovering()) {
        return None;
    }
    Some(if runtime.is_running() {
        SwarmError::turn_in_progress_for_mutation(logical_id.as_str())
    } else {
        SwarmError::turn_in_progress_awaiting_recovery(logical_id.as_str())
    })
}

/// Keep the safety net alive when `finish_turn` deferred the close to a steer.
/// The retry runs detached, so cancelling the prompt future cannot drop the
/// only closer of the turn. It first waits one grace period for a continuation
/// terminal, so a steer that already took over is not pre-empted.
fn arm_deferred_close(runtime: &Arc<SessionRuntime>, request_id: &str, outcome: TurnOutcome) {
    if runtime.log.active_turn().as_deref() != Some(request_id) {
        return;
    }
    let runtime = Arc::clone(runtime);
    let request_id = request_id.to_owned();
    tokio::spawn(async move {
        runtime
            .log
            .close_lost_turn_after_grace(&request_id, outcome, STEER_CONTINUATION_TIMEOUT)
            .await;
    });
}

/// 正常退出释放 slot；future 被丢弃时，由结算任务持有 slot 直到终态写入。
struct TurnLease {
    runtime: Arc<SessionRuntime>,
    request_id: String,
    turn_id: String,
    finished: bool,
}

impl Drop for TurnLease {
    fn drop(&mut self) {
        if self.finished {
            self.runtime.turn.send_replace(None);
            return;
        }
        let runtime = Arc::clone(&self.runtime);
        let request_id = std::mem::take(&mut self.request_id);
        let turn_id = std::mem::take(&mut self.turn_id);
        // 停止新的 ACP 派发；已收到的终态仍由 ItemLog 与中止结算仲裁。
        runtime.child.close_admission();
        tokio::spawn(async move {
            if let Err(error) = runtime.log.interrupt_turn(&request_id, &turn_id).await {
                tracing::error!(logical_id = runtime.log.logical_id(), %turn_id, %error, "swarm turn abort settlement failed");
            }
            runtime.turn.send_replace(None);
        });
    }
}

/// A history page read back from the ACP host (`session/load`).
///
/// Paging is read-only and never becomes `swarm_items`; `swarm_items` stays the
/// single replayable record (`design §6.1`, §6.5).
#[derive(Clone, Debug, PartialEq)]
pub struct HostHistoryPage {
    pub items: usize,
    pub next_cursor: Option<String>,
    pub snapshot_token: Option<String>,
}

/// Per-session SSE hub: the broadcast sender plus the shared item tail.
///
/// The tail is updated by the `ItemLog` after each persisted append and read by
/// SSE heartbeats, so `lastItemSeq` reflects the session, not one viewer.
#[derive(Clone, Debug)]
struct StreamHub {
    sender: broadcast::Sender<StreamEvent>,
    tail: Arc<AtomicU64>,
}

pub struct AcpSwarmService {
    store: Arc<dyn SwarmStore>,
    /// Shared by every executor the same [`SessionFactory`] assembles.
    config: Arc<ActorServiceConfig>,
    /// Deployment-owned session-store handle shared by every child. `None`
    /// keeps the per-child open path.
    session_resources: Option<Arc<dyn SessionResources>>,
    sessions: Mutex<HashMap<String, Arc<SessionRuntime>>>,
    channels: Mutex<HashMap<String, StreamHub>>,
    /// Accepted cancels whose target turn still holds the slot, keyed by
    /// `(logicalId, inputId)`.
    ///
    /// A cancel receipt is written only after `session/cancel` was delivered.
    /// If the host does not leave the slot within the wait bound, a same-key
    /// replay must deliver the notification again — but only to that same turn.
    /// The map is live-only: an actor restart drops it, and a new actor never
    /// re-delivers a cancel addressed to a host that is gone.
    accepted_cancels: Mutex<HashMap<(String, String), String>>,
    /// Serializes `create_session` so two concurrent creates cannot reserve two
    /// hosts for the same logical id.
    create_lock: AsyncMutex<()>,
    /// Serializes `ensure_live` so concurrent interactions after a host restart
    /// attach one host, not one per action.
    attach_lock: AsyncMutex<()>,
    actor_stop: CancellationToken,
    /// Read-only session-store handle for subagents when no live child owns one.
    subagent_reader: Arc<SubagentReader>,
}

impl std::fmt::Debug for AcpSwarmService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcpSwarmService")
            .field("config", &self.config)
            .field(
                "shared_session_resources",
                &self.session_resources.is_some(),
            )
            .finish_non_exhaustive()
    }
}

impl AcpSwarmService {
    #[must_use]
    pub fn new(store: Arc<dyn SwarmStore>, config: ActorServiceConfig) -> Self {
        Self::new_with_session_resources(store, config, None)
    }

    /// Serve every child from one deployment-owned session-store handle.
    #[must_use]
    pub fn new_with_session_resources(
        store: Arc<dyn SwarmStore>,
        mut config: ActorServiceConfig,
        session_resources: Option<Arc<dyn SessionResources>>,
    ) -> Self {
        // A standalone service owns its stop ledger and stop token; sharing is
        // only expressible through [`SessionFactory`].
        config.vaults.stops = Arc::default();
        let config = Arc::new(config);
        let subagent_reader = Arc::new(subagent_reader_for(&config));
        Self::assemble(
            store,
            config,
            session_resources,
            subagent_reader,
            CancellationToken::new(),
        )
    }

    /// The single place that materializes a service value.
    fn assemble(
        store: Arc<dyn SwarmStore>,
        config: Arc<ActorServiceConfig>,
        session_resources: Option<Arc<dyn SessionResources>>,
        subagent_reader: Arc<SubagentReader>,
        actor_stop: CancellationToken,
    ) -> Self {
        Self {
            store,
            config,
            session_resources,
            sessions: Mutex::new(HashMap::new()),
            channels: Mutex::new(HashMap::new()),
            accepted_cancels: Mutex::new(HashMap::new()),
            create_lock: AsyncMutex::new(()),
            attach_lock: AsyncMutex::new(()),
            actor_stop,
            subagent_reader,
        }
    }

    #[cfg(feature = "full")]
    pub(super) fn with_actor_stop(mut self, actor_stop: CancellationToken) -> Self {
        self.actor_stop = actor_stop;
        self
    }

    #[cfg(feature = "full")]
    pub(super) async fn drain_stopping_turn(&self, logical_id: &LogicalId) {
        if let Ok(runtime) = self.runtime(logical_id) {
            let mut turn = runtime.turn.subscribe();
            let _ = turn.wait_for(Option::is_none).await;
        }
    }

    #[must_use]
    pub fn in_memory(config: ActorServiceConfig) -> Self {
        Self::new(Arc::new(crate::store::MemorySwarmStore::new()), config)
    }

    /// SSE channel and tail of a session. Callers register the stream before
    /// `create_session` runs the first turn (`SessionCommands::open_stream`).
    fn hub_for(&self, logical_id: &str) -> StreamHub {
        let mut channels = self.channels.lock();
        channels
            .entry(logical_id.to_owned())
            .or_insert_with(|| {
                let (sender, _receiver) = broadcast::channel(self.config.channel_capacity.max(1));
                StreamHub {
                    sender,
                    tail: Arc::new(AtomicU64::new(0)),
                }
            })
            .clone()
    }

    /// Whether this instance owns a live ACP host for `logical_id`.
    #[must_use]
    pub fn is_live(&self, logical_id: &LogicalId) -> bool {
        self.sessions.lock().contains_key(logical_id.as_str())
    }

    /// Test-only forwarding of the host's `mcp/list` projection for one session.
    ///
    /// E2E tests poll this instead of sleeping after `tools/list`; it is not
    /// wired to any HTTP route and returns the host's existing projection as-is.
    #[doc(hidden)]
    pub async fn mcp_server_list(&self, logical_id: &str) -> Result<Value, SwarmError> {
        let child = self
            .sessions
            .lock()
            .get(logical_id)
            .map(|runtime| Arc::clone(&runtime.child))
            .ok_or_else(|| SwarmError::unknown_agent(logical_id))?;
        child.mcp_server_list().await.map_err(child_error)
    }

    /// Deployment session store shared by host assembly and subagent reads.
    fn session_store(&self) -> SessionStoreDeployment {
        configured_session_store(&self.config)
    }

    /// Prefer the live host's already-open facade, then the deployment handle
    /// installed at bootstrap. Only a deployment without either (standalone or
    /// local) lazily opens the configured store read-only. All paths read the
    /// same persisted tree.
    async fn subagent_records(
        &self,
        logical_id: &LogicalId,
        root_session_id: &str,
    ) -> Result<Vec<SubagentRecord>, SwarmError> {
        let live = self
            .sessions
            .lock()
            .get(logical_id.as_str())
            .and_then(|runtime| runtime.child.session_resources());
        if let Some(resources) = live {
            return records_from(resources.as_ref(), root_session_id).await;
        }
        // The gateway installs one deployment-wide facade. Reusing it keeps the
        // per-actor read path inside that pool instead of minting one read-only
        // pool per cold actor.
        if let Some(shared) = self.session_resources.as_ref() {
            return records_from(shared.as_ref(), root_session_id).await;
        }
        self.subagent_reader.records(root_session_id).await
    }

    fn runtime(&self, logical_id: &LogicalId) -> Result<Arc<SessionRuntime>, SwarmError> {
        self.sessions
            .lock()
            .get(logical_id.as_str())
            .cloned()
            .ok_or_else(|| SwarmError::unknown_agent(logical_id.as_str()))
    }

    fn require_current_runtime(
        &self,
        logical_id: &LogicalId,
        admitted: &Arc<SessionRuntime>,
    ) -> Result<(), SwarmError> {
        if admitted.vault.is_some() {
            self.check_vault_admission()?;
        }
        if self
            .sessions
            .lock()
            .get(logical_id.as_str())
            .is_some_and(|current| Arc::ptr_eq(current, admitted))
        {
            return Ok(());
        }
        Err(SwarmError::upstream_unavailable("session_not_live"))
    }

    /// Build the child configuration for both the create and the reattach path.
    ///
    /// Keeping one constructor is what makes the shared session-store handle
    /// reach both paths; a second literal could silently fall back to opening a
    /// per-child store.
    fn child_config(
        &self,
        cwd: PathBuf,
        model: Option<String>,
        instructions: Option<String>,
        mcp_tools: Vec<McpToolSpec>,
        workspace: Option<SandboxMcpBinding>,
        root_session_id: String,
    ) -> ChildConfig {
        let session_store = self.session_store();
        ChildConfig {
            cwd,
            session_store,
            machine_id: self.config.machine_id,
            workspace_root: self.config.workspace_root.clone(),
            settings_json: self.config.settings_json.clone(),
            model,
            instructions,
            mcp_tools,
            workspace,
            root_session_id,
            session_resources: self.session_resources.as_ref().map(Arc::clone),
        }
    }

    /// Attach the persisted identity on an explicit interaction. A lost
    /// synchronous turn fails and only ACP-owned durable work can continue.
    async fn require_row(&self, logical_id: &LogicalId) -> Result<SwarmSessionRow, SwarmError> {
        self.store
            .swarm_get_session(logical_id.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?
            .ok_or_else(|| SwarmError::unknown_agent(logical_id.as_str()))
    }

    async fn last_seq(&self, logical_id: &LogicalId) -> Result<u64, SwarmError> {
        Self::last_seq_in(self.store.as_ref(), logical_id).await
    }

    async fn last_seq_in(
        store: &dyn SwarmStore,
        logical_id: &LogicalId,
    ) -> Result<u64, SwarmError> {
        store
            .swarm_last_seq(logical_id.as_str())
            .await
            .map_err(|error| store_failure("last_seq", error))
    }

    async fn session_view(
        &self,
        row: &SwarmSessionRow,
        turn: Option<TurnSlot>,
        sandbox: Option<SandboxView>,
        required_actions: Vec<Value>,
    ) -> SessionView {
        let vault_ids =
            crate::service::session_vaults::public_mount(self.store.as_ref(), row).await;
        crate::service::project_session_with_error(
            self.store.as_ref(),
            row,
            turn.map(|slot| TurnView {
                request_id: Some(slot.request_id),
                started_at: Some(slot.started_at),
            }),
            sandbox,
            required_actions,
            vault_ids,
        )
        .await
    }

    /// 仅从 binding 投影 `sandbox`；找不到 binding 时返回 `null`。
    /// GET retrieve 在此基础上补充桥的实时状态，其它路径保持持久投影。
    async fn sandbox_view(&self, row: &SwarmSessionRow) -> Result<Option<SandboxView>, SwarmError> {
        crate::service::sandbox_view(self.store.as_ref(), row).await
    }

    async fn view_by_id(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        // A read is one of the retry points for a terminal whose write failed
        // (#732): settle an ownerless open turn before projecting it.
        self.reconcile_ownerless_turns(logical_id).await?;
        let mut row = self.require_row(logical_id).await?;
        // Make the persisted approval facts catch up with the host deadline
        // before the row is projected.
        let runtime = self.sessions.lock().get(logical_id.as_str()).cloned();
        if let Some(runtime) = &runtime {
            if runtime.child.recovering() {
                row.state = SessionState::Running;
            }
            runtime.log.settle_expired_approvals().await?;
        }
        // Re-read the sequence so a concurrently appended item is reflected.
        let last_item_seq = self.last_seq(logical_id).await?;
        row.last_item_seq = last_item_seq;
        let turn = runtime.and_then(|runtime| runtime.turn.borrow().clone());
        let sandbox = self.sandbox_view(&row).await?;
        let required_actions = self.live_required_actions(logical_id);
        let view = self
            .session_view(&row, turn, sandbox, required_actions)
            .await;
        // `sessions.retrieve` reports the persisted turn aggregate; `list` does
        // not pay one turn scan per row and keeps `usage: null`.
        crate::service::usage::with_session_usage(self.store.as_ref(), view).await
    }

    /// Current pending approvals of the live runtime (empty when not live).
    fn live_required_actions(&self, logical_id: &LogicalId) -> Vec<Value> {
        self.sessions
            .lock()
            .get(logical_id.as_str())
            .map_or_else(Vec::new, |runtime| runtime.log.required_actions())
    }

    fn resolve_model(&self, requested: Option<&str>) -> Result<Option<String>, SwarmError> {
        match (self.config.model.as_deref(), requested) {
            (Some(configured), Some(requested)) if configured != requested => Err(SwarmError::new(
                ErrorKind::BadRequest,
                ErrorCode::ModelNotSupported,
                "requested model differs from the deployment model for this actor",
            )
            .with_details(json!({ "configured": configured, "requested": requested }))),
            (Some(configured), _) => Ok(Some(configured.to_owned())),
            (None, Some(requested)) => Ok(Some(requested.to_owned())),
            (None, None) => Ok(None),
        }
    }

    /// Run one `session/prompt` turn and await its reply.
    /// Read one `session/load` page from the host. Paging never mutates
    /// `swarm_items` and never starts a turn.
    pub async fn load_history(
        &self,
        logical_id: &LogicalId,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<HostHistoryPage, SwarmError> {
        let runtime = self.runtime(logical_id)?;
        let response = match cursor {
            Some(cursor) => runtime.child.load_page(cursor, limit).await,
            None => runtime.child.load_initial(limit).await,
        }
        .map_err(child_error)?;
        Ok(HostHistoryPage {
            items: response
                .get("items")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            next_cursor: response
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::to_owned),
            snapshot_token: response
                .get("snapshotToken")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }

    /// Stop one live host and forget its runtime. Idempotent.
    /// Persisted backlog after `cursor`, used by the actor SSE endpoint and
    /// the gateway's reconnect path.
    ///
    /// The window carries the custom `item` frames plus the official frames
    /// rebuilt from the same rows ([`crate::service::replay_backlog`]), so a
    /// reconnecting SDK observes the same `turn_id`/`event_id` sequence as a
    /// live stream.
    ///
    /// A tail subscription has no backlog **by definition**, so it is answered
    /// before the session row is read. `POST /sessions?stream=true` opens the
    /// stream before the row exists; requiring the row here made the actor
    /// answer `503`, and the create response then carried no first-turn events
    /// (pre-existing since `05d93fe1e`, fixed here). An explicit cursor still
    /// needs the row and reports `unknown_agent`.
    pub async fn replay_after(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<Vec<StreamEvent>, SwarmError> {
        if start.cursor().is_none() {
            return Ok(Vec::new());
        }
        let session = self.require_row(logical_id).await?;
        let live_open_turn = self
            .sessions
            .lock()
            .get(logical_id.as_str())
            .is_some_and(|runtime| runtime.log.has_open_turn());
        crate::service::replay_backlog(self.store.as_ref(), &session, start, live_open_turn).await
    }

    /// Backlog shared by every SSE subscriber (ACP `subscribe`, the actor's
    /// production `GET /events`, and the gateway's reconnect path).
    ///
    /// Order is part of the contract:
    ///
    /// 1. settle approvals whose host wait already expired **before** the
    ///    replay window is read, so a dead `pending` row cannot be projected as
    ///    a current action;
    /// 2. replay the persisted rows after the cursor;
    /// 3. append the current `required_actions` snapshot. A cursor that points
    ///    after the opening approval row would otherwise never re-learn a
    ///    still-answerable action. The snapshot reuses the live `event_id`
    ///    (the oldest pending row's `seq`), so replay and this frame dedupe.
    pub(crate) async fn subscribe_backlog(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<Vec<StreamEvent>, SwarmError> {
        let runtime = self.sessions.lock().get(logical_id.as_str()).cloned();
        if let Some(runtime) = &runtime {
            runtime.log.settle_expired_approvals().await?;
        }
        let mut backlog = self.replay_after(logical_id, start).await?;
        if let Some(runtime) = &runtime {
            if let Some(snapshot) = runtime.log.approval_snapshot_event().await {
                backlog.push(StreamEvent::Official(snapshot));
            }
        }
        Ok(backlog)
    }
}

/// A caller-reserved root id must be the shape Peri accepts (UUIDv7).
///
/// Validating before the row is written keeps a refused identity out of the
/// store: a `creating` row the host can never honor would make every retry fail
/// the same way with no way forward.
fn validate_root_session_id(root_session_id: &str) -> Result<(), SwarmError> {
    let valid = Uuid::parse_str(root_session_id)
        .is_ok_and(|id| id.get_version() == Some(uuid::Version::SortRand));
    if valid {
        return Ok(());
    }
    Err(SwarmError::invalid_input("rootSessionId must be a UUIDv7")
        .with_details(json!({ "field": "rootSessionId" })))
}

/// One diagnosable failure for a create that could neither attach nor create
/// its persisted identity.
///
/// Upstream messages are not echoed (they may embed provider payloads); the
/// contract codes and details stay inspectable so the caller can tell an
/// unreachable host from a refused identity.
fn create_recovery_failure(
    row: &SwarmSessionRow,
    attach: &SwarmError,
    spawn: &SwarmError,
) -> SwarmError {
    tracing::warn!(
        logical_id = row.logical_id.as_str(),
        root_session_id = %row.root_session_id,
        attach = %attach,
        spawn = %spawn,
        "swarm interrupted create could neither attach nor create the peri session"
    );
    SwarmError::upstream_unavailable("create_recovery_failed").with_details(json!({
        "logicalId": row.logical_id,
        "rootSessionId": row.root_session_id,
        "attach": { "code": attach.code().as_str(), "details": attach.details() },
        "spawn": { "code": spawn.code().as_str(), "details": spawn.details() },
    }))
}

/// A retried create must address the same environment identity; changing the
/// kind or the explicit environment id is a real identity conflict.
fn check_environment_identity(
    row: &EnvironmentRef,
    command: &CreateSessionCommand,
) -> Result<(), SwarmError> {
    let conflict = |field: &str| {
        SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::IdentityConflict,
            "logicalId already exists with a different environment",
        )
        .with_details(json!({ "field": field }))
    };
    if row.kind != command.environment {
        return Err(conflict("environment"));
    }
    if let (Some(bound), Some(requested)) = (row.id.as_deref(), command.environment_id.as_deref()) {
        if bound != requested {
            return Err(conflict("environment.environment_id"));
        }
    }
    Ok(())
}

/// A reattach must never mint a fresh environment for an existing session.
///
/// A hosted session whose stored environment id is absent, or whose binding no
/// longer exists, is a `404`: the workspace identity is gone and silently
/// reserving a new one would move the session onto a different filesystem.
fn environment_not_bound_error() -> SwarmError {
    SwarmError::new(
        ErrorKind::NotFound,
        ErrorCode::UnknownEnvironment,
        "the session environment is not bound in this deployment",
    )
    .with_details(json!({
        "field": "environment.environment_id",
        "reason": "not_bound",
    }))
}

/// Map a sandbox service failure to the HTTP contract without echoing
/// credentials or the service response body.
fn sandbox_bridge_error(error: SandboxClientError) -> SwarmError {
    error.warn("reserve_session_environment", None);
    let (status, upstream_code, reason) = match error {
        SandboxClientError::Unavailable(_) => (None, None, "unreachable"),
        SandboxClientError::NotFound => {
            (Some(404), Some("sandbox_not_found".to_owned()), "not_found")
        }
        SandboxClientError::Rejected {
            status,
            code,
            message: _,
        } => (Some(status), Some(code), "rejected"),
        SandboxClientError::Invalid(_) => (None, None, "invalid_response"),
    };
    let mut details = json!({
        "operation": "sandbox_reserve",
        "reason": reason,
    });
    if let Some(status) = status {
        details["upstreamStatus"] = json!(status);
    }
    if let Some(code) = upstream_code {
        details["upstreamCode"] = json!(code);
    }
    SwarmError::upstream_unavailable("sandbox_reserve").with_details(details)
}

/// Map a child failure to the HTTP contract. Upstream messages are dropped
/// from the response body (they may embed provider payloads); the JSON-RPC code
/// is preserved.
fn child_error(error: ChildError) -> SwarmError {
    match error {
        ChildError::Rpc { code, .. } => SwarmError::from_acp_error(code),
        ChildError::ProviderUnavailable(failure) => SwarmError::new(
            ErrorKind::BadGateway,
            ErrorCode::AgentError,
            "no LLM provider is configured for this deployment",
        )
        .with_details(failure.details().clone()),
        ChildError::Local(_) => {
            tracing::warn!("swarm ACP child failed locally");
            SwarmError::upstream_unavailable("acp_child")
        }
        ChildError::Closed => SwarmError::upstream_unavailable("acp_closed"),
    }
}

/// Queue handoff failures are always `503 queue_unavailable`; `details.operation`
/// stays the method that failed, and a missing capability is flagged in
/// `details.reason` (`capability_not_negotiated`).
///
/// The host's reply is **not** echoed: an ACP message may embed provider
/// payloads or credentials (the same policy as
/// [`SwarmError::from_acp_error`]). Only the JSON-RPC code and a classified
/// reason stay inspectable, so a client can still tell a stale generation from a
/// closed transport without reading the host log.
fn queue_unavailable(operation: &'static str, error: ChildError) -> SwarmError {
    tracing::warn!(operation, error = %error, "swarm input handoff failed");
    match error {
        ChildError::Rpc { code: -32601, .. } => {
            // `operation` stays the method that failed; the diagnostic names the
            // missing capability so a client can tell it apart from a closed
            // transport.
            SwarmError::queue_unavailable(operation).with_details(serde_json::json!({
                "operation": operation,
                "reason": "capability_not_negotiated",
            }))
        }
        ChildError::Rpc { code, .. } => {
            SwarmError::queue_unavailable(operation).with_details(serde_json::json!({
                "operation": operation,
                "rpcCode": code,
                // The message is dropped; the code classifies the failure.
                "reason": "acp_error",
            }))
        }
        other => SwarmError::queue_unavailable(operation).with_details(
            serde_json::json!({ "operation": operation, "reason": child_reason(&other) }),
        ),
    }
}

/// Classified reason for a child failure; never the upstream text.
fn child_reason(error: &ChildError) -> &'static str {
    match error {
        ChildError::ProviderUnavailable(_) => "provider_unavailable",
        ChildError::Local(_) => "local_error",
        ChildError::Rpc { .. } => "acp_error",
        ChildError::Closed => "closed",
    }
}

/// 503 for a cancel whose `session/cancel` never reached the host.
///
/// `cancel_turn` builds its error with the generic queue wording ("the
/// submission was not accepted"); a cancel is not a submission, and no receipt
/// was written, so the message must name the undelivered cancellation and say
/// that the same key may be retried. Details (operation/RPC code/reason) are
/// already redacted by [`queue_unavailable`].
fn cancel_delivery_failure(error: SwarmError) -> SwarmError {
    tracing::warn!(error = %error, "swarm cancel was not delivered");
    SwarmError::cancel_not_delivered("session/cancel").with_details(error.details().clone())
}

/// 503 for a cancel replay whose `session/cancel` re-delivery failed.
///
/// The receipt already exists, so the first-delivery wording (“no receipt was
/// written”) would be false; the retry still uses the same key. Delivery
/// details (operation/RPC code/reason) stay as redacted by
/// [`queue_unavailable`].
fn cancel_redelivery_failure(error: SwarmError) -> SwarmError {
    tracing::warn!(error = %error, "swarm cancel redelivery failed");
    let details = match error.details() {
        Value::Object(details) => {
            let mut details = details.clone();
            details.insert("receipt".to_owned(), json!("accepted"));
            Value::Object(details)
        }
        _ => json!({ "operation": "session/cancel", "receipt": "accepted" }),
    };
    SwarmError::cancel_redelivery_failed("session/cancel").with_details(details)
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
