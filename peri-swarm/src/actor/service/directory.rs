//! Mini 的按键目录：`logicalId` → 单键执行者。
//!
//! 目录只保存活动项。短锁仅保护查找与发布，锁内不做任何 `await`；因此一个键
//! 阻塞在 store 或 ACP 时，其它键仍可建立自己的执行者并推进。
//!
//! 预订阅（`open_stream`）允许创建执行者：`create_session` 之前就要有接收端。
//! `live_overlay` 只观察已存在的执行者，不能让一次 list 冷启动 ACP 宿主。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;

use super::*;
use crate::actor::runtime::ChildShutdown;

pub struct LocalSessionDirectory {
    factory: SessionFactory,
    store: Arc<dyn SwarmStore>,
    entries: Mutex<HashMap<String, Arc<AcpSwarmService>>>,
}

impl LocalSessionDirectory {
    #[must_use]
    pub fn new(factory: SessionFactory, store: Arc<dyn SwarmStore>) -> Self {
        Self {
            factory,
            store,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The key's executor, assembled on first use.
    ///
    /// Assembly only clones deployment handles, so the directory lock never
    /// spans a store, ACP or network wait and another key's blocked work cannot
    /// hold this lookup.
    pub fn executor(&self, key: &LogicalId) -> Arc<AcpSwarmService> {
        let mut entries = self.entries.lock();
        if let Some(executor) = entries.get(key.as_str()) {
            return Arc::clone(executor);
        }
        let executor = Arc::new(self.factory.executor(key.clone()));
        entries.insert(key.as_str().to_owned(), Arc::clone(&executor));
        executor
    }

    /// Observe an existing executor without creating one.
    fn peek(&self, key: &LogicalId) -> Option<Arc<AcpSwarmService>> {
        self.entries.lock().get(key.as_str()).cloned()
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
        self.factory.retire_vaults();
        let executors: Vec<_> = self.entries.lock().values().cloned().collect();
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
}

impl std::fmt::Debug for LocalSessionDirectory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalSessionDirectory")
            .field("keys", &self.entries.lock().len())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl SessionCommands for LocalSessionDirectory {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        self.executor(&command.logical_id)
            .create_session(command)
            .await
    }

    async fn get_session(&self, id: &LogicalId) -> Result<SessionView, SwarmError> {
        self.executor(id).get_session(id).await
    }

    async fn update_session(
        &self,
        id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        self.executor(id).update_session(id, command).await
    }

    async fn delete_session(&self, id: &LogicalId) -> Result<(), SwarmError> {
        self.executor(id).delete_session(id).await
    }

    async fn list_turns(
        &self,
        id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        self.executor(id).list_turns(id, window).await
    }

    async fn get_turn(&self, id: &LogicalId, turn_id: &str) -> Result<OfficialTurn, SwarmError> {
        self.executor(id).get_turn(id, turn_id).await
    }

    async fn list_subagents(
        &self,
        id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        self.executor(id).list_subagents(id, window).await
    }

    async fn get_subagent(
        &self,
        id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        self.executor(id).get_subagent(id, subagent_id).await
    }

    async fn list_items(
        &self,
        id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        self.executor(id).list_items(id, window).await
    }

    async fn accept_input(
        &self,
        id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<AcceptedInput, SwarmError> {
        self.executor(id).accept_input(id, submission).await
    }

    /// The executor that accepted the turn runs it: dispatch by the turn's own
    /// key, never by a directory-wide queue.
    async fn run_pending_turn(&self, pending: PendingTurn) -> Result<(), SwarmError> {
        self.executor(&pending.logical_id)
            .run_pending_turn(pending)
            .await
    }

    async fn respond_required_action(
        &self,
        id: &LogicalId,
        request_id: &str,
        decision: ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        self.executor(id)
            .respond_required_action(id, request_id, decision, input_id)
            .await
    }

    async fn subscribe(
        &self,
        id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        self.executor(id).subscribe(id, start).await
    }

    /// Pre-subscribe registers the key before its session exists.
    async fn open_stream(&self, id: &LogicalId) -> EventSubscription {
        self.executor(id).open_stream(id).await
    }

    /// A list overlay must stay a read: an unknown key has no live host to
    /// report, and a cold executor would allocate one to answer `None`.
    async fn live_overlay(
        &self,
        id: &LogicalId,
    ) -> Result<Option<crate::service::SessionOverlay>, SwarmError> {
        match self.peek(id) {
            Some(executor) => executor.live_overlay(id).await,
            None => Ok(None),
        }
    }
}

#[cfg(test)]
#[path = "directory_test.rs"]
mod directory_test;
