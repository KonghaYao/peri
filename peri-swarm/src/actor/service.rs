//! In-process ACP-backed session executor ([`SessionCommands`], S4).
//!
//! One instance serves one `logicalId`: the keyed directory hands out one
//! executor per key in Mini, and a Rivet actor owns one. The slot therefore
//! holds at most one [`SessionRuntime`], the hub spans host replacements, and
//! each generation's [`control::TurnGate`] owns its cancel receipts. Each key's
//! first entry runs one recovery pass (orphan approvals, the Vault stop fence,
//! the durable tail).
//!
//! One [`SessionRuntime`] owns one [`AcpChild`] and its [`ItemLog`]. Turn
//! admission is serialized per session through that generation's gate so that:
//!
//! - an idle `mode=turn` input runs `_peri/attempt` and awaits its reply;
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
//! `_peri/attempt` registers an external, unmanaged attempt. Binding is
//! therefore enforced here — the running turn holds the slot, a new turn needs
//! the slot to be empty, and cancel waits for the slot to leave its turn.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_acp_types::session_resources::SessionResources;
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch, Mutex as AsyncMutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

mod activation;
mod activity;
mod api;
mod commit;
mod configuration;
mod control;
mod create;
mod errors;
mod factory;
pub(crate) mod handoff;
mod host;
mod init;
mod lifecycle;
pub(crate) mod retirement;
mod session_runtime;
mod subscription;
pub(crate) mod turn_job;
mod turns;
mod vault_sessions;

use errors::*;

use activation::Activation;
use activity::{ActivityKind, ActivityLedger};
use commit::{CommitJob, InflightGuard, PreparedInput};
pub use configuration::ActorServiceConfig;
use configuration::{configured_session_store, subagent_reader_for};
use control::{TurnGate, TurnSlot};
use handoff::{LocalHandoff, ManagedTasks, TurnHandoff};
use init::{spawn_init_task, InitGate};
pub(crate) use init::{HostAdmission, InitPermit, DEFAULT_INIT_WAIT_MS};
use subscription::{RegisterMode, StreamHub};

pub use crate::dispatch::local::{LocalOptions, LocalSessionDirectory, LocalStats};
pub use factory::SessionFactory;
pub use handoff::ManualHandoff;
pub(crate) use lifecycle::settle_ownerless_sessions;
pub use retirement::CloseReason;
pub use session_runtime::HostHistoryPage;
pub(crate) use session_runtime::SessionRuntime;

use super::reader::{
    ApprovalClaim, ApprovalCompletion, ApprovalReceipt, ItemLog, SteerReservation, TurnOutcome,
};
use super::runtime::{
    history_from, local_session_store, records_from, AcpChild, ArtifactsMcpBinding, ChildConfig,
    ChildError, ChildShutdown, SessionStoreDeployment, SubagentReader,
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
use crate::observability::LifecycleCounters;
use crate::sandbox::{SandboxClient, SandboxMcpBinding};
use crate::service::official_items::item_page;
use crate::service::{
    CreateSessionCommand, CreateSessionResult, EventSubscription, SessionCommands,
    SessionUpdateCommand,
};
use crate::store::{
    store_failure, InputPut, SwarmBindingRow, SwarmInputRow, SwarmSessionPatch, SwarmSessionRow,
    SwarmSessionUpdate, SwarmStore, SwarmTurnRow, TurnClaim, TurnReservation,
};

/// Upper bound for a steered turn to be continued by the host's queued run.
///
/// The continuation is a full agent run (tools, child agents), so the bound is
/// only a safety net against a lost terminal, not a turn deadline.
const STEER_CONTINUATION_TIMEOUT: Duration = Duration::from_secs(300);

/// Upper bound while an attempt-level prompt reply (no `stopReason`) waits for
/// the turn's real terminal. The agent may legitimately run for minutes, so
/// this is only a safety net against a lost an idle `session/update`.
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

/// Everything [`AcpSwarmService::spawn_runtime`] needs to assemble one host.
///
/// The create path fills it from the validated command; the interrupted-create
/// recovery fills it from the persisted row, so a retry cannot drift from the
/// identity and declaration that row already records.
struct SpawnRequest<'a> {
    entry: super::runtime::SessionEntry,
    logical_id: &'a LogicalId,
    cwd: &'a Path,
    model: Option<String>,
    instructions: Option<String>,
    mcp_tools: &'a [McpToolSpec],
    workspace: Option<&'a SandboxMcpBinding>,
    root_session_id: String,
}

/// Per-child inputs shared by the create and reattach paths.
///
/// The create path fills it from the validated request; reattach fills it from
/// the persisted row. Service-owned fields are layered on in
/// [`AcpSwarmService::child_config`].
struct ChildSpec<'a> {
    logical_id: &'a LogicalId,
    cwd: PathBuf,
    model: Option<String>,
    instructions: Option<String>,
    mcp_tools: Vec<McpToolSpec>,
    workspace: Option<SandboxMcpBinding>,
    root_session_id: String,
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

/// One keyed session executor: store, host slot, SSE generation and tasks.
pub struct AcpSwarmService {
    store: Arc<dyn SwarmStore>,
    /// Shared by every executor the same [`SessionFactory`] assembles.
    config: Arc<ActorServiceConfig>,
    /// 每会话活动订阅上限；与 Rivet live callback 启动并发分开计数。
    max_subscriptions: usize,
    /// Deployment-owned session-store handle shared by every child. `None`
    /// keeps the per-child open path.
    session_resources: Option<Arc<dyn SessionResources>>,
    /// The one key this executor serves. `None` is the standalone constructor
    /// used by tests, which accepts any key (still one live runtime at a time).
    key: Option<LogicalId>,
    /// At most one live root session. A keyed executor only ever holds its own.
    slot: Mutex<Option<Arc<SessionRuntime>>>,
    /// An ordinary child removed from the live slot still owns its execution
    /// until shutdown confirms it. Keep the handle across errors and cancellation.
    stopping: Mutex<Option<Arc<SessionRuntime>>>,
    /// SSE channel of the current host generation; delete, sleep and process
    /// shutdown end it, a host replacement keeps it so subscriptions continue.
    hub: Mutex<Option<StreamHub>>,
    /// Receipt candidates whose commit task is still running in this process.
    ///
    /// A replay must not settle an `accepted` receipt as failed while its
    /// commit owns the item/turn writes.
    inflight_commits: Arc<Mutex<HashSet<String>>>,
    /// Managed commit/turn tasks; registered before the caller can be cancelled.
    tasks: Arc<ManagedTasks>,
    /// Scoped activity proofs of this executor generation (P4 retirement).
    activity: Arc<ActivityLedger>,
    /// Process-wide lifecycle counters (P5); one set per deployment.
    counters: LifecycleCounters,
    /// Who owns background turn execution: Local on Mini, Rivet in the actor.
    handoff: Arc<dyn TurnHandoff>,
    /// Set only when a test injected [`ManualHandoff`]; exposes `run_next`.
    manual_handoff: Option<Arc<ManualHandoff>>,
    /// Serializes every structural change of this key: create, host attach,
    /// update, delete and subscription registration. Commands that need the
    /// host from outside this lock go through the initialization gate; a
    /// caller that already holds it must use `ensure_live_locked`.
    structure: AsyncMutex<()>,
    /// One-shot first-entry recovery of this executor generation. Waiters share
    /// the result and a failure is not cached.
    activation: Arc<InitGate<Arc<Activation>>>,
    /// Inline path for standalone test executors without an owned handle.
    activation_inline: AsyncMutex<Option<Arc<Activation>>>,
    /// Host assembly single-flight: one key, one `session/new`/`session/resume`.
    live_init: Arc<InitGate<bool>>,
    /// Per-command budget for waiting on [`Self::live_init`] and
    /// [`Self::activation`], in milliseconds. The keyed directory injects its
    /// [`LocalOptions`]; other assemblies keep the default.
    init_wait_budget_ms: AtomicU64,
    /// Directory-wide cold-key admission, installed once when the keyed
    /// directory assembles this executor. Standalone and Cluster executors have
    /// none and never queue on it.
    admission: OnceLock<Arc<dyn HostAdmission>>,
    /// Set only when the directory owns this executor through an `Arc`; the
    /// initialization gate spawns a managed task and needs an owned `Self`.
    self_ref: Option<Weak<AcpSwarmService>>,
    /// A closing generation refuses to publish a host. The directory sets this
    /// before it deletes the row, so an init task still queued on `structure`
    /// cannot attach the successor's session after the delete completed.
    retired: AtomicBool,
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
            None,
            None,
            LifecycleCounters::new(),
        )
    }

    /// The single place that materializes a service value.
    #[allow(clippy::too_many_arguments)]
    fn assemble(
        store: Arc<dyn SwarmStore>,
        config: Arc<ActorServiceConfig>,
        session_resources: Option<Arc<dyn SessionResources>>,
        subagent_reader: Arc<SubagentReader>,
        actor_stop: CancellationToken,
        key: Option<LogicalId>,
        self_ref: Option<Weak<AcpSwarmService>>,
        counters: LifecycleCounters,
    ) -> Self {
        let tasks = ManagedTasks::new_counted(counters.clone());
        let activity = ActivityLedger::new_counted(counters.clone());
        let handoff: Arc<dyn TurnHandoff> =
            Arc::new(LocalHandoff::new(Arc::clone(&tasks), Arc::clone(&activity)));
        Self {
            store,
            config,
            max_subscriptions: crate::service::DEFAULT_MAX_SUBSCRIPTIONS,
            session_resources,
            key,
            slot: Mutex::new(None),
            stopping: Mutex::new(None),
            hub: Mutex::new(None),
            inflight_commits: Arc::new(Mutex::new(HashSet::new())),
            tasks,
            activity,
            counters: counters.clone(),
            handoff,
            manual_handoff: None,
            structure: AsyncMutex::new(()),
            activation: InitGate::new_counted(counters.clone()),
            activation_inline: AsyncMutex::new(None),
            live_init: InitGate::new_counted(counters.clone()),
            init_wait_budget_ms: AtomicU64::new(DEFAULT_INIT_WAIT_MS),
            admission: OnceLock::new(),
            self_ref,
            retired: AtomicBool::new(false),
            actor_stop,
            subagent_reader,
        }
    }

    /// The owned handle of this executor, when the directory assembled it.
    fn self_arc(&self) -> Option<Arc<Self>> {
        self.self_ref.as_ref()?.upgrade()
    }

    /// Inject the keyed directory's initialization wait budget.
    pub(crate) fn set_init_wait_budget(&self, budget: Duration) {
        self.init_wait_budget_ms.store(
            u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    fn init_wait_budget(&self) -> Duration {
        Duration::from_millis(self.init_wait_budget_ms.load(Ordering::Relaxed))
    }

    /// Mark this generation as closing/closed (or live again after a failed
    /// close). Only the keyed directory calls this.
    pub(crate) fn set_retired(&self, retired: bool) {
        self.retired.store(retired, Ordering::SeqCst);
    }

    pub(crate) fn is_retired(&self) -> bool {
        self.retired.load(Ordering::SeqCst)
    }

    /// Let the keyed directory renew its idle deadline whenever a scoped
    /// activity proof is released.
    pub(crate) fn set_activity_release_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        self.activity.set_release_hook(hook);
    }

    /// This generation's activity ledger (diagnostics and lib tests).
    #[cfg(test)]
    pub(crate) fn activity(&self) -> &Arc<ActivityLedger> {
        &self.activity
    }

    /// A retryable 503 for work that lost its generation to a concurrent close.
    pub(crate) fn generation_closed() -> SwarmError {
        SwarmError::queue_unavailable("local_generation_closing").with_details(json!({
            "operation": "local_generation_closing",
            "reason": "generation_closed",
            "retryable": true,
        }))
    }

    /// Inject a test handoff that holds accepted turns until the test runs them.
    #[must_use]
    pub fn with_manual_handoff(mut self, handoff: Arc<ManualHandoff>) -> Self {
        self.handoff = Arc::clone(&handoff) as Arc<dyn TurnHandoff>;
        self.manual_handoff = Some(handoff);
        self
    }

    /// Record accepted turns without starting them; tests drive `run_next_turn`.
    #[must_use]
    pub fn defer_turn_execution(self) -> Self {
        self.with_manual_handoff(Arc::new(ManualHandoff::new()))
    }

    /// Override the per-session active subscription budget (D6 default 32).
    ///
    /// Kept out of [`ActorServiceConfig`] so a deployment that never tunes
    /// streams does not have to repeat the field in every literal; tests use it
    /// to exercise the limit at a small value.
    #[must_use]
    pub fn with_max_subscriptions(mut self, limit: usize) -> Self {
        self.max_subscriptions = limit.max(1);
        self
    }

    /// Run the oldest accepted-but-not-started turn.
    pub async fn run_next_turn(&self) -> Option<Result<(), SwarmError>> {
        self.manual_handoff.as_ref()?.run_next().await
    }

    /// Accepted turns still waiting for `run_next_turn`.
    #[must_use]
    pub fn deferred_turns(&self) -> usize {
        self.manual_handoff
            .as_ref()
            .map_or(0, |handoff| handoff.pending())
    }

    /// Inject the deployment's background executor (Rivet in the actor).
    #[cfg(feature = "rivet")]
    #[must_use]
    pub(crate) fn with_turn_handoff(mut self, handoff: Arc<dyn TurnHandoff>) -> Self {
        self.handoff = handoff;
        self
    }

    /// Wait for managed tasks; returns the number still running at the deadline.
    pub(crate) async fn drain_tasks(&self, grace: Duration) -> usize {
        self.handoff.drain(grace).await
    }

    /// Number of in-flight commit/turn tasks (tests and P4 accounting).
    #[must_use]
    pub fn managed_task_count(&self) -> usize {
        self.tasks.active()
    }

    /// Spawn the commit outside the caller's future and wait only for it.
    ///
    /// The receipt is the commit point: once `put_input` inserts it, dropping
    /// the HTTP future must not cancel the item/reservation/handoff work. The
    /// caller awaits the commit result through a one-shot, which is not the
    /// task itself.
    pub(super) async fn run_commit(
        &self,
        prepared: PreparedInput,
    ) -> Result<InputOutcome, SwarmError> {
        let key = commit::inflight_key(prepared.logical_id.as_str(), &prepared.submission.input_id);
        let inflight = InflightGuard::mark(Arc::clone(&self.inflight_commits), key);
        // The receipt write window belongs to this generation: dropping the
        // caller's HTTP future must not let a retirement start mid-commit.
        let activity = self.activity.acquire(ActivityKind::Commit);
        let job = CommitJob::new(
            Arc::clone(&self.store),
            self.actor_stop.clone(),
            Arc::clone(&self.handoff),
            prepared,
            inflight,
            Some(activity),
        );
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let handle = self.tasks.spawn(async move {
            let result = job.run().await;
            let _ = sender.send(result);
        });
        drop(handle);
        receiver
            .await
            .map_err(|_| SwarmError::upstream_unavailable("commit_task_lost"))?
    }

    #[cfg(feature = "rivet")]
    pub(crate) fn with_actor_stop(mut self, actor_stop: CancellationToken) -> Self {
        self.actor_stop = actor_stop;
        self
    }

    #[cfg(feature = "rivet")]
    pub(crate) async fn drain_stopping_turn(&self, logical_id: &LogicalId) {
        if let Ok(runtime) = self.runtime(logical_id) {
            let mut turn = runtime.gate.subscribe();
            if tokio::time::timeout(Duration::from_secs(5), turn.wait_for(Option::is_none))
                .await
                .is_err()
            {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    "turn drain expired; forcing host retirement"
                );
            }
        }
    }

    #[must_use]
    pub fn in_memory(config: ActorServiceConfig) -> Self {
        Self::new(Arc::new(crate::store::MemorySwarmStore::new()), config)
    }

    /// Whether this executor may stop the Vault host of `id`.
    ///
    /// Mini shares one stop ledger across keyed executors, so a ledger entry
    /// alone is not ownership. The standalone constructor (`key = None`) serves
    /// every id.
    fn serves_vault_key(&self, id: &str) -> bool {
        self.key.as_ref().is_none_or(|key| key.as_str() == id)
    }

    /// Stop Vault admission for this executor's scope.
    ///
    /// The actor calls this before `shutdown_all`; the keyed directory calls it
    /// once for its whole shared ledger. A keyed executor must not retire a
    /// shared ledger on its own, or one key's stop would refuse another key's
    /// still-valid host.
    pub fn retire_vault_hosts(&self) {
        self.config.vaults.stops.retire();
    }

    /// Refuse a command addressed to another key.
    ///
    /// A key mismatch is a routing bug, not an unknown session: the caller
    /// reached the wrong executor and must see it instead of another session's
    /// data. The standalone (test) constructor accepts any key.
    fn ensure_key(&self, logical_id: &str) -> Result<(), SwarmError> {
        if self
            .key
            .as_ref()
            .is_none_or(|key| key.as_str() == logical_id)
        {
            return Ok(());
        }
        Err(SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidRequest,
            "logicalId does not match the executor key",
        ))
    }

    /// The live runtime of this key, if the slot currently holds it.
    fn slot_for(&self, logical_id: &LogicalId) -> Option<Arc<SessionRuntime>> {
        self.slot_for_key(logical_id.as_str())
    }

    fn slot_for_key(&self, logical_id: &str) -> Option<Arc<SessionRuntime>> {
        self.slot
            .lock()
            .as_ref()
            .filter(|runtime| runtime.log.logical_id() == logical_id)
            .cloned()
    }

    /// Publish the one runtime this executor may hold.
    ///
    /// A host replacement publishes over the previous runtime; only the
    /// `None -> Some` transition is a new live host, so replacing the
    /// generation cannot double the gauge.
    fn publish_runtime(&self, runtime: Arc<SessionRuntime>) {
        let mut slot = self.slot.lock();
        let was_empty = slot.is_none();
        *slot = Some(runtime);
        drop(slot);
        if was_empty {
            self.counters.host_started();
        }
    }

    /// Drop the runtime of `logical_id` without returning it.
    fn clear_runtime(&self, logical_id: &str) {
        let mut slot = self.slot.lock();
        if slot
            .as_ref()
            .is_some_and(|runtime| runtime.log.logical_id() == logical_id)
        {
            *slot = None;
            drop(slot);
            self.counters.host_stopped();
        }
    }

    /// Whether this instance owns a live ACP host for `logical_id`.
    #[must_use]
    pub fn is_live(&self, logical_id: &LogicalId) -> bool {
        self.slot_for(logical_id).is_some()
    }

    /// Test-only forwarding of the host's `mcp/list` projection for one session.
    ///
    /// E2E tests poll this instead of sleeping after `tools/list`; it is not
    /// wired to any HTTP route and returns the host's existing projection as-is.
    #[doc(hidden)]
    pub async fn mcp_server_list(&self, logical_id: &str) -> Result<Value, SwarmError> {
        self.ensure_key(logical_id)?;
        let child = self
            .slot_for_key(logical_id)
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
    async fn subagent_resources(
        &self,
        logical_id: &LogicalId,
    ) -> Result<Arc<dyn SessionResources>, SwarmError> {
        if let Some(resources) = self
            .slot_for(logical_id)
            .and_then(|runtime| runtime.child.session_resources())
            .or_else(|| self.session_resources.clone())
        {
            return Ok(resources);
        }
        self.subagent_reader.resources().await
    }

    async fn subagent_records(
        &self,
        logical_id: &LogicalId,
        root_session_id: &str,
    ) -> Result<Vec<SubagentRecord>, SwarmError> {
        let resources = self.subagent_resources(logical_id).await?;
        records_from(resources.as_ref(), root_session_id).await
    }

    fn runtime(&self, logical_id: &LogicalId) -> Result<Arc<SessionRuntime>, SwarmError> {
        self.slot_for(logical_id)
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
            .slot_for(logical_id)
            .is_some_and(|current| Arc::ptr_eq(&current, admitted))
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
    fn child_config(&self, spec: ChildSpec<'_>) -> ChildConfig {
        let session_store = self.session_store();
        ChildConfig {
            capability_profile: self.config.capability_profile,
            cwd: spec.cwd,
            session_store,
            machine_id: self.config.machine_id,
            workspace_root: self.config.workspace_root.clone(),
            settings_json: self.config.settings_json.clone(),
            model: spec.model,
            instructions: spec.instructions,
            mcp_tools: spec.mcp_tools,
            workspace: spec.workspace,
            artifacts_mcp: self.artifacts_mcp(spec.logical_id, &spec.root_session_id),
            root_session_id: spec.root_session_id,
            session_resources: self.session_resources.as_ref().map(Arc::clone),
        }
    }

    /// Mint a fresh per-session artifact token for one host attach. Injection
    /// requires an artifact backend, the gateway's reachable internal base URL
    /// and the deployment-derived signing key.
    fn artifacts_mcp(
        &self,
        logical_id: &LogicalId,
        root_session_id: &str,
    ) -> Option<ArtifactsMcpBinding> {
        self.config.artifacts.as_ref()?;
        let base = self.config.internal_base_url.as_deref()?;
        let Some(key) = self.config.artifact_mcp_key.as_ref() else {
            tracing::warn!(
                logical_id = logical_id.as_str(),
                "artifacts are configured without an artifact MCP signing key; skipping injection"
            );
            return None;
        };
        Some(ArtifactsMcpBinding {
            url: format!(
                "{}{}",
                base.trim_end_matches('/'),
                crate::artifacts::mcp::ROUTE_PATH
            ),
            token: key.mint(logical_id, root_session_id),
        })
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
        has_open_turn: bool,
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
            has_open_turn,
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
        let runtime = self.slot_for(logical_id);
        if let Some(runtime) = &runtime {
            if runtime.child.recovering() {
                row.state = SessionState::Running;
            }
            runtime.log.settle_expired_approvals().await?;
        }
        // Re-read the sequence so a concurrently appended item is reflected.
        let last_item_seq = self.last_seq(logical_id).await?;
        row.last_item_seq = last_item_seq;
        let turn = runtime.as_ref().and_then(|runtime| runtime.gate.slot());
        let has_open_turn = runtime
            .as_ref()
            .is_some_and(|runtime| runtime.log.has_open_turn())
            || match self.store.swarm_has_open_turn(&row.logical_id).await {
                Ok(open) => open,
                Err(error) => {
                    tracing::warn!(
                        logical_id = %row.logical_id,
                        %error,
                        "swarm session projection could not read the open turn"
                    );
                    false
                }
            };
        let sandbox = self.sandbox_view(&row).await?;
        let required_actions = self.live_required_actions(logical_id);
        let view = self
            .session_view(&row, turn, has_open_turn, sandbox, required_actions)
            .await;
        // `sessions.retrieve` reports the persisted turn aggregate; `list` does
        // not pay one turn scan per row and keeps `usage: null`.
        crate::service::usage::with_session_usage(self.store.as_ref(), view).await
    }

    /// Current pending approvals of the live runtime (empty when not live).
    fn live_required_actions(&self, logical_id: &LogicalId) -> Vec<Value> {
        self.slot_for(logical_id)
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

    /// Run one `_peri/attempt` turn and await its reply.
    /// Read one `_peri/history/read` page from the host. Paging never mutates
    /// `swarm_items` and never starts a turn.
    pub async fn load_history(
        &self,
        logical_id: &LogicalId,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<HostHistoryPage, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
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
        self.ensure_key(logical_id.as_str())?;
        if start.cursor().is_none() {
            return Ok(Vec::new());
        }
        let session = self.require_row(logical_id).await?;
        let live_open_turn = self
            .slot_for(logical_id)
            .is_some_and(|runtime| runtime.log.has_open_turn());
        crate::service::replay_backlog(self.store.as_ref(), &session, start, live_open_turn).await
    }
}

#[cfg(test)]
#[path = "service/activity_test.rs"]
mod activity_test;
#[cfg(test)]
#[path = "service/artifacts_mcp_test.rs"]
mod artifacts_mcp_test;
#[cfg(test)]
#[path = "service/reserved_labels_test.rs"]
mod reserved_labels_test;
#[cfg(test)]
#[path = "service/retirement_test.rs"]
mod retirement_test;
#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
