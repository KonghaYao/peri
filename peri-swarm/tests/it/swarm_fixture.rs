//! Swarm 65 P0 scheduling boundaries.
//!
//! The P0 baselines need to hold one session inside `AcpSwarmService` while a
//! different session proceeds. Production code offers no such seam, so this
//! fixture wraps the in-memory store and blocks a selected read per
//! `(method, logicalId)`. The wrapper is test-only; P2/P4 replace the global
//! locks and the same helpers keep working against the shared scheduler.
//!
//! Nothing here changes production visibility: the tests drive the public
//! [`AcpSwarmService`](peri_swarm::actor::service::AcpSwarmService) and observe
//! store calls through the port it already consumes.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use peri_swarm::domain::{
    EnvironmentRef, InputState, ItemKind, ItemOrder, ItemSource, SessionAgentAttributes,
    SessionState, SessionsWindow, TurnStatus, TurnsWindow,
};
use peri_swarm::store::{
    InputPut, MemorySwarmStore, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
    SwarmTurnUsageRow, TurnClaim, TurnReservation, VaultStore,
};
use peri_swarm::vaults::VaultError;

/// A gate that is never released by the test still cannot park the suite
/// forever. The window is far beyond any baseline assertion, so a red case
/// still fails on its own short timeout.
const GATE_SAFETY: Duration = Duration::from_secs(30);

/// Read side of the store that a P0 scenario may hold.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum GateMethod {
    GetSession,
    HasOpenTurn,
    LastSeq,
    ReserveTurn,
}

/// One releasable block point, shared by the store and the test.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    entered: AtomicBool,
    released: AtomicBool,
    entered_notify: tokio::sync::Notify,
    release_notify: tokio::sync::Notify,
}

impl Gate {
    /// Wait until a store call reached this gate, or `false` on timeout.
    pub(crate) async fn entered(&self, within: Duration) -> bool {
        tokio::time::timeout(within, self.wait_entered())
            .await
            .is_ok()
    }

    /// Let the blocked store call continue. Safe to call more than once.
    pub(crate) fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.release_notify.notify_waiters();
    }

    async fn wait_entered(&self) {
        loop {
            let notified = self.entered_notify.notified();
            tokio::pin!(notified);
            // Register before reading the flag: `notify_waiters` does not store
            // a permit, so a notify between the check and the first poll would
            // otherwise be lost.
            notified.as_mut().enable();
            if self.entered.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    async fn wait_release(&self) {
        loop {
            let notified = self.release_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.released.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    async fn block(&self) {
        self.entered.store(true, Ordering::SeqCst);
        self.entered_notify.notify_waiters();
        if tokio::time::timeout(GATE_SAFETY, self.wait_release())
            .await
            .is_err()
        {
            eprintln!(
                "swarm_fixture: gate was not released within {GATE_SAFETY:?}; continuing so the \
                 run cannot hang"
            );
        }
    }
}

/// `MemorySwarmStore` with per-key blocking on selected reads.
pub(crate) struct GatedStore {
    inner: Arc<MemorySwarmStore>,
    gates: Mutex<HashMap<(GateMethod, String), Arc<Gate>>>,
    fail_input_reads: AtomicUsize,
    fail_item_appends: AtomicUsize,
    fail_turn_reservations: AtomicUsize,
    fail_terminal_writes: AtomicUsize,
    fail_last_seq_after_turn: AtomicUsize,
}

impl GatedStore {
    pub(crate) fn new(inner: Arc<MemorySwarmStore>) -> Self {
        Self {
            inner,
            gates: Mutex::new(HashMap::new()),
            fail_input_reads: AtomicUsize::new(0),
            fail_item_appends: AtomicUsize::new(0),
            fail_turn_reservations: AtomicUsize::new(0),
            fail_terminal_writes: AtomicUsize::new(0),
            fail_last_seq_after_turn: AtomicUsize::new(0),
        }
    }

    /// Fail the next `count` receipt reads before touching the store.
    pub(crate) fn fail_next_input_reads(&self, count: usize) {
        self.fail_input_reads.store(count, Ordering::SeqCst);
    }

    /// Fail the next `count` item appends before touching the store.
    pub(crate) fn fail_next_item_appends(&self, count: usize) {
        self.fail_item_appends.store(count, Ordering::SeqCst);
    }

    /// Fail the next `count` queued-turn reservations.
    pub(crate) fn fail_next_turn_reservations(&self, count: usize) {
        self.fail_turn_reservations.store(count, Ordering::SeqCst);
    }

    /// Fail the next `count` terminal turn writes.
    pub(crate) fn fail_next_terminal_writes(&self, count: usize) {
        self.fail_terminal_writes.store(count, Ordering::SeqCst);
    }

    /// Fail the next `count` seq reads taken while a turn reservation is open.
    ///
    /// The accepted response reads the seq after reserving the turn; this arm
    /// only fires once the queued row exists, so pre-reservation reads keep
    /// working.
    pub(crate) fn fail_next_last_seq_after_turn(&self, count: usize) {
        self.fail_last_seq_after_turn.store(count, Ordering::SeqCst);
    }

    fn take_failure(counter: &AtomicUsize) -> bool {
        let mut current = counter.load(Ordering::SeqCst);
        while current > 0 {
            match counter.compare_exchange(current, current - 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(next) => current = next,
            }
        }
        false
    }

    /// Install (or reuse) a gate for one method and logical id.
    pub(crate) fn gate(&self, method: GateMethod, logical_id: &str) -> Arc<Gate> {
        self.gates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry((method, logical_id.to_owned()))
            .or_default()
            .clone()
    }

    /// The store as the public port; keeps the concrete handle for seeding.
    pub(crate) fn port(self: &Arc<Self>) -> Arc<dyn SwarmStore> {
        Arc::clone(self) as Arc<dyn SwarmStore>
    }

    async fn pass(&self, method: GateMethod, logical_id: &str) {
        let gate = self
            .gates
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(method, logical_id.to_owned()))
            .cloned();
        if let Some(gate) = gate {
            gate.block().await;
        }
    }
}

#[async_trait]
impl SwarmStore for GatedStore {
    fn swarm_vaults(&self) -> Result<&dyn VaultStore, VaultError> {
        self.inner.swarm_vaults()
    }

    fn swarm_agents(&self) -> Result<&dyn peri_swarm::store::AgentStore, StoreError> {
        self.inner.swarm_agents()
    }

    fn swarm_templates(&self) -> Result<&dyn peri_swarm::store::TemplateStore, StoreError> {
        self.inner.swarm_templates()
    }

    fn swarm_automations(&self) -> Result<&dyn peri_swarm::store::AutomationStore, StoreError> {
        self.inner.swarm_automations()
    }

    async fn swarm_upsert_session(&self, row: SwarmSessionRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_session(row).await
    }

    async fn swarm_create_hosted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        require_existing: bool,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_create_hosted_session(row, binding, require_existing)
            .await
    }

    async fn swarm_get_session(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmSessionRow>, StoreError> {
        self.pass(GateMethod::GetSession, logical_id).await;
        self.inner.swarm_get_session(logical_id).await
    }

    async fn swarm_update_session(&self, update: SwarmSessionUpdate) -> Result<(), StoreError> {
        self.inner.swarm_update_session(update).await
    }

    async fn swarm_patch_session(&self, patch: SwarmSessionPatch) -> Result<(), StoreError> {
        self.inner.swarm_patch_session(patch).await
    }

    async fn swarm_list_sessions(
        &self,
        window: &SessionsWindow,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_list_sessions(window).await
    }

    async fn swarm_delete_session(&self, logical_id: &str) -> Result<(), StoreError> {
        self.inner.swarm_delete_session(logical_id).await
    }

    async fn swarm_append_item(&self, row: SwarmItemRow) -> Result<(), StoreError> {
        self.inner.swarm_append_item(row).await
    }

    async fn swarm_append_items(
        &self,
        rows: &[SwarmItemRow],
        progress: Option<SwarmSessionUpdate>,
    ) -> Result<(), StoreError> {
        if Self::take_failure(&self.fail_item_appends) {
            return Err(StoreError::Unavailable(
                "injected item append failure".into(),
            ));
        }
        self.inner.swarm_append_items(rows, progress).await
    }

    async fn swarm_items_after(
        &self,
        logical_id: &str,
        after: u64,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner.swarm_items_after(logical_id, after, limit).await
    }

    async fn swarm_items_before(
        &self,
        logical_id: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner
            .swarm_items_before(logical_id, before, limit)
            .await
    }

    async fn swarm_item_page(
        &self,
        logical_id: &str,
        order: ItemOrder,
        after: Option<u64>,
        limit: u32,
    ) -> Result<SwarmItemPage, StoreError> {
        self.inner
            .swarm_item_page(logical_id, order, after, limit)
            .await
    }

    async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError> {
        self.pass(GateMethod::LastSeq, logical_id).await;
        if self.fail_last_seq_after_turn.load(Ordering::SeqCst) > 0
            && self
                .inner
                .swarm_has_open_turn(logical_id)
                .await
                .unwrap_or(false)
            && Self::take_failure(&self.fail_last_seq_after_turn)
        {
            return Err(StoreError::Unavailable(
                "injected post-reservation last seq read failure".to_owned(),
            ));
        }
        self.inner.swarm_last_seq(logical_id).await
    }

    async fn swarm_get_item(
        &self,
        logical_id: &str,
        item_id: &str,
    ) -> Result<Option<SwarmItemRow>, StoreError> {
        self.inner.swarm_get_item(logical_id, item_id).await
    }

    async fn swarm_put_input(&self, row: SwarmInputRow) -> Result<InputPut, StoreError> {
        self.inner.swarm_put_input(row).await
    }

    async fn swarm_get_input(
        &self,
        logical_id: &str,
        input_id: &str,
    ) -> Result<Option<SwarmInputRow>, StoreError> {
        if Self::take_failure(&self.fail_input_reads) {
            return Err(StoreError::Unavailable(
                "injected input read failure".into(),
            ));
        }
        self.inner.swarm_get_input(logical_id, input_id).await
    }

    async fn swarm_set_input_state(
        &self,
        logical_id: &str,
        input_id: &str,
        state: InputState,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_set_input_state(logical_id, input_id, state)
            .await
    }

    async fn swarm_put_binding(&self, row: SwarmBindingRow) -> Result<(), StoreError> {
        self.inner.swarm_put_binding(row).await
    }

    async fn swarm_get_binding(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SwarmBindingRow>, StoreError> {
        self.inner.swarm_get_binding(logical_env_id).await
    }

    async fn swarm_environment_in_use(&self, logical_env_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_environment_in_use(logical_env_id).await
    }

    async fn swarm_delete_binding_if_unreferenced(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_delete_binding_if_unreferenced(logical_env_id)
            .await
    }

    async fn swarm_list_bindings(
        &self,
        after: Option<&str>,
        order: ItemOrder,
        limit: u32,
    ) -> Result<Vec<SwarmBindingRow>, StoreError> {
        self.inner.swarm_list_bindings(after, order, limit).await
    }

    async fn swarm_upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError> {
        if !row.status.is_open() && Self::take_failure(&self.fail_terminal_writes) {
            return Err(StoreError::Unavailable(
                "injected terminal turn write failure".into(),
            ));
        }
        self.inner.swarm_upsert_turn(row).await
    }

    async fn swarm_reserve_turn(&self, row: SwarmTurnRow) -> Result<TurnReservation, StoreError> {
        if Self::take_failure(&self.fail_turn_reservations) {
            return Err(StoreError::Unavailable(
                "injected turn reservation failure".into(),
            ));
        }
        self.pass(GateMethod::ReserveTurn, &row.logical_id).await;
        self.inner.swarm_reserve_turn(row).await
    }

    async fn swarm_claim_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
        started_at: i64,
    ) -> Result<TurnClaim, StoreError> {
        self.inner
            .swarm_claim_turn(logical_id, turn_id, started_at)
            .await
    }

    async fn swarm_record_turn_usage(
        &self,
        logical_id: &str,
        turn_id: &str,
        created_at: i64,
        started_at: Option<i64>,
        usage: &Value,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_record_turn_usage(logical_id, turn_id, created_at, started_at, usage)
            .await
    }

    async fn swarm_get_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_get_turn(logical_id, turn_id).await
    }

    async fn swarm_latest_failed_turn(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_latest_failed_turn(logical_id).await
    }

    async fn swarm_turn_page(
        &self,
        logical_id: &str,
        window: &TurnsWindow,
    ) -> Result<Vec<SwarmTurnRow>, StoreError> {
        self.inner.swarm_turn_page(logical_id, window).await
    }

    async fn swarm_session_usage_turns(
        &self,
        logical_id: &str,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_session_usage_turns(logical_id, limit)
            .await
    }

    async fn swarm_turn_usage_window(
        &self,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_turn_usage_window(start_at, end_at, limit)
            .await
    }

    async fn swarm_transition_turns(
        &self,
        logical_id: &str,
        turn_id: Option<&str>,
        transition: peri_swarm::store::TurnTransition,
    ) -> Result<u64, StoreError> {
        self.inner
            .swarm_transition_turns(logical_id, turn_id, transition)
            .await
    }

    async fn swarm_close_open_turns(
        &self,
        logical_id: &str,
        status: TurnStatus,
        completed_at: i64,
        error: Option<Value>,
    ) -> Result<u64, StoreError> {
        self.inner
            .swarm_close_open_turns(logical_id, status, completed_at, error)
            .await
    }

    async fn swarm_has_open_turn(&self, logical_id: &str) -> Result<bool, StoreError> {
        self.pass(GateMethod::HasOpenTurn, logical_id).await;
        self.inner.swarm_has_open_turn(logical_id).await
    }

    async fn swarm_unsettled_sessions(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_unsettled_sessions(after, limit).await
    }
}

/// Reserved address for a future in-process listener baseline.
///
/// `free_addr` only picks the port; it deliberately does not keep the listener,
/// so a caller must bind it immediately. Later P0 entry tests use this instead
/// of hard-coded ports.
#[allow(dead_code)]
pub(crate) fn free_addr() -> SocketAddr {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .expect("bind an ephemeral loopback port");
    listener.local_addr().expect("ephemeral loopback address")
}

/// One persisted idle session with a frozen root identity.
pub(crate) struct SessionSeed<'a> {
    pub logical_id: &'a str,
    pub root_session_id: &'a str,
    pub cwd: &'a Path,
    pub model: Option<&'a str>,
}

impl SessionSeed<'_> {
    pub(crate) async fn apply(&self, store: &dyn SwarmStore) -> Result<(), StoreError> {
        store
            .swarm_upsert_session(SwarmSessionRow {
                logical_id: self.logical_id.to_owned(),
                root_session_id: self.root_session_id.to_owned(),
                actor_key: format!("agent/{}", self.logical_id),
                cwd: self.cwd.to_string_lossy().into_owned(),
                state: SessionState::Idle,
                model: self.model.map(str::to_owned),
                instructions: None,
                mcp_tools: Vec::new(),
                agent_id: "root".to_owned(),
                agent: SessionAgentAttributes::default(),
                environment: EnvironmentRef::none(),
                metadata: Default::default(),
                prompt_cache_options: None,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
                // The approval fixture appends seq 1 after the session row.
                last_item_seq: 0,
            })
            .await
    }
}

/// A session with one open turn and one unanswered MCP approval.
///
/// Mirrors the recovery shape exercised by `settle_orphan_approvals`: the row
/// carries the turn identity on the approval payload, and the turn row is
/// `waiting` so `swarm_has_open_turn` is true. P0's approval-recovery baseline
/// starts from this seed.
pub(crate) struct ApprovalSeed<'a> {
    pub logical_id: &'a str,
    pub root_session_id: &'a str,
    pub cwd: &'a Path,
    pub turn_id: &'a str,
    pub request_id: &'a str,
    pub input_id: &'a str,
}

impl<'a> ApprovalSeed<'a> {
    pub(crate) fn new(logical_id: &'a str, root_session_id: &'a str, cwd: &'a Path) -> Self {
        Self {
            logical_id,
            root_session_id,
            cwd,
            turn_id: "turn_seeded",
            request_id: "appr_seeded",
            input_id: "input_seeded",
        }
    }

    pub(crate) async fn apply(&self, store: &dyn SwarmStore) -> Result<(), StoreError> {
        SessionSeed {
            logical_id: self.logical_id,
            root_session_id: self.root_session_id,
            cwd: self.cwd,
            model: None,
        }
        .apply(store)
        .await?;
        store
            .swarm_upsert_turn(SwarmTurnRow {
                logical_id: self.logical_id.to_owned(),
                turn_id: self.turn_id.to_owned(),
                status: TurnStatus::Waiting,
                created_at: 1,
                started_at: Some(1),
                completed_at: None,
                error: None,
                usage: None,
                subagent_id: None,
            })
            .await?;
        store
            .swarm_append_item(SwarmItemRow {
                logical_id: self.logical_id.to_owned(),
                seq: 1,
                item_id: format!("itim_approval_{}", self.request_id),
                kind: ItemKind::Approval,
                source: ItemSource::root(),
                payload: json!({
                    "type": "mcp_approval_request",
                    "state": "pending",
                    "requestId": self.request_id,
                    "turnId": self.turn_id,
                    "turnRequestId": self.input_id,
                    "serverLabel": "server-a",
                    "name": "search",
                    "arguments": {},
                }),
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                truncated: false,
            })
            .await
    }
}
