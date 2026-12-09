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

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
mod control;
mod create;
mod directory;
mod errors;
mod factory;
pub(crate) mod handoff;
mod host;
mod lifecycle;
mod local;
mod retirement;
mod subscription;
pub(crate) mod turn_job;
mod turns;
mod vault_sessions;

use errors::*;

use activation::Activation;
use activity::{ActivityKind, ActivityLedger};
use commit::{CommitJob, InflightGuard, PreparedInput};
use control::{TurnGate, TurnSlot};
use handoff::{LocalHandoff, ManagedTasks, TurnHandoff};
use local::{spawn_init_task, InitGate, LocalAdmission, DEFAULT_INIT_WAIT_MS};
use subscription::{RegisterMode, StreamHub};

pub use directory::LocalSessionDirectory;
pub use factory::SessionFactory;
pub use handoff::ManualHandoff;
pub(crate) use lifecycle::settle_ownerless_sessions;
pub use local::{CloseReason, LocalOptions, LocalStats};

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
pub(crate) struct SessionRuntime {
    child: Arc<AcpChild>,
    log: Arc<ItemLog>,
    vault: Option<VaultLive>,
    /// The host's last reported `pendingTasks` snapshot (subagents and other
    /// work that only this host can finish). `0` after a new turn starts; a new
    /// host starts at `0` because it owns no background work yet.
    pending_background: AtomicU32,
    /// Test-only stand-in for [`Self::vault`]: the real Vault host needs a full
    /// bridge, and retirement routing is what the lib test exercises.
    #[cfg(test)]
    vault_marker: bool,
    /// 该宿主代次的控制归属：准入、运行 slot、steer 目标与取消收据。
    /// 宿主替换会换一个新的 gate，旧代次的迟到控制无法命中新 turn。
    gate: TurnGate,
    /// 仅供测试观察准入快照已读取；生产路径没有此通知，不改变生产时序。
    #[cfg(test)]
    steer_waiting: tokio::sync::Notify,
}

impl SessionRuntime {
    fn new(child: Arc<AcpChild>, log: Arc<ItemLog>) -> Self {
        Self {
            child,
            log,
            vault: None,
            pending_background: AtomicU32::new(0),
            #[cfg(test)]
            vault_marker: false,
            gate: TurnGate::new(),
            #[cfg(test)]
            steer_waiting: tokio::sync::Notify::new(),
        }
    }

    /// Background work reported by the host's last prompt reply.
    pub(super) fn pending_background(&self) -> u32 {
        self.pending_background.load(Ordering::SeqCst)
    }

    /// Record the host's `pendingTasks` snapshot; the next turn clears it.
    pub(super) fn set_pending_background(&self, pending: u32) {
        self.pending_background.store(pending, Ordering::SeqCst);
    }

    /// Whether retirement must take the dedicated Vault proof path.
    pub(super) fn has_vault(&self) -> bool {
        self.vault.is_some() || self.vault_marker_for_test()
    }

    #[cfg(test)]
    pub(super) fn mark_vault_for_test(&mut self) {
        self.vault_marker = true;
    }

    #[cfg(test)]
    fn vault_marker_for_test(&self) -> bool {
        self.vault_marker
    }

    #[cfg(not(test))]
    fn vault_marker_for_test(&self) -> bool {
        false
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
        self.gate.is_running()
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
            self.runtime.gate.clear_if(&self.request_id);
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
            // 中止结算期间宿主可能已被替换；旧 lease 只清自己的目标。
            runtime.gate.clear_if(&request_id);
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
    /// Serialized activation of an executor that is not owned through an `Arc`
    /// (standalone tests and the Cluster builder); kept so the cluster path
    /// does not change in this slice.
    activation_inline: AsyncMutex<Option<Arc<Activation>>>,
    /// Host assembly single-flight: one key, one `session/new`/`session/load`.
    live_init: Arc<InitGate<bool>>,
    /// Per-command budget for waiting on [`Self::live_init`] and
    /// [`Self::activation`], in milliseconds. The keyed directory injects its
    /// [`LocalOptions`]; other assemblies keep the default.
    init_wait_budget_ms: AtomicU64,
    /// Directory-wide cold-key admission, installed once when the keyed
    /// directory assembles this executor. Standalone and Cluster executors have
    /// none and never queue on it.
    admission: OnceLock<Arc<LocalAdmission>>,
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
        )
    }

    /// The single place that materializes a service value.
    fn assemble(
        store: Arc<dyn SwarmStore>,
        config: Arc<ActorServiceConfig>,
        session_resources: Option<Arc<dyn SessionResources>>,
        subagent_reader: Arc<SubagentReader>,
        actor_stop: CancellationToken,
        key: Option<LogicalId>,
        self_ref: Option<Weak<AcpSwarmService>>,
    ) -> Self {
        let tasks = ManagedTasks::new();
        let activity = ActivityLedger::new();
        let handoff: Arc<dyn TurnHandoff> =
            Arc::new(LocalHandoff::new(Arc::clone(&tasks), Arc::clone(&activity)));
        Self {
            store,
            config,
            max_subscriptions: crate::service::DEFAULT_MAX_SUBSCRIPTIONS,
            session_resources,
            key,
            slot: Mutex::new(None),
            hub: Mutex::new(None),
            inflight_commits: Arc::new(Mutex::new(HashSet::new())),
            tasks,
            activity,
            handoff,
            manual_handoff: None,
            structure: AsyncMutex::new(()),
            activation: InitGate::new(),
            activation_inline: AsyncMutex::new(None),
            live_init: InitGate::new(),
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
    fn generation_closed() -> SwarmError {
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
    #[cfg(feature = "full")]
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

    #[cfg(feature = "full")]
    pub(super) fn with_actor_stop(mut self, actor_stop: CancellationToken) -> Self {
        self.actor_stop = actor_stop;
        self
    }

    #[cfg(feature = "full")]
    pub(super) async fn drain_stopping_turn(&self, logical_id: &LogicalId) {
        if let Ok(runtime) = self.runtime(logical_id) {
            let mut turn = runtime.gate.subscribe();
            let _ = turn.wait_for(Option::is_none).await;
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
    fn publish_runtime(&self, runtime: Arc<SessionRuntime>) {
        *self.slot.lock() = Some(runtime);
    }

    /// Drop the runtime of `logical_id` without returning it.
    fn clear_runtime(&self, logical_id: &str) {
        let mut slot = self.slot.lock();
        if slot
            .as_ref()
            .is_some_and(|runtime| runtime.log.logical_id() == logical_id)
        {
            *slot = None;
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
    async fn subagent_records(
        &self,
        logical_id: &LogicalId,
        root_session_id: &str,
    ) -> Result<Vec<SubagentRecord>, SwarmError> {
        let live = self
            .slot_for(logical_id)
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
        let turn = runtime.and_then(|runtime| runtime.gate.slot());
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

    /// Run one `session/prompt` turn and await its reply.
    /// Read one `session/load` page from the host. Paging never mutates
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
#[path = "service/retirement_test.rs"]
mod retirement_test;
#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
