use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde_json::Value;

use crate::domain::{
    EnvironmentKind, InputState, ItemOrder, SessionsWindow, TurnStatus, TurnsWindow,
};

use super::{
    grouped_item_page, InputPut, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
    SwarmTurnUsageRow, TurnClaim, TurnReservation, MAX_BINDING_PAGE,
};

#[path = "memory_session_agent.rs"]
mod session_agent;
#[path = "memory_v3.rs"]
mod v3;
#[path = "memory_vaults.rs"]
mod vaults;

/// In-memory fake for the S3 ports. Semantics mirror the future remote store:
/// `(logical_id, seq)` is unique, inputs are insert-if-absent, and rows are
/// returned in deterministic order.
#[derive(Debug, Default)]
pub struct MemorySwarmStore {
    state: Mutex<MemoryState>,
    /// Fault injection for unit tests: number of approval settlement appends
    /// that must fail before the row is accepted.
    #[cfg(test)]
    settlement_failures: std::sync::atomic::AtomicUsize,
    /// Test-only: item batches rejected before any write.
    #[cfg(test)]
    append_failures: std::sync::atomic::AtomicUsize,
    /// Test-only: terminal (`!is_open`) turn writes rejected before any write,
    /// modelling a state store that fails right after the model finished (#732).
    #[cfg(test)]
    terminal_write_failures: std::sync::atomic::AtomicUsize,
    /// Test-only: `queued` turn reservations rejected before any write,
    /// modelling the 202's reservation failing while later writes succeed.
    #[cfg(test)]
    turn_reservation_failures: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    binding_write_failure: std::sync::atomic::AtomicBool,
    /// Test-only: the next hosted create persists its rows and then reports an
    /// error, modelling a COMMIT whose result was lost.
    #[cfg(test)]
    binding_write_after_commit: std::sync::atomic::AtomicBool,
    /// Test-only: the next hosted create fails with a deterministic conflict
    /// before writing anything.
    #[cfg(test)]
    binding_write_conflict: std::sync::atomic::AtomicBool,
    /// Test-only: the next hosted create persists this foreign row + binding
    /// (the identity race winner) and reports an error.
    #[cfg(test)]
    foreign_commit: Mutex<Option<(SwarmSessionRow, SwarmBindingRow)>>,
    /// Test-only: `Some(n)` lets the next `n` session reads succeed and then
    /// fails every read until the test ends.
    #[cfg(test)]
    session_read_fault: Mutex<Option<usize>>,
    /// Test-only: session row + binding re-inserted right after the next
    /// session delete, modelling a concurrent same-id replacement create whose
    /// UPSERT lands after the delete transaction committed.
    #[cfg(test)]
    replacement_after_delete: Mutex<Option<(SwarmSessionRow, SwarmBindingRow)>>,
    /// Test-only: fail every `get_agent`, modelling an unavailable registry.
    #[cfg(test)]
    agent_read_failure: std::sync::atomic::AtomicBool,
    /// Test-only: report the Agents port as not assembled.
    #[cfg(test)]
    agents_port_missing: std::sync::atomic::AtomicBool,
}

#[derive(Debug, Default)]
struct MemoryState {
    sessions: BTreeMap<String, SwarmSessionRow>,
    items: BTreeMap<String, BTreeMap<u64, SwarmItemRow>>,
    inputs: HashMap<(String, String), SwarmInputRow>,
    bindings: HashMap<String, SwarmBindingRow>,
    /// `(created_at, turn_id)` is the stable total order used by `turns.list`.
    turns: BTreeMap<String, BTreeMap<(i64, String), SwarmTurnRow>>,
    vaults: vaults::MemoryVaults,
    v3: v3::MemoryV3,
}

fn delete_session_rows(state: &mut MemoryState, logical_id: &str) {
    state.sessions.remove(logical_id);
    state.vaults.remove_mount(logical_id);
    state.items.remove(logical_id);
    state.turns.remove(logical_id);
    state.inputs.retain(|(session, _), _| session != logical_id);
    let MemoryState {
        bindings, sessions, ..
    } = state;
    bindings.retain(|env_id, binding| {
        if binding.logical_id != logical_id {
            return true;
        }
        let survivor = sessions.values().find(|session| {
            session.environment.kind == EnvironmentKind::OpenAiHosted
                && session.environment.id.as_ref() == Some(env_id)
        });
        if let Some(session) = survivor {
            binding.logical_id.clone_from(&session.logical_id);
            true
        } else {
            false
        }
    });
}

fn apply_session_patch(session: &mut SwarmSessionRow, patch: SwarmSessionPatch) {
    if let Some(model) = patch.model {
        session.model = Some(model);
    }
    if let Some(mcp_tools) = patch.mcp_tools {
        session.mcp_tools = mcp_tools;
    }
    if let Some(metadata) = patch.metadata {
        session.metadata = metadata;
    }
    if let Some(prompt_cache_options) = patch.prompt_cache_options {
        session.prompt_cache_options = prompt_cache_options;
    }
    if let Some(last_activity_at) = patch.last_activity_at {
        session.last_activity_at = last_activity_at;
    }
}

impl MemoryState {
    fn environment_in_use(&self, logical_env_id: &str) -> bool {
        self.sessions.values().any(|row| {
            row.environment.kind == EnvironmentKind::OpenAiHosted
                && row.environment.id.as_deref() == Some(logical_env_id)
        })
    }
}

impl MemorySwarmStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Test-only: make the next `count` approval settlement appends fail.
    #[cfg(test)]
    pub(crate) fn fail_next_settlement_appends(&self, count: usize) {
        self.settlement_failures
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only: make the next `count` item batches fail before any write.
    #[cfg(test)]
    pub(crate) fn fail_next_appends(&self, count: usize) {
        self.append_failures
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only: make the next `count` terminal turn writes fail before the row
    /// is touched. Opening writes (queued/in_progress) still succeed, so a test
    /// can fail only the close and then let a later read reconcile it (#732).
    #[cfg(test)]
    pub(crate) fn fail_next_terminal_writes(&self, count: usize) {
        self.terminal_write_failures
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only: make the next `count` `queued` reservations fail before the
    /// row is touched. The input receipt is written first, so the failed receipt
    /// can be replayed and the store keeps serving the next (new-key) input.
    #[cfg(test)]
    pub(crate) fn fail_next_turn_reservations(&self, count: usize) {
        self.turn_reservation_failures
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn fail_next_binding_write(&self) {
        self.binding_write_failure
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only: persist the next hosted create, then return an error, as when
    /// the COMMIT lands but the response is lost.
    #[cfg(test)]
    pub(crate) fn fail_next_binding_write_after_commit(&self) {
        self.binding_write_after_commit
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only: make the next hosted create fail with a deterministic
    /// conflict before any row is written.
    #[cfg(test)]
    pub(crate) fn fail_next_binding_write_with_conflict(&self) {
        self.binding_write_conflict
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only: make the next hosted create persist this other session's row
    /// and binding, then fail — the identity race winner's state.
    #[cfg(test)]
    pub(crate) fn fail_next_binding_write_with_foreign_commit(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
    ) {
        *self
            .foreign_commit
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((row, binding));
    }

    /// Test-only: let the next `skips` session reads succeed, then fail every
    /// read (used to exercise an unreadable post-failure recheck).
    #[cfg(test)]
    pub(crate) fn fail_session_reads_after(&self, skips: usize) {
        *self
            .session_read_fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(skips);
    }

    /// Test-only: re-insert this session row and binding immediately after the
    /// next session delete, modelling a same-id replacement create racing the
    /// deletion.
    #[cfg(test)]
    pub(crate) fn replace_session_after_next_delete(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
    ) {
        *self
            .replacement_after_delete
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((row, binding));
    }

    #[cfg(test)]
    fn check_session_read(&self) -> Result<(), StoreError> {
        let mut fault = self
            .session_read_fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match *fault {
            Some(0) => Err(StoreError::Unavailable(
                "injected session read failure".to_owned(),
            )),
            Some(skips) => {
                *fault = Some(skips - 1);
                Ok(())
            }
            None => Ok(()),
        }
    }

    #[cfg(test)]
    fn check_turn_write(&self, status: TurnStatus) -> Result<(), StoreError> {
        if status == TurnStatus::Queued {
            let remaining = self
                .turn_reservation_failures
                .load(std::sync::atomic::Ordering::SeqCst);
            if remaining > 0 {
                self.turn_reservation_failures
                    .store(remaining - 1, std::sync::atomic::Ordering::SeqCst);
                return Err(StoreError::Unavailable(
                    "injected turn reservation failure".to_owned(),
                ));
            }
            return Ok(());
        }
        if status.is_open() {
            return Ok(());
        }
        let remaining = self
            .terminal_write_failures
            .load(std::sync::atomic::Ordering::SeqCst);
        if remaining > 0 {
            self.terminal_write_failures
                .store(remaining - 1, std::sync::atomic::Ordering::SeqCst);
            return Err(StoreError::Unavailable(
                "injected terminal turn write failure".to_owned(),
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    fn check_binding_write(&self) -> Result<(), StoreError> {
        if self
            .binding_write_failure
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Unavailable(
                "injected binding write failure".into(),
            ));
        }
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, MemoryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl SwarmStore for MemorySwarmStore {
    fn swarm_vaults(&self) -> Result<&dyn super::VaultStore, crate::vaults::VaultError> {
        Ok(self)
    }

    fn swarm_agents(&self) -> Result<&dyn super::AgentStore, StoreError> {
        #[cfg(test)]
        if self
            .agents_port_missing
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Unsupported("agents".to_owned()));
        }
        Ok(self)
    }

    fn swarm_templates(&self) -> Result<&dyn super::TemplateStore, StoreError> {
        Ok(self)
    }

    fn swarm_automations(&self) -> Result<&dyn super::AutomationStore, StoreError> {
        Ok(self)
    }

    async fn swarm_upsert_session(&self, row: SwarmSessionRow) -> Result<(), StoreError> {
        session_agent::validate(&row)?;
        let mut state = self.lock();
        if let Some(existing) = state.sessions.get(&row.logical_id) {
            if existing.cwd != row.cwd
                || existing.root_session_id != row.root_session_id
                || existing.agent_id != row.agent_id
                || existing.agent != row.agent
                || existing.model != row.model
                || existing.instructions != row.instructions
                || existing.mcp_tools != row.mcp_tools
            {
                return Err(StoreError::Conflict(format!(
                    "session {} already exists with a different identity or frozen agent snapshot",
                    row.logical_id
                )));
            }
        }
        state.sessions.insert(row.logical_id.clone(), row);
        Ok(())
    }

    async fn swarm_create_hosted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        require_existing: bool,
    ) -> Result<(), StoreError> {
        session_agent::validate(&row)?;
        #[cfg(test)]
        self.check_binding_write()?;
        #[cfg(test)]
        if self
            .binding_write_conflict
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Conflict(
                "injected concurrent identity conflict".to_owned(),
            ));
        }
        #[cfg(test)]
        if let Some((row, binding)) = self
            .foreign_commit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let mut state = self.lock();
            state.sessions.insert(row.logical_id.clone(), row);
            state
                .bindings
                .insert(binding.logical_env_id.clone(), binding);
            return Err(StoreError::Unavailable(
                "injected foreign commit failure".to_owned(),
            ));
        }
        let mut state = self.lock();
        if state.sessions.contains_key(&row.logical_id)
            || state
                .sessions
                .values()
                .any(|s| s.root_session_id == row.root_session_id)
        {
            return Err(StoreError::Conflict(
                "hosted session identity already exists".to_owned(),
            ));
        }
        let mut binding = binding;
        if require_existing {
            let prior = state
                .bindings
                .get(&binding.logical_env_id)
                .filter(|prior| {
                    prior.sandbox_id == binding.sandbox_id
                        && prior.workspace_path == binding.workspace_path
                })
                .ok_or_else(|| StoreError::NotFound(binding.logical_env_id.clone()))?;
            binding = SwarmBindingRow {
                logical_id: binding.logical_id,
                last_used_at: binding.last_used_at,
                last_run_id: binding.last_run_id.or_else(|| prior.last_run_id.clone()),
                ..prior.clone()
            };
        }
        state.sessions.insert(row.logical_id.clone(), row);
        state
            .bindings
            .insert(binding.logical_env_id.clone(), binding);
        #[cfg(test)]
        if self
            .binding_write_after_commit
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Unavailable(
                "injected failure after the hosted session commit".to_owned(),
            ));
        }
        Ok(())
    }

    async fn swarm_get_session(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmSessionRow>, StoreError> {
        #[cfg(test)]
        self.check_session_read()?;
        Ok(self.lock().sessions.get(logical_id).cloned())
    }

    async fn swarm_update_session(&self, update: SwarmSessionUpdate) -> Result<(), StoreError> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(&update.logical_id)
            .ok_or_else(|| StoreError::NotFound(format!("session {}", update.logical_id)))?;
        if !matches!(
            session.state,
            crate::domain::SessionState::VaultStopUnconfirmed
                | crate::domain::SessionState::VaultMutating
                | crate::domain::SessionState::VaultOpening
        ) {
            session.state = update.state;
        }
        session.last_item_seq = update.last_item_seq;
        session.last_activity_at = update.last_activity_at;
        Ok(())
    }

    async fn swarm_patch_session(&self, patch: SwarmSessionPatch) -> Result<(), StoreError> {
        let mut state = self.lock();
        let session = state
            .sessions
            .get_mut(&patch.logical_id)
            .ok_or_else(|| StoreError::NotFound(format!("session {}", patch.logical_id)))?;
        apply_session_patch(session, patch);
        Ok(())
    }

    async fn swarm_list_sessions(
        &self,
        window: &SessionsWindow,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        let state = self.lock();
        // An exact snapshot-identity filter: `root` matches inline/legacy rows,
        // an omitted filter matches everything, and a filter with no snapshot
        // (including `agent_id=`) simply selects nothing. The registry is not
        // consulted, so a deleted agent's sessions stay listable.
        let matches = |row: &SwarmSessionRow| {
            window
                .agent_id
                .as_ref()
                .is_none_or(|agent_id| row.agent_id == *agent_id)
                && window
                    .metadata
                    .iter()
                    .all(|(key, value)| row.metadata.get(key) == Some(value))
        };
        let probe = window.limit.saturating_add(1) as usize;
        let rows: Vec<SwarmSessionRow> = match window.order {
            ItemOrder::Asc => state
                .sessions
                .values()
                .filter(|row| {
                    window
                        .after
                        .as_ref()
                        .is_none_or(|after| row.logical_id > *after)
                })
                .filter(|row| matches(row))
                .take(probe)
                .cloned()
                .collect(),
            ItemOrder::Desc => state
                .sessions
                .values()
                .rev()
                .filter(|row| {
                    window
                        .after
                        .as_ref()
                        .is_none_or(|after| row.logical_id < *after)
                })
                .filter(|row| matches(row))
                .take(probe)
                .cloned()
                .collect(),
        };
        Ok(rows)
    }

    async fn swarm_unsettled_sessions(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        let state = self.lock();
        let open = |logical_id: &str| {
            state
                .turns
                .get(logical_id)
                .is_some_and(|turns| turns.values().any(|row| row.status.is_open()))
        };
        Ok(state
            .sessions
            .values()
            .filter(|row| after.is_none_or(|after| row.logical_id.as_str() > after))
            .filter(|row| {
                row.state == crate::domain::SessionState::Running || open(&row.logical_id)
            })
            .take(limit.clamp(1, 500) as usize)
            .cloned()
            .collect())
    }

    async fn swarm_delete_session(&self, logical_id: &str) -> Result<(), StoreError> {
        #[cfg(test)]
        let replacement = self
            .replacement_after_delete
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut state = self.lock();
        delete_session_rows(&mut state, logical_id);
        #[cfg(test)]
        if let Some((row, binding)) = replacement {
            state.sessions.insert(row.logical_id.clone(), row);
            state
                .bindings
                .insert(binding.logical_env_id.clone(), binding);
        }
        Ok(())
    }

    async fn swarm_append_item(&self, row: SwarmItemRow) -> Result<(), StoreError> {
        #[cfg(test)]
        if row.payload.get("state").and_then(Value::as_str) == Some("settled") {
            let remaining = self
                .settlement_failures
                .load(std::sync::atomic::Ordering::SeqCst);
            if remaining > 0 {
                self.settlement_failures
                    .store(remaining - 1, std::sync::atomic::Ordering::SeqCst);
                return Err(StoreError::Unavailable(
                    "injected approval settlement append failure".to_owned(),
                ));
            }
        }
        let mut state = self.lock();
        let items = state.items.entry(row.logical_id.clone()).or_default();
        if items.contains_key(&row.seq) {
            return Err(StoreError::Conflict(format!(
                "seq {} already exists for {}",
                row.seq, row.logical_id
            )));
        }
        items.insert(row.seq, row);
        Ok(())
    }

    async fn swarm_append_items(
        &self,
        rows: &[SwarmItemRow],
        progress: Option<SwarmSessionUpdate>,
    ) -> Result<(), StoreError> {
        // Test-only fault injection: one batch counts as one append, and it
        // rejects before any row is written.
        #[cfg(test)]
        if self
            .append_failures
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            let remaining = self
                .append_failures
                .load(std::sync::atomic::Ordering::SeqCst);
            self.append_failures
                .store(remaining - 1, std::sync::atomic::Ordering::SeqCst);
            return Err(StoreError::Unavailable(
                "injected append failure".to_owned(),
            ));
        }
        // Test-only fault injection: a settlement row rejects the batch before
        // any row is written.
        #[cfg(test)]
        if self
            .settlement_failures
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
            && rows
                .iter()
                .any(|row| row.payload.get("state").and_then(Value::as_str) == Some("settled"))
        {
            let remaining = self
                .settlement_failures
                .load(std::sync::atomic::Ordering::SeqCst);
            self.settlement_failures
                .store(remaining - 1, std::sync::atomic::Ordering::SeqCst);
            return Err(StoreError::Unavailable(
                "injected approval settlement append failure".to_owned(),
            ));
        }
        // One lock scope for validation and mutation: the caller retries a
        // conflict with a reloaded `MAX(seq)`, which is only sound if a
        // rejected run left no row behind, and a missing progress session must
        // not commit the rows either.
        let mut state = self.lock();
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            if !seen.insert((row.logical_id.clone(), row.seq)) {
                return Err(StoreError::Conflict(format!(
                    "seq {} is duplicated inside the run for {}",
                    row.seq, row.logical_id
                )));
            }
            if state
                .items
                .get(&row.logical_id)
                .is_some_and(|items| items.contains_key(&row.seq))
            {
                return Err(StoreError::Conflict(format!(
                    "seq {} already exists for {}",
                    row.seq, row.logical_id
                )));
            }
        }
        if let Some(update) = progress.as_ref() {
            if !state.sessions.contains_key(&update.logical_id) {
                return Err(StoreError::NotFound(format!(
                    "session {}",
                    update.logical_id
                )));
            }
        }
        for row in rows {
            state
                .items
                .entry(row.logical_id.clone())
                .or_default()
                .insert(row.seq, row.clone());
        }
        if let Some(update) = progress {
            let session = state
                .sessions
                .get_mut(&update.logical_id)
                .ok_or_else(|| StoreError::NotFound(format!("session {}", update.logical_id)))?;
            if !matches!(
                session.state,
                crate::domain::SessionState::VaultStopUnconfirmed
                    | crate::domain::SessionState::VaultMutating
                    | crate::domain::SessionState::VaultOpening
            ) {
                session.state = update.state;
            }
            session.last_item_seq = update.last_item_seq;
            session.last_activity_at = update.last_activity_at;
        }
        Ok(())
    }

    async fn swarm_items_after(
        &self,
        logical_id: &str,
        after: u64,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        let state = self.lock();
        let Some(items) = state.items.get(logical_id) else {
            return Ok(Vec::new());
        };
        Ok(items
            .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
            .take(limit as usize)
            .map(|(_, row)| row.clone())
            .collect())
    }

    async fn swarm_items_before(
        &self,
        logical_id: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        let state = self.lock();
        let Some(items) = state.items.get(logical_id) else {
            return Ok(Vec::new());
        };
        let upper = before.unwrap_or(u64::MAX);
        Ok(items
            .range(..upper)
            .rev()
            .take(limit as usize)
            .map(|(_, row)| row.clone())
            .collect())
    }

    async fn swarm_item_page(
        &self,
        logical_id: &str,
        order: ItemOrder,
        after: Option<u64>,
        limit: u32,
    ) -> Result<SwarmItemPage, StoreError> {
        let state = self.lock();
        let Some(rows) = state.items.get(logical_id) else {
            return Ok(grouped_item_page(Vec::new(), order, limit));
        };
        // Item membership is decided by each item's greatest `seq`, so a cursor
        // resolved from an item id advances past the whole item.
        let mut maxima: BTreeMap<&str, u64> = BTreeMap::new();
        for row in rows.values() {
            let entry = maxima.entry(row.item_id.as_str()).or_insert(row.seq);
            *entry = (*entry).max(row.seq);
        }
        let mut selected: Vec<(&str, u64)> = maxima
            .into_iter()
            .filter(|(_, max_seq)| match (order, after) {
                (ItemOrder::Asc, Some(after)) => *max_seq > after,
                (ItemOrder::Desc, Some(after)) => *max_seq < after,
                (_, None) => true,
            })
            .collect();
        selected.sort_by_key(|(_, max_seq)| *max_seq);
        if order == ItemOrder::Desc {
            selected.reverse();
        }
        selected.truncate(limit.saturating_add(1) as usize);
        let keep: BTreeSet<&str> = selected.into_iter().map(|(item_id, _)| item_id).collect();
        let page_rows: Vec<SwarmItemRow> = rows
            .values()
            .filter(|row| keep.contains(row.item_id.as_str()))
            .cloned()
            .collect();
        Ok(grouped_item_page(page_rows, order, limit))
    }

    async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError> {
        let state = self.lock();
        Ok(state
            .items
            .get(logical_id)
            .and_then(BTreeMap::last_key_value)
            .map_or(0, |(seq, _)| *seq))
    }

    async fn swarm_get_item(
        &self,
        logical_id: &str,
        item_id: &str,
    ) -> Result<Option<SwarmItemRow>, StoreError> {
        Ok(self.lock().items.get(logical_id).and_then(|items| {
            items
                .values()
                .rev()
                .find(|row| row.item_id == item_id)
                .cloned()
        }))
    }

    async fn swarm_put_input(&self, row: SwarmInputRow) -> Result<InputPut, StoreError> {
        let mut state = self.lock();
        let key = (row.logical_id.clone(), row.input_id.clone());
        if let Some(existing) = state.inputs.get(&key) {
            return Ok(InputPut::Existing(existing.clone()));
        }
        state.inputs.insert(key, row);
        Ok(InputPut::Inserted)
    }

    async fn swarm_get_input(
        &self,
        logical_id: &str,
        input_id: &str,
    ) -> Result<Option<SwarmInputRow>, StoreError> {
        Ok(self
            .lock()
            .inputs
            .get(&(logical_id.to_owned(), input_id.to_owned()))
            .cloned())
    }

    async fn swarm_set_input_state(
        &self,
        logical_id: &str,
        input_id: &str,
        state: InputState,
    ) -> Result<bool, StoreError> {
        let mut store = self.lock();
        match store
            .inputs
            .get_mut(&(logical_id.to_owned(), input_id.to_owned()))
        {
            Some(row) => {
                row.state = state;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn swarm_put_binding(&self, row: SwarmBindingRow) -> Result<(), StoreError> {
        #[cfg(test)]
        self.check_binding_write()?;
        let mut state = self.lock();
        state.bindings.insert(row.logical_env_id.clone(), row);
        Ok(())
    }

    async fn swarm_get_binding(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SwarmBindingRow>, StoreError> {
        Ok(self.lock().bindings.get(logical_env_id).cloned())
    }

    async fn swarm_environment_in_use(&self, logical_env_id: &str) -> Result<bool, StoreError> {
        Ok(self.lock().environment_in_use(logical_env_id))
    }

    async fn swarm_delete_binding_if_unreferenced(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError> {
        let mut state = self.lock();
        if state.environment_in_use(logical_env_id) {
            return Ok(false);
        }
        Ok(state.bindings.remove(logical_env_id).is_some())
    }

    async fn swarm_list_bindings(
        &self,
        after: Option<&str>,
        order: ItemOrder,
        limit: u32,
    ) -> Result<Vec<SwarmBindingRow>, StoreError> {
        let limit = limit.clamp(1, MAX_BINDING_PAGE) as usize;
        let state = self.lock();
        let mut ids: Vec<&String> = state.bindings.keys().collect();
        ids.sort_unstable();
        if order == ItemOrder::Desc {
            ids.reverse();
        }
        // An empty cursor means "no cursor", matching the PostgreSQL store;
        // otherwise `?after=` would page past every id in descending order.
        if let Some(cursor) = after.filter(|cursor| !cursor.is_empty()) {
            ids.retain(|id| match order {
                ItemOrder::Asc => id.as_str() > cursor,
                ItemOrder::Desc => id.as_str() < cursor,
            });
        }
        ids.truncate(limit.saturating_add(1));
        Ok(ids
            .into_iter()
            .filter_map(|id| state.bindings.get(id).cloned())
            .collect())
    }

    async fn swarm_reserve_turn(&self, row: SwarmTurnRow) -> Result<TurnReservation, StoreError> {
        #[cfg(test)]
        self.check_turn_write(row.status)?;
        let mut state = self.lock();
        let turns = state.turns.entry(row.logical_id.clone()).or_default();
        if let Some(((_, _), existing)) = turns
            .iter()
            .find(|((_, turn_id), _)| turn_id == &row.turn_id)
        {
            return Ok(TurnReservation::Existing(existing.status));
        }
        turns.insert((row.created_at, row.turn_id.clone()), row);
        Ok(TurnReservation::Inserted)
    }

    async fn swarm_claim_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
        started_at: i64,
    ) -> Result<TurnClaim, StoreError> {
        let mut state = self.lock();
        let Some(turns) = state.turns.get_mut(logical_id) else {
            return Ok(TurnClaim::Missing);
        };
        let Some(((_, _), row)) = turns.iter_mut().find(|((_, stored), _)| stored == turn_id)
        else {
            return Ok(TurnClaim::Missing);
        };
        match row.status {
            TurnStatus::Queued => {
                row.status = TurnStatus::InProgress;
                row.started_at = Some(started_at);
                Ok(TurnClaim::Claimed)
            }
            TurnStatus::InProgress | TurnStatus::Waiting => Ok(TurnClaim::AlreadyRunning),
            status => Ok(TurnClaim::Finished(status)),
        }
    }

    async fn swarm_upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError> {
        #[cfg(test)]
        self.check_turn_write(row.status)?;
        let mut state = self.lock();
        let turns = state.turns.entry(row.logical_id.clone()).or_default();
        // Keep the opening `created_at`: a terminal write carries the same
        // value, but the store must not re-key the row if a caller omits it.
        let existing = turns
            .iter()
            .find(|((_, turn_id), _)| turn_id == &row.turn_id)
            .map(|((created_at, _), existing)| (*created_at, existing.usage.clone()));
        let (created_at, stored_usage) = match existing {
            Some((created_at, usage)) => (created_at, usage),
            None => (row.created_at, None),
        };
        turns.retain(|(_, turn_id), _| turn_id != &row.turn_id);
        let mut row = row;
        row.created_at = created_at;
        // Same rule as the PostgreSQL `COALESCE`: an absent usage keeps the
        // stored value instead of erasing an earlier observation.
        if row.usage.is_none() {
            row.usage = stored_usage;
        }
        turns.insert((created_at, row.turn_id.clone()), row);
        Ok(())
    }

    async fn swarm_record_turn_usage(
        &self,
        logical_id: &str,
        turn_id: &str,
        created_at: i64,
        started_at: Option<i64>,
        usage: &Value,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        let turns = state.turns.entry(logical_id.to_owned()).or_default();
        if let Some(((_, _), row)) = turns.iter_mut().find(|((_, stored), _)| stored == turn_id) {
            // Same rule as the PostgreSQL statement: a late observation
            // refreshes only the running total of an open turn; a terminal row
            // keeps its status, times and final usage.
            if row.status.is_open() {
                row.usage = Some(usage.clone());
            }
            return Ok(());
        }
        turns.insert(
            (created_at, turn_id.to_owned()),
            SwarmTurnRow {
                logical_id: logical_id.to_owned(),
                turn_id: turn_id.to_owned(),
                status: TurnStatus::InProgress,
                created_at,
                started_at,
                completed_at: None,
                error: None,
                usage: Some(usage.clone()),
                subagent_id: None,
            },
        );
        Ok(())
    }

    async fn swarm_get_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        Ok(self
            .lock()
            .turns
            .get(logical_id)
            .and_then(|turns| turns.values().find(|row| row.turn_id == turn_id).cloned()))
    }

    async fn swarm_latest_failed_turn(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        Ok(self.lock().turns.get(logical_id).and_then(|turns| {
            turns
                .values()
                .rev()
                .find(|row| row.status == TurnStatus::Failed)
                .cloned()
        }))
    }

    async fn swarm_turn_page(
        &self,
        logical_id: &str,
        window: &TurnsWindow,
    ) -> Result<Vec<SwarmTurnRow>, StoreError> {
        let state = self.lock();
        let Some(turns) = state.turns.get(logical_id) else {
            return Ok(Vec::new());
        };
        let after_key = window.after.as_ref().and_then(|after| {
            turns
                .iter()
                .find(|((_, turn_id), _)| turn_id == after)
                .map(|(key, _)| key.clone())
        });
        let probe = window.limit.saturating_add(1) as usize;
        let rows: Vec<SwarmTurnRow> = match (window.order, after_key) {
            (ItemOrder::Asc, Some(after)) => turns
                .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
                .take(probe)
                .map(|(_, row)| row.clone())
                .collect(),
            (ItemOrder::Asc, None) => turns.values().take(probe).cloned().collect(),
            (ItemOrder::Desc, Some(after)) => turns
                .range(..after)
                .rev()
                .take(probe)
                .map(|(_, row)| row.clone())
                .collect(),
            (ItemOrder::Desc, None) => turns.values().rev().take(probe).cloned().collect(),
        };
        Ok(rows)
    }

    async fn swarm_close_open_turns(
        &self,
        logical_id: &str,
        status: TurnStatus,
        completed_at: i64,
        error: Option<Value>,
    ) -> Result<u64, StoreError> {
        let mut state = self.lock();
        let Some(turns) = state.turns.get_mut(logical_id) else {
            return Ok(0);
        };
        let mut updated = 0u64;
        for row in turns.values_mut() {
            if row.status.is_open() {
                row.status = status;
                row.completed_at = Some(completed_at);
                row.error = error.clone();
                updated += 1;
            }
        }
        Ok(updated)
    }

    async fn swarm_turn_usage_window(
        &self,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        let state = self.lock();
        let mut rows = Vec::new();
        for (logical_id, turns) in &state.turns {
            let Some(session) = state.sessions.get(logical_id) else {
                // A turn whose session is gone is not reportable.
                continue;
            };
            for ((created_at, _), row) in turns {
                if *created_at < start_at || *created_at > end_at {
                    continue;
                }
                rows.push(usage_row(row, session));
            }
        }
        rows.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| right.turn_id.cmp(&left.turn_id))
        });
        rows.truncate(limit as usize);
        Ok(rows)
    }

    async fn swarm_session_usage_turns(
        &self,
        logical_id: &str,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        let state = self.lock();
        let Some(session) = state.sessions.get(logical_id) else {
            return Ok(Vec::new());
        };
        let mut rows: Vec<SwarmTurnUsageRow> = state
            .turns
            .get(logical_id)
            .map(|turns| turns.values().map(|row| usage_row(row, session)).collect())
            .unwrap_or_default();
        rows.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| right.turn_id.cmp(&left.turn_id))
        });
        rows.truncate(limit as usize);
        Ok(rows)
    }

    async fn swarm_has_open_turn(&self, logical_id: &str) -> Result<bool, StoreError> {
        let state = self.lock();
        Ok(state
            .turns
            .get(logical_id)
            .is_some_and(|turns| turns.values().any(|row| row.status.is_open())))
    }
}

/// Project one stored turn into the usage-aggregate shape, mirroring the
/// PostgreSQL session join.
fn usage_row(row: &SwarmTurnRow, session: &SwarmSessionRow) -> SwarmTurnUsageRow {
    SwarmTurnUsageRow {
        logical_id: row.logical_id.clone(),
        turn_id: row.turn_id.clone(),
        created_at: row.created_at,
        usage: row.usage.clone(),
        model: session.model.clone(),
        last_active_at: session.last_activity_at.clone(),
    }
}

#[cfg(test)]
#[path = "memory_test.rs"]
mod tests;
