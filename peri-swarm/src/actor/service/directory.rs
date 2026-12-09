//! Mini 的按键目录：`logicalId` → 一个代次的执行者。
//!
//! 目录只保存活动项。短锁仅保护查找、代次分配与发布，锁内不做任何 `await`；因此
//! 一个键阻塞在 store 或 ACP 时，其它键仍可建立自己的执行者并推进。
//!
//! 每个条目携带一个进程内单调代次。删除先把条目翻到 `Closing`（挡住同键的新命令
//! 与创建），再删除行、停宿主；确认后按代次移除，旧代次迟到的完成不会移除新代。
//!
//! 预订阅（`open_stream`）允许创建执行者：`create_session` 之前就要有接收端。
//! `live_overlay` 只观察已存在的条目，不能让一次 list 冷启动 ACP 宿主。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::local::{
    AcquireOutcome, BeginClose, CloseReason, CommandClass, EntryLease, EntryState, IdleBegin,
    IdleScheduler, IdleStep, KeyEntry, LocalAdmission, LocalOptions, LocalStats,
};
use super::retirement::{
    first_incomplete_report, is_stop_unconfirmed, stop_report_from_error, stop_unconfirmed_error,
    RetirementOutcome,
};
use super::*;
use crate::actor::runtime::ChildShutdown;

pub struct LocalSessionDirectory {
    factory: SessionFactory,
    store: Arc<dyn SwarmStore>,
    options: LocalOptions,
    /// 唯一键洪峰的共享准入池；容量与队列来自 [`LocalOptions`]。
    admission: Arc<LocalAdmission>,
    entries: Mutex<HashMap<String, Arc<KeyEntry>>>,
    /// 已分配的最后一个代次；只在目录锁内推进，永不复用。
    generations: AtomicU64,
    /// 空闲退役调度器；只有 [`Self::with_idle`] 在 `idle_after` 启用时装入。
    idle: OnceLock<Arc<IdleScheduler>>,
}

impl LocalSessionDirectory {
    #[must_use]
    pub fn new(factory: SessionFactory, store: Arc<dyn SwarmStore>) -> Self {
        Self::with_options(factory, store, LocalOptions::default())
    }

    /// The plain directory; the idle scheduler is installed only by
    /// [`Self::with_idle`], so `idle_after` alone does not arm a timer here.
    #[must_use]
    pub fn with_options(
        factory: SessionFactory,
        store: Arc<dyn SwarmStore>,
        options: LocalOptions,
    ) -> Self {
        Self {
            factory,
            store,
            options,
            admission: LocalAdmission::new(
                options.max_initializing,
                options.max_init_waiters,
                options.admission_wait_budget,
            ),
            entries: Mutex::new(HashMap::new()),
            generations: AtomicU64::new(0),
            idle: OnceLock::new(),
        }
    }

    /// Mini assembly: the same directory with the idle scheduler enabled.
    ///
    /// `LocalOptions::idle_after` is the only switch; `None` builds the plain
    /// directory so existing call sites keep their exact semantics. The
    /// returned `Arc` owns the scheduler, which only holds a `Weak` back to the
    /// directory.
    #[must_use]
    pub fn with_idle(
        factory: SessionFactory,
        store: Arc<dyn SwarmStore>,
        options: LocalOptions,
    ) -> Arc<Self> {
        let directory = Arc::new(Self::with_options(factory, store, options));
        if let Some(idle_after) = options.idle_after {
            let scheduler = IdleScheduler::new(
                Arc::downgrade(&directory),
                idle_after,
                options.idle_retry,
                options.retire_grace,
            );
            let _ = directory.idle.set(scheduler);
        }
        directory
    }

    /// Run the idle scheduler until the process cancels `token`.
    ///
    /// Mini registers this as an optional supervised task; a plain directory
    /// (no `idle_after`) returns immediately, so the caller may always spawn it.
    pub async fn run_idle_sessions(&self, token: CancellationToken) -> Result<(), String> {
        let Some(scheduler) = self.idle.get() else {
            return Ok(());
        };
        scheduler.run(token).await;
        Ok(())
    }

    /// Deadlines still armed; a drained scheduler reports zero.
    #[must_use]
    pub fn armed_deadlines(&self) -> usize {
        self.idle
            .get()
            .map_or(0, |scheduler| scheduler.pending_deadlines())
    }

    /// The key's executor, assembled with a fresh generation on first use.
    ///
    /// Assembly only clones deployment handles, so the directory lock never
    /// spans a store, ACP or network wait and another key's blocked work cannot
    /// hold this lookup. Commands go through [`Self::lease`] so a closing
    /// generation is never handed out as a new command.
    pub fn executor(&self, key: &LogicalId) -> Arc<AcpSwarmService> {
        Arc::clone(self.entry_for(key).executor())
    }

    /// Current counters; each entry is read once and no lock is held across it.
    #[must_use]
    pub fn stats(&self) -> LocalStats {
        let (admission_active, admission_waiting) = self.admission.stats();
        let entries = self.entries.lock();
        let mut stats = LocalStats {
            entries: entries.len(),
            generations: self.generations.load(Ordering::SeqCst),
            admission_active,
            admission_waiting,
            armed_deadlines: self.armed_deadlines(),
            ..LocalStats::default()
        };
        for entry in entries.values() {
            let (state, commands, waiting) = entry.observe();
            match state {
                EntryState::Live => stats.live += 1,
                EntryState::Closing { .. } => stats.retiring += 1,
                EntryState::StopUnconfirmed { .. } => stats.stop_unconfirmed += 1,
                EntryState::Removed => {}
            }
            stats.active_commands += commands;
            stats.waiting_commands += waiting;
        }
        stats
    }

    /// The key's current generation, allocating it on first use.
    pub(crate) fn entry_for(&self, key: &LogicalId) -> Arc<KeyEntry> {
        let mut entries = self.entries.lock();
        if let Some(entry) = entries.get(key.as_str()) {
            return Arc::clone(entry);
        }
        let generation = self.generations.fetch_add(1, Ordering::SeqCst) + 1;
        let executor = self.factory.shared_executor(key.clone());
        executor.set_init_wait_budget(self.options.init_wait_budget);
        executor.install_admission(Arc::clone(&self.admission));
        let entry = Arc::new(KeyEntry::new(generation, executor));
        // Idle deadlines renew on every scoped release, including subscriptions
        // and turn tasks; the entry is the only owner of that deadline.
        let weak = Arc::downgrade(&entry);
        entry
            .executor()
            .set_activity_release_hook(Arc::new(move || {
                if let Some(entry) = weak.upgrade() {
                    entry.touch();
                }
            }));
        entries.insert(key.as_str().to_owned(), Arc::clone(&entry));
        // A new generation starts one idle period at creation: a pure read
        // leaves a retirable shell, and every later Work/Control release arms
        // the next deadline through the touch hook.
        if let Some(scheduler) = self.idle.get() {
            let key_owned = key.as_str().to_owned();
            let scheduler = Arc::clone(scheduler);
            entry.set_touch_hook(Arc::new(move |generation, active_at| {
                scheduler.arm(&key_owned, generation, active_at);
            }));
            entry.touch();
        }
        entry
    }

    /// Take the command lease for the key, re-addressing a removed generation.
    async fn lease(&self, key: &LogicalId, class: CommandClass) -> Result<EntryLease, SwarmError> {
        loop {
            let entry = self.entry_for(key);
            match entry.acquire(class, self.options.retire_wait_budget).await {
                Ok(lease) => {
                    tracing::trace!(
                        logical_id = key.as_str(),
                        generation = lease.generation(),
                        "local command admitted"
                    );
                    return Ok(lease);
                }
                Err(AcquireOutcome::Removed) => {
                    // The successor is a new generation (or will be created by
                    // the next lookup); yield so the remover can publish it.
                    tokio::task::yield_now().await;
                }
                Err(AcquireOutcome::Closing { since }) => {
                    return Err(closing_timeout(key, since));
                }
                Err(AcquireOutcome::StopUnconfirmed { report }) => {
                    return Err(stop_unconfirmed_error(
                        key,
                        Some(entry.generation()),
                        &report,
                    ));
                }
            }
        }
    }

    /// Remove `entry` only while the directory still holds this generation.
    ///
    /// Called by the delete completion and by tests: an old generation's late
    /// completion must never remove the successor created after it.
    pub(crate) fn remove_if_current(&self, key: &LogicalId, entry: &Arc<KeyEntry>) -> bool {
        let mut entries = self.entries.lock();
        let current = entries
            .get(key.as_str())
            .is_some_and(|current| Arc::ptr_eq(current, entry));
        if current {
            entries.remove(key.as_str());
        }
        current
    }

    /// Settle every persisted turn the previous Mini process left open.
    ///
    /// The scan is process-wide by construction (one host per deployment), so
    /// it belongs to the directory rather than to any one key's executor.
    pub async fn settle_ownerless_sessions(&self) -> Result<usize, SwarmError> {
        super::settle_ownerless_sessions(self.store.as_ref()).await
    }

    /// Stop every key's host before the process closes its stores.
    ///
    /// Retirement happens once for the shared ledger before the fan-out: no key
    /// may start a new Vault host while the others are stopping. One absolute
    /// deadline bounds the whole fan-out, so N keys do not multiply the grace
    /// period; a key that runs out closes immediately and its turns are settled
    /// as `host_exited`.
    pub async fn shutdown_all_and_settle(&self, grace: Duration) -> Vec<ChildShutdown> {
        // Close the idle timer before the fan-out: a sweep that already owns an
        // entry must finish (bounded by `grace`) so the process exit does not
        // close the same host twice.
        if let Some(idle) = self.idle.get() {
            idle.drain(grace).await;
        }
        self.factory.retire_vaults();
        let executors: Vec<_> = self
            .entries
            .lock()
            .values()
            .map(|entry| Arc::clone(entry.executor()))
            .collect();
        let deadline = tokio::time::Instant::now() + grace;
        let shutdowns = executors.into_iter().map(|executor| {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            async move { executor.shutdown_all_and_settle(remaining).await }
        });
        futures::future::join_all(shutdowns)
            .await
            .into_iter()
            .flatten()
            .collect()
    }

    /// Number of keys currently held; peek must not add one.
    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.entries.lock().len()
    }

    /// The shared admission pool; tests hold a slot to drive saturation.
    #[cfg(test)]
    pub(crate) fn admission(&self) -> &Arc<LocalAdmission> {
        &self.admission
    }

    /// The idle scheduler; lib tests drive `sweep_once` without a task.
    #[cfg(test)]
    pub(crate) fn idle_scheduler(&self) -> Option<&Arc<IdleScheduler>> {
        self.idle.get()
    }

    fn peek(&self, key: &LogicalId) -> Option<Arc<KeyEntry>> {
        self.entries.lock().get(key.as_str()).cloned()
    }

    fn peek_key(&self, key: &str) -> Option<Arc<KeyEntry>> {
        self.entries.lock().get(key).cloned()
    }

    /// One idle expiry: re-check under the entry lock, close outside it.
    ///
    /// The scheduler is the only caller. A stale `(key, generation, deadline)`
    /// tuple is dropped, a blocked generation is re-armed, and an unconfirmed
    /// stop keeps this exact generation addressable (a successor must observe
    /// 502 instead of publishing a second executor).
    pub(crate) async fn retire_idle_generation(
        &self,
        key: &str,
        generation: u64,
        now: Instant,
        idle_after: Duration,
        retry: Duration,
        grace: Duration,
    ) -> IdleStep {
        let Some(entry) = self.peek_key(key) else {
            return IdleStep::Stale;
        };
        if entry.generation() != generation {
            return IdleStep::Stale;
        }
        let guard = match entry.begin_idle_close(generation, now, idle_after, retry) {
            IdleBegin::Started(guard) => guard,
            IdleBegin::NotDue(at) => return IdleStep::Rearmed(at),
            IdleBegin::StopUnconfirmed { report } => {
                tracing::debug!(
                    logical_id = key,
                    generation,
                    report,
                    "idle retirement skipped: the stop is still unconfirmed"
                );
                return IdleStep::StopUnconfirmed;
            }
            IdleBegin::Stale => return IdleStep::Stale,
        };
        let Ok(id) = LogicalId::parse(key) else {
            guard.reopen();
            return IdleStep::Stale;
        };
        match entry
            .executor()
            .close_generation(&id, CloseReason::Idle, grace)
            .await
        {
            Ok(RetirementOutcome::Retired { .. }) => {
                // Remove before waking waiters, exactly like delete: a command
                // that observes `Removed` must find the successor.
                self.remove_if_current(&id, &entry);
                guard.removed();
                IdleStep::Retired
            }
            Ok(RetirementOutcome::Blocked(blockers)) => {
                guard.reopen();
                tracing::debug!(
                    logical_id = key,
                    generation,
                    blockers = %blockers.describe(),
                    "idle retirement is blocked; re-arming"
                );
                IdleStep::Rearmed(now + retry)
            }
            Ok(RetirementOutcome::StopUnconfirmed { reports, blockers }) => {
                let report = first_incomplete_report(&reports)
                    .unwrap_or("stop_unconfirmed")
                    .to_owned();
                tracing::warn!(
                    logical_id = key,
                    generation,
                    report,
                    blockers = %blockers.describe(),
                    "idle retirement could not confirm the stop; the generation stays blocked"
                );
                guard.stop_unconfirmed(report);
                IdleStep::StopUnconfirmed
            }
            Err(error) => {
                guard.reopen();
                tracing::warn!(
                    logical_id = key,
                    generation,
                    error = %error,
                    "idle retirement could not read the generation; re-arming"
                );
                IdleStep::Rearmed(now + retry)
            }
        }
    }

    async fn delete_generation(&self, id: &LogicalId) -> Result<(), SwarmError> {
        let budget = self.options.retire_wait_budget;
        loop {
            let entry = self.entry_for(id);
            match entry.begin_closing(CloseReason::Delete) {
                BeginClose::Started(guard) => {
                    // Entry closed, drain outside the lock: commands that
                    // entered before the flip may still be reading or
                    // committing, and the delete transaction must not race
                    // their writes.
                    if !entry.wait_commands_drained(budget).await {
                        let since = match entry.observe().0 {
                            EntryState::Closing { since, .. } => since,
                            _ => tokio::time::Instant::now(),
                        };
                        guard.reopen();
                        entry.touch();
                        return Err(closing_timeout(id, since));
                    }
                    let result = entry.executor().delete_session(id).await;
                    match &result {
                        Ok(()) => {
                            // Remove before waking waiters: a command that saw
                            // `Removed` re-addresses and must find the successor.
                            // A late completion of an older generation is
                            // refused by `remove_if_current`, so it cannot
                            // remove this one.
                            self.remove_if_current(id, &entry);
                            guard.removed();
                        }
                        Err(error) if is_stop_unconfirmed(error) => {
                            // The stop could not be proven: keep this exact
                            // generation so a rebuild returns 502 instead of
                            // publishing a second executor.
                            guard.stop_unconfirmed(stop_report_from_error(error));
                        }
                        Err(_) => {
                            guard.reopen();
                            entry.touch();
                        }
                    }
                    return result;
                }
                BeginClose::StopUnconfirmed { report } => {
                    return Err(stop_unconfirmed_error(
                        id,
                        Some(entry.generation()),
                        &report,
                    ));
                }
                BeginClose::Removed => tokio::task::yield_now().await,
                BeginClose::AlreadyClosing => {
                    if entry.wait_closed(budget).await {
                        continue;
                    }
                    let (state, _, _) = entry.observe();
                    let since = match state {
                        EntryState::Closing { since, .. } => since,
                        _ => tokio::time::Instant::now(),
                    };
                    return Err(closing_timeout(id, since));
                }
            }
        }
    }
}

impl std::fmt::Debug for LocalSessionDirectory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalSessionDirectory")
            .field("keys", &self.entries.lock().len())
            .field("generations", &self.generations.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

fn closing_timeout(id: &LogicalId, since: tokio::time::Instant) -> SwarmError {
    tracing::warn!(
        logical_id = id.as_str(),
        closing_ms = since.elapsed().as_millis(),
        "local key generation did not close within the caller budget"
    );
    SwarmError::queue_unavailable("local_generation_closing").with_details(serde_json::json!({
        "operation": "local_generation_closing",
        "reason": "generation_closing_timeout",
        "retryable": true,
        "logicalId": id.as_str(),
        "closingMs": u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX),
    }))
}

/// Reject a missing session before allocating a per-key executor.
///
/// Read commands arrive with caller-controlled ids; without this check every
/// unique missing id would leave an executor behind until idle retirement.
async fn require_existing(dir: &LocalSessionDirectory, key: &LogicalId) -> Result<(), SwarmError> {
    if dir.peek(key).is_some() {
        return Ok(());
    }
    match dir.store.swarm_get_session(key.as_str()).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(SwarmError::unknown_agent(key.as_str())),
        Err(error) => Err(store_failure("get_session", error)),
    }
}

#[async_trait]
impl SessionCommands for LocalSessionDirectory {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        self.lease(&command.logical_id, CommandClass::Work)
            .await?
            .executor()
            .create_session(command)
            .await
    }

    async fn get_session(&self, id: &LogicalId) -> Result<SessionView, SwarmError> {
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Read)
            .await?
            .executor()
            .get_session(id)
            .await
    }

    async fn update_session(
        &self,
        id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        self.lease(id, CommandClass::Work)
            .await?
            .executor()
            .update_session(id, command)
            .await
    }

    async fn delete_session(&self, id: &LogicalId) -> Result<(), SwarmError> {
        self.delete_generation(id).await
    }

    async fn list_turns(
        &self,
        id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Read)
            .await?
            .executor()
            .list_turns(id, window)
            .await
    }

    async fn get_turn(&self, id: &LogicalId, turn_id: &str) -> Result<OfficialTurn, SwarmError> {
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Read)
            .await?
            .executor()
            .get_turn(id, turn_id)
            .await
    }

    async fn list_subagents(
        &self,
        id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Read)
            .await?
            .executor()
            .list_subagents(id, window)
            .await
    }

    async fn get_subagent(
        &self,
        id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Read)
            .await?
            .executor()
            .get_subagent(id, subagent_id)
            .await
    }

    async fn list_items(
        &self,
        id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Read)
            .await?
            .executor()
            .list_items(id, window)
            .await
    }

    async fn accept_input(
        &self,
        id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        let class = match submission.kind {
            InputKind::User => CommandClass::Work,
            _ => CommandClass::Control,
        };
        self.lease(id, class)
            .await?
            .executor()
            .accept_input(id, submission)
            .await
    }

    /// Mini owns the host: the convenience entry waits for the turn terminal.
    async fn submit_input(
        &self,
        id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.lease(id, CommandClass::Work)
            .await?
            .executor()
            .submit_input(id, submission)
            .await
    }

    async fn respond_required_action(
        &self,
        id: &LogicalId,
        request_id: &str,
        decision: ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        self.lease(id, CommandClass::Control)
            .await?
            .executor()
            .respond_required_action(id, request_id, decision, input_id)
            .await
    }

    async fn subscribe(
        &self,
        id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Work)
            .await?
            .executor()
            .subscribe(id, start)
            .await
    }

    /// Pre-subscribe registers the key before its session exists.
    async fn open_stream(&self, id: &LogicalId) -> Result<EventSubscription, SwarmError> {
        self.lease(id, CommandClass::Work)
            .await?
            .executor()
            .open_stream(id)
            .await
    }

    /// A list overlay must stay a read: an unknown key has no live host to
    /// report, a closing generation is not probed, and a cold executor would
    /// allocate one to answer `None`.
    async fn live_overlay(
        &self,
        id: &LogicalId,
    ) -> Result<Option<crate::service::SessionOverlay>, SwarmError> {
        let Some(entry) = self.peek(id) else {
            return Ok(None);
        };
        let Some(lease) = entry.try_acquire(CommandClass::Read) else {
            return Ok(None);
        };
        lease.executor().live_overlay(id).await
    }
}

#[cfg(test)]
#[path = "directory_test.rs"]
mod directory_test;
