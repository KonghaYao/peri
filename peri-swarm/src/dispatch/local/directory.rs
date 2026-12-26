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
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{
    AcquireOutcome, BeginClose, CloseReason, CommandClass, EntryLease, EntryState, IdleBegin,
    IdleScheduler, IdleStep, KeyEntry, LocalAdmission, LocalOptions, LocalStats,
};
use crate::actor::runtime::ChildShutdown;
use crate::actor::service::retirement::{
    first_incomplete_report, stop_unconfirmed_error, DeleteDisposition, RetirementOutcome,
};
use crate::actor::service::{
    settle_ownerless_sessions, AcpSwarmService, HostAdmission, InitPermit, SessionFactory,
};
use crate::dispatch::{SessionCommands, SessionOverlay};
use crate::domain::{
    ApprovalDecision, EventCursor, InputKind, InputOutcome, InputSubmission, ItemPage, ItemsWindow,
    LogicalId, OfficialSubagent, OfficialTurn, SessionView, SubagentPage, SubagentsWindow,
    SwarmError, TurnPage, TurnsWindow,
};
use crate::service::{
    ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EventSubscription,
    SessionUpdateCommand,
};
use crate::store::{store_failure, SwarmStore};

/// 新代次发布与进程封闭入口共享同一临界区。删除任务持有索引直到停止完成。
#[derive(Default)]
struct DirectoryIndex {
    entries: HashMap<String, Arc<KeyEntry>>,
    generations: u64,
    closed: bool,
}

impl DirectoryIndex {
    fn remove(
        &mut self,
        key: &str,
        entry: &Arc<KeyEntry>,
        idle: Option<&Arc<IdleScheduler>>,
    ) -> bool {
        if !self
            .entries
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, entry))
        {
            return false;
        }
        self.entries.remove(key);
        if let Some(scheduler) = idle {
            scheduler.disarm(key, entry.generation());
        }
        true
    }
}

pub struct LocalSessionDirectory {
    factory: SessionFactory,
    store: Arc<dyn SwarmStore>,
    options: LocalOptions,
    /// 唯一键洪峰的共享准入池；容量与队列来自 [`LocalOptions`]。
    admission: Arc<LocalAdmission>,
    index: Arc<Mutex<DirectoryIndex>>,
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
            index: Arc::default(),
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
    /// Mini supervises this as a required task when idle retirement is enabled.
    /// A plain directory (no `idle_after`) returns immediately.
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
        match self.admit_entry(key) {
            Ok(entry) => Arc::clone(entry.executor()),
            Err(_) => {
                // Preserve the infallible inspection API without publishing a new
                // generation or granting host admission after shutdown.
                let executor = self.factory.shared_executor(key.clone());
                executor.set_retired(true);
                executor.install_admission(self.admission.clone());
                executor
            }
        }
    }

    /// Current counters; each entry is read once and no lock is held across it.
    #[must_use]
    pub fn stats(&self) -> LocalStats {
        let (admission_active, admission_waiting) = self.admission.stats();
        let (entries, generations) = {
            let index = self.index.lock();
            (
                index.entries.values().cloned().collect::<Vec<_>>(),
                index.generations,
            )
        };
        let mut stats = LocalStats {
            entries: entries.len(),
            generations,
            admission_active,
            admission_waiting,
            armed_deadlines: self.armed_deadlines(),
            ..LocalStats::default()
        };
        for entry in entries {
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

    #[cfg(test)]
    pub(crate) fn entry_for(&self, key: &LogicalId) -> Arc<KeyEntry> {
        self.admit_entry(key).expect("test directory is open")
    }

    /// The key's current generation, allocating it on first use.
    fn admit_entry(&self, key: &LogicalId) -> Result<Arc<KeyEntry>, SwarmError> {
        let mut index = self.index.lock();
        if index.closed {
            return Err(AcpSwarmService::generation_closed());
        }
        if let Some(entry) = index.entries.get(key.as_str()) {
            return Ok(Arc::clone(entry));
        }
        index.generations += 1;
        let generation = index.generations;
        let executor = self.factory.shared_executor(key.clone());
        executor.set_init_wait_budget(self.options.init_wait_budget);
        executor.install_admission(self.admission.clone());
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
        index
            .entries
            .insert(key.as_str().to_owned(), Arc::clone(&entry));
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
        Ok(entry)
    }

    /// Reserve before publishing a new executor. Rejected or cancelled requests
    /// must not leave one empty shell per caller-supplied id in the directory.
    async fn reserve_new_key(
        &self,
        key: &LogicalId,
    ) -> Result<Option<Box<dyn InitPermit>>, SwarmError> {
        if self.peek(key).is_some() {
            return Ok(None);
        }
        Arc::clone(&self.admission)
            .reserve(key.as_str())
            .await
            .map(Some)
    }

    /// Take the command lease for the key, re-addressing a removed generation.
    async fn lease(&self, key: &LogicalId, class: CommandClass) -> Result<EntryLease, SwarmError> {
        let start = Instant::now();
        let deadline = start + self.options.retire_wait_budget;
        loop {
            let entry = self.admit_entry(key)?;
            match entry
                .acquire(class, deadline.saturating_duration_since(Instant::now()))
                .await
            {
                Ok(lease) => {
                    if self.index.lock().closed {
                        return Err(AcpSwarmService::generation_closed());
                    }
                    tracing::trace!(
                        logical_id = key.as_str(),
                        generation = lease.generation(),
                        "local command admitted"
                    );
                    return Ok(lease);
                }
                Err(AcquireOutcome::Removed) => {
                    if Instant::now() >= deadline {
                        return Err(closing_timeout(key, start));
                    }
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
        self.index
            .lock()
            .remove(key.as_str(), entry, self.idle.get())
    }

    /// Settle every persisted turn the previous Mini process left open.
    ///
    /// The scan is process-wide by construction (one host per deployment), so
    /// it belongs to the directory rather than to any one key's executor.
    pub async fn settle_ownerless_sessions(&self) -> Result<usize, SwarmError> {
        settle_ownerless_sessions(self.store.as_ref(), self.factory.session_resources()).await
    }

    /// Stop every key's host before the process closes its stores.
    ///
    /// Retirement happens once for the shared ledger before the fan-out: no key
    /// may start a new Vault host while the others are stopping. One absolute
    /// deadline bounds the whole fan-out, so N keys do not multiply the grace
    /// period; a key that runs out closes immediately and its turns are settled
    /// as `host_exited`.
    pub async fn shutdown_all_and_settle(&self, grace: Duration) -> Vec<ChildShutdown> {
        let deadline = Instant::now() + grace;
        let entries = {
            let mut index = self.index.lock();
            index.closed = true;
            index
                .entries
                .iter()
                .map(|(key, entry)| (key.clone(), Arc::clone(entry)))
                .collect::<Vec<_>>()
        };
        self.admission.close();
        self.factory.retire_vaults();
        if let Some(idle) = self.idle.get() {
            idle.drain(deadline.saturating_duration_since(Instant::now()))
                .await;
        }
        let shutdowns = entries
            .into_iter()
            .map(|(key, entry)| async move { self.shutdown_entry(&key, &entry, deadline).await });
        futures::future::join_all(shutdowns)
            .await
            .into_iter()
            .flatten()
            .collect()
    }

    /// Take the same close ownership as delete and idle. A late expiry may still
    /// own the host after drain timed out; racing it would lose its stop proof.
    async fn shutdown_entry(
        &self,
        key: &str,
        entry: &Arc<KeyEntry>,
        deadline: Instant,
    ) -> Vec<ChildShutdown> {
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let mut guard = loop {
            match entry.begin_closing(CloseReason::ProcessExit) {
                BeginClose::Started(guard) => break guard,
                BeginClose::Removed => return Vec::new(),
                BeginClose::AlreadyClosing => {
                    if !entry.wait_closed(remaining()).await {
                        tracing::warn!(
                            logical_id = key,
                            generation = entry.generation(),
                            "prior close still owns this generation at shutdown"
                        );
                        return Vec::new();
                    }
                }
                BeginClose::StopUnconfirmed { report } => {
                    tracing::warn!(
                        logical_id = key,
                        generation = entry.generation(),
                        report,
                        "prior close left an unconfirmed stop at shutdown"
                    );
                    return Vec::new();
                }
            }
        };
        guard.require_proof();
        if !entry.wait_commands_drained(remaining()).await {
            tracing::warn!(
                logical_id = key,
                generation = entry.generation(),
                "commands did not drain before forced host shutdown"
            );
        }
        let reports = entry.executor().shutdown_all_and_settle(remaining()).await;
        if let Some(report) = first_incomplete_report(&reports) {
            guard.stop_unconfirmed(report.to_owned());
        } else {
            self.index.lock().remove(key, entry, self.idle.get());
            guard.removed();
        }
        reports
    }

    /// Number of keys currently held; peek must not add one.
    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.index.lock().entries.len()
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
        self.index.lock().entries.get(key.as_str()).cloned()
    }

    fn peek_key(&self, key: &str) -> Option<Arc<KeyEntry>> {
        self.index.lock().entries.get(key).cloned()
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
        let mut guard = match entry.begin_idle_close(generation, now, idle_after, retry) {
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
        guard.require_proof();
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
        let start = Instant::now();
        let deadline = start + self.options.retire_wait_budget;
        loop {
            let entry = self.admit_entry(id)?;
            let budget = deadline.saturating_duration_since(Instant::now());
            match entry.begin_closing(CloseReason::Delete) {
                BeginClose::Started(mut guard) => {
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
                    // Once the transaction starts, HTTP cancellation must not
                    // reopen a generation whose row or host may already be gone.
                    // The close guard keeps this task visible to process drain.
                    let id = id.clone();
                    let index = Arc::clone(&self.index);
                    let idle = self.idle.get().cloned();
                    guard.require_proof();
                    let deletion = tokio::spawn(async move {
                        let result = entry.executor().delete_session(&id).await;
                        match DeleteDisposition::from_result(&result) {
                            DeleteDisposition::Removed => {
                                index.lock().remove(id.as_str(), &entry, idle.as_ref());
                                guard.removed();
                            }
                            DeleteDisposition::StopUnconfirmed(report) => {
                                if let Some(idle) = idle.as_ref() {
                                    idle.disarm(id.as_str(), entry.generation());
                                }
                                guard.stop_unconfirmed(report);
                            }
                            DeleteDisposition::Reopen => {
                                guard.reopen();
                                entry.touch();
                            }
                        }
                        result
                    });
                    return deletion.await.map_err(|error| {
                        tracing::error!(%error, "local delete task terminated without a stop proof");
                        SwarmError::upstream_unavailable("local_delete_task_lost")
                    })?;
                }
                BeginClose::StopUnconfirmed { report } => {
                    return Err(stop_unconfirmed_error(
                        id,
                        Some(entry.generation()),
                        &report,
                    ));
                }
                BeginClose::Removed if Instant::now() >= deadline => {
                    return Err(closing_timeout(id, start))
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
        let index = self.index.lock();
        formatter
            .debug_struct("LocalSessionDirectory")
            .field("keys", &index.entries.len())
            .field("generations", &index.generations)
            .field("closed", &index.closed)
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
    if dir.index.lock().closed {
        return Err(AcpSwarmService::generation_closed());
    }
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
        let reserved = self.reserve_new_key(&command.logical_id).await?;
        self.lease(&command.logical_id, CommandClass::Work)
            .await?
            .executor()
            .create_session_command(command, reserved)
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
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Work)
            .await?
            .executor()
            .update_session(id, command)
            .await
    }

    async fn delete_session(&self, id: &LogicalId) -> Result<(), SwarmError> {
        require_existing(self, id).await?;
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

    async fn read_history(
        &self,
        id: &LogicalId,
        query: crate::domain::HistoryQuery,
    ) -> Result<crate::domain::HistoryPage, SwarmError> {
        require_existing(self, id).await?;
        self.lease(id, CommandClass::Read)
            .await?
            .executor()
            .read_history(id, query)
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
        require_existing(self, id).await?;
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
        require_existing(self, id).await?;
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
        require_existing(self, id).await?;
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
        // The subscription takes its own same-key permit during registration.
        let _reserved = self.reserve_new_key(id).await?;
        self.lease(id, CommandClass::Work)
            .await?
            .executor()
            .open_stream(id)
            .await
    }

    /// A list overlay must stay a read: an unknown key has no live host to
    /// report, a closing generation is not probed, and a cold executor would
    /// allocate one to answer `None`.
    async fn live_overlay(&self, id: &LogicalId) -> Result<Option<SessionOverlay>, SwarmError> {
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
#[path = "commands_test.rs"]
mod commands_test;
