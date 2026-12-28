//! Persistence port for Swarm-owned facts (`design §4.3`–§4.5).
//!
//! Swarm facts live in their **own** PostgreSQL database (`design §4.1`): after
//! [`SwarmStateStore`] was added in S6c1a, bootstrap opens
//! `PERI_SWARM_STATE_STORE` directly, owns its DDL and records
//! `swarm_meta.version`. The Peri session schema never carries `swarm_*`
//! objects.
//!
//! S3 shipped the trait plus an in-memory fake; S6c1b removed the S6b adapter
//! that had mapped these rows onto a `peri-resources` port on the shared
//! session connection. There is one production implementation now.

mod agents;
mod artifacts;
mod automations;
mod catalog;
pub use catalog::AgentStoreCatalog;
mod memory;
mod postgres;
mod templates;
mod vaults;

pub use agents::AgentStore;
pub use artifacts::ArtifactStore;
pub use automations::{AutomationStore, DeliveryBinding};
pub use templates::TemplateStore;
pub use vaults::VaultStore;

use async_trait::async_trait;
pub use memory::MemorySwarmStore;
pub(crate) use postgres::process_lock;
pub use postgres::{
    PoolStats, SwarmStateError, SwarmStateStore, SwarmStateStoreConfig, VaultRekeyError,
    VaultRekeyOutcome, SWARM_STATE_SCHEMA_VERSION,
};
use serde_json::Value;

use crate::domain::{
    EnvironmentRef, InputState, ItemKind, ItemOrder, ItemSource, ItemView, McpToolSpec,
    OfficialTurn, PromptCacheOptions, SessionAgentAttributes, SessionAgentResource, SessionState,
    SessionsWindow, SwarmError, TurnStatus, TurnsWindow,
};

/// Upper bound of one `swarm_list_bindings` page.
///
/// Every listed environment needs one bridge observation, so the page is
/// bounded independently of the caller's request.
pub const MAX_BINDING_PAGE: u32 = 100;

/// Failure classes of the store port. `Unavailable` and `Conflict` are reported,
/// never retried silently.
#[derive(Clone, Debug, thiserror::Error)]
pub enum StoreError {
    #[error("swarm store unavailable: {0}")]
    Unavailable(String),
    #[error("swarm store conflict: {0}")]
    Conflict(String),
    /// A delete was refused because another row still references the target
    /// (`ON DELETE RESTRICT`). The referencing relation and count let the API
    /// point at the blocker instead of only naming the class.
    #[error("swarm row is referenced by {count} {resource} row(s)")]
    InUse {
        resource: &'static str,
        first_id: Option<String>,
        count: u64,
    },
    #[error("swarm store operation unsupported: {0}")]
    Unsupported(String),
    #[error("swarm row not found: {0}")]
    NotFound(String),
}

fn turn_regression() -> StoreError {
    StoreError::Conflict("a late turn write cannot reopen or requeue an existing turn".to_owned())
}

fn require_terminal_status(status: TurnStatus) -> Result<(), StoreError> {
    if status.is_open() {
        return Err(StoreError::Conflict(
            "turn closure requires a terminal status".to_owned(),
        ));
    }
    Ok(())
}

/// Log once and return a transport-neutral upstream failure.
#[must_use]
pub fn store_failure(operation: &'static str, error: StoreError) -> SwarmError {
    tracing::warn!(operation, error = %error, "swarm store operation failed");
    SwarmError::upstream_unavailable(operation)
}

/// Outcome of `swarm_put_input` (`INSERT ... ON CONFLICT DO NOTHING` semantics).
#[derive(Clone, Debug, PartialEq)]
pub enum InputPut {
    Inserted,
    Existing(SwarmInputRow),
}

/// Outcome of `swarm_reserve_turn` (`INSERT ... ON CONFLICT DO NOTHING`).
///
/// The reservation is the durable registration of an accepted turn. Only the
/// first writer inserts it; a replay observes the row the first acceptance
/// wrote and must never hand the turn off a second time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TurnReservation {
    Inserted,
    Existing(TurnStatus),
}

/// Outcome of the `queued → in_progress` compare-and-set.
///
/// Exactly one runner may observe [`TurnClaim::Claimed`]. Anything else means
/// this runner lost the race or the turn already reached a terminal, so it must
/// exit without prompting or writing another terminal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TurnClaim {
    Claimed,
    AlreadyRunning,
    Finished(TurnStatus),
    Missing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwarmSessionRow {
    pub logical_id: String,
    pub root_session_id: String,
    pub actor_key: String,
    pub cwd: String,
    pub state: SessionState,
    pub model: Option<String>,
    /// Inline instructions are a Swarm-owned fact (`plan §4`). S6 decides the
    /// column encoding; this port must not drop them.
    pub instructions: Option<String>,
    /// Caller-declared MCP tools, persisted as canonical JSON in
    /// `swarm_sessions.mcp_json` (S8a1). No declaration is an empty list; old
    /// rows with `NULL` read back the same way.
    pub mcp_tools: Vec<McpToolSpec>,
    /// Saved-agent identity frozen at creation; `root` when the session has no
    /// saved-agent reference. Existing rows are backfilled to `root`.
    pub agent_id: String,
    /// Resolved agent configuration attributes frozen at creation
    /// (`swarm_sessions.agent_json`). `model`/`instructions`/`mcp_tools` stay in
    /// their dedicated columns and are part of the same snapshot.
    pub agent: SessionAgentAttributes,
    pub environment: EnvironmentRef,
    /// Caller metadata (`metadata_json`). `NULL`/absent reads as an empty map.
    pub metadata: std::collections::BTreeMap<String, String>,
    /// Session-default prompt cache lifetime (`prompt_cache_options_json`).
    pub prompt_cache_options: Option<PromptCacheOptions>,
    pub created_at: String,
    pub last_activity_at: String,
    pub last_item_seq: u64,
}

impl SwarmSessionRow {
    /// Official `AgentSession.agent` derived from this row alone.
    ///
    /// No registry lookup: a deleted or renamed saved Agent cannot change the
    /// projection, and an old row backfilled to `root` projects the same shape
    /// as a newly created root session.
    #[must_use]
    pub fn agent_resource(&self) -> SessionAgentResource {
        SessionAgentResource::from_snapshot(
            &self.agent_id,
            &self.agent,
            self.model.clone(),
            &self.mcp_tools,
            self.instructions.clone(),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwarmSessionUpdate {
    pub logical_id: String,
    pub state: SessionState,
    pub last_item_seq: u64,
    pub last_activity_at: String,
}

/// One `sessions.update` write (`POST /sessions/{id}`), all fields optional.
///
/// `None` keeps the stored value. `Some(empty)` replaces metadata with an empty
/// map (the official "clear" spelling); `Some(None)` clears the prompt cache
/// option. `model` and `mcp_tools` are replaced when present.
#[derive(Clone, Debug, PartialEq)]
pub struct SwarmSessionPatch {
    pub logical_id: String,
    pub model: Option<String>,
    pub mcp_tools: Option<Vec<McpToolSpec>>,
    pub metadata: Option<std::collections::BTreeMap<String, String>>,
    pub prompt_cache_options: Option<Option<PromptCacheOptions>>,
    pub last_activity_at: Option<String>,
}

/// One persisted turn (`swarm_turns`).
///
/// Ordering is `(created_at, turn_id)`: `created_at` is the Unix second when
/// the turn opened, and `turn_id` is the unique tie-break when two turns share
/// a second. Timestamps are Unix seconds, matching the official `Turn` shape.
#[derive(Clone, Debug, PartialEq)]
pub struct SwarmTurnRow {
    pub logical_id: String,
    pub turn_id: String,
    pub status: TurnStatus,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub error: Option<Value>,
    pub usage: Option<Value>,
    pub subagent_id: Option<String>,
}

impl SwarmTurnRow {
    /// Public projection. `agent_id` is the gateway's single root convention;
    /// `subagent_id`/`usage` stay whatever the caller persisted (usage is the
    /// gateway's cumulative turn usage when the host reported any).
    #[must_use]
    pub fn to_official(&self) -> OfficialTurn {
        OfficialTurn {
            id: self.turn_id.clone(),
            object: "agent.session.turn".to_owned(),
            agent_id: "root".to_owned(),
            session_id: self.logical_id.clone(),
            status: self.status.as_str().to_owned(),
            created_at: self.created_at,
            started_at: self.started_at,
            completed_at: self.completed_at,
            subagent_id: self.subagent_id.clone(),
            error: self.error.clone(),
            usage: self.usage.clone(),
        }
    }
}

/// One turn row carrying the persisted usage fact and its session's model.
///
/// Usage aggregates read turn rows through this projection instead of asking
/// SQL to parse the TEXT `usage_json`: the gateway owns that shape, so one Rust
/// decoder serves both stores.
#[derive(Clone, Debug, PartialEq)]
pub struct SwarmTurnUsageRow {
    pub logical_id: String,
    pub turn_id: String,
    /// Unix seconds when the turn opened.
    pub created_at: i64,
    pub usage: Option<Value>,
    /// `swarm_sessions.model`; an observed usage model wins over this value.
    pub model: Option<String>,
    /// `swarm_sessions.last_activity_at` (RFC3339).
    pub last_active_at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwarmItemRow {
    pub logical_id: String,
    pub seq: u64,
    pub item_id: String,
    pub kind: ItemKind,
    pub source: ItemSource,
    pub payload: Value,
    pub created_at: String,
    pub truncated: bool,
}

impl SwarmItemRow {
    #[must_use]
    pub fn to_view(&self) -> ItemView {
        ItemView {
            id: self.item_id.clone(),
            seq: self.seq,
            item_id: self.item_id.clone(),
            kind: self.kind,
            source: self.source.clone(),
            payload: self.payload.clone(),
            created_at: self.created_at.clone(),
            truncated: self.truncated,
        }
    }
}

/// Group raw rows into an item page.
///
/// `rows` must contain every row of the candidate items (at most `limit + 1`
/// items, in either order). The helper keeps items in page order until either
/// the item cap (`limit`) or the aggregate **row budget** (`limit` rows) is
/// reached, derives `data` from each kept item's greatest `seq`, and returns the
/// raw rows of exactly those items. Both stores call it, so memory and
/// PostgreSQL pages cannot disagree on the boundary rule.
///
/// A page's own item rows are what `/items` returns, so a page of `limit` long
/// historical messages would otherwise serialize thousands of rows twice
/// (`items` and `data`). New data writes one row per item, so `items` and
/// `data` normally agree and the budget only matters for history. The row
/// budget stops adding a *next* item once the page already holds `limit` rows.
/// The first item is always kept, even when it alone exceeds the budget:
/// dropping it would lose its final frame, and `items.list` is an item-oriented
/// read (live delta frames belong on SSE).
#[must_use]
pub(crate) fn grouped_item_page(
    rows: Vec<SwarmItemRow>,
    order: ItemOrder,
    limit: u32,
) -> SwarmItemPage {
    // `limit` is both the item cap and the aggregate row budget (`design §4.2.2`).
    let item_cap = limit as usize;
    let row_budget = limit as usize;
    let mut rows_per_item: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    let mut last_rows: std::collections::BTreeMap<String, SwarmItemRow> =
        std::collections::BTreeMap::new();
    for row in &rows {
        *rows_per_item.entry(row.item_id.as_str()).or_default() += 1;
        match last_rows.get(&row.item_id) {
            Some(existing) if existing.seq >= row.seq => {}
            _ => {
                last_rows.insert(row.item_id.clone(), row.clone());
            }
        }
    }
    let mut candidates: Vec<SwarmItemRow> = last_rows.into_values().collect();
    candidates.sort_by_key(|row| row.seq);
    if order == ItemOrder::Desc {
        candidates.reverse();
    }
    let candidates_len = candidates.len();

    let mut items: Vec<SwarmItemRow> = Vec::new();
    let mut rows_in_page = 0usize;
    for item in candidates {
        if items.len() == item_cap {
            break;
        }
        if !items.is_empty() && rows_in_page >= row_budget {
            break;
        }
        rows_in_page += rows_per_item
            .get(item.item_id.as_str())
            .copied()
            .unwrap_or(0);
        items.push(item);
    }
    // More items exist beyond this page (the stores fetch `limit + 1` items, so
    // a kept set shorter than the candidate set always leaves an item behind).
    let has_more = candidates_len > items.len();
    // `nextCursor` only exists when a next page does (existing clients read it
    // as "there is more") and names the last item's greatest seq.
    let next_cursor = if has_more {
        items.last().map(|row| row.seq)
    } else {
        None
    };
    let keep: std::collections::BTreeSet<&str> =
        items.iter().map(|row| row.item_id.as_str()).collect();
    let mut rows: Vec<SwarmItemRow> = rows
        .into_iter()
        .filter(|row| keep.contains(row.item_id.as_str()))
        .collect();
    rows.sort_by_key(|row| row.seq);
    if order == ItemOrder::Desc {
        rows.reverse();
    }
    SwarmItemPage {
        rows,
        items,
        has_more,
        next_cursor,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwarmInputRow {
    pub logical_id: String,
    pub input_id: String,
    pub fingerprint: String,
    pub state: InputState,
    pub created_at: String,
}

/// One item-grouped page of `swarm_items` (`design §4.2`).
///
/// The page unit is the item (`item_id`), not the row. New data writes one row
/// per item (an assistant/thought stream is one merged `complete:true` row);
/// history written before item granularity persists one row per delta plus its
/// final row, so a page may still contain several rows of one item. Item
/// membership is defined by the item's greatest `seq`, so `after` (a seq or an
/// item id resolved to one) advances strictly past a whole item instead of
/// landing inside it and re-reading the same item forever.
///
/// `limit` is both the item cap and the aggregate row budget. A page therefore
/// normally holds fewer `items` (and rows) than a pure item count would allow
/// for historical multi-row items; an item whose own row count exceeds the
/// budget is still returned whole.
#[derive(Clone, Debug, PartialEq)]
pub struct SwarmItemPage {
    /// Every row of the page's items, in the requested order (`seq` is not
    /// contiguous because two streamed messages can interleave).
    pub rows: Vec<SwarmItemRow>,
    /// One row per item: the item's greatest `seq`, in page order.
    pub items: Vec<SwarmItemRow>,
    /// More items exist beyond this page.
    pub has_more: bool,
    /// Greatest `seq` of the last item in page order; `None` for an empty page.
    pub next_cursor: Option<u64>,
}

/// One logical environment binding (`swarm_bindings`).
///
/// The binding is keyed by the public environment id and records the most
/// recent session that attached to it.
///
/// [`Self::logical_id`] is the **owning session id**. The empty string is the
/// documented sentinel for an environment with no owning session: a standalone
/// `POST /v1/agents/environments` environment is created with its identity and
/// workspace only. No session may use `""` as its `logical_id`; the sentinel is
/// never treated as a dangling binding and the first attaching session replaces
/// it atomically (`swarm_create_hosted_session(require_existing = true)`).
#[derive(Clone, Debug, PartialEq)]
pub struct SwarmBindingRow {
    pub logical_env_id: String,
    pub logical_id: String,
    pub sandbox_id: String,
    pub workspace_path: String,
    pub sandbox_root: String,
    pub settings_profile: Option<String>,
    pub token_file: Option<String>,
    pub last_run_id: Option<String>,
    pub last_used_at: String,
}

/// Async storage port consumed by the actor-side service (S4+) and S6.
///
/// Session writes are scoped by `logical_id`. Deployment-level Vaults,
/// reusable Agents, environment templates and Automations use narrow views
/// ([`VaultStore`], [`AgentStore`], [`TemplateStore`], [`AutomationStore`])
/// over the same state and transactions. Session artifacts use [`ArtifactStore`]
/// over the same state and transactions. Implementations must surface conflicts
/// instead of silently overwriting rows.
#[async_trait]
pub trait SwarmStore: Send + Sync {
    fn swarm_catalog(&self) -> Result<&dyn AgentStoreCatalog, StoreError> {
        Err(StoreError::Unsupported(
            "history and memory stores".to_owned(),
        ))
    }

    fn swarm_vaults(&self) -> Result<&dyn VaultStore, crate::vaults::VaultError> {
        Err(crate::vaults::VaultError::Unavailable)
    }

    /// Session artifact metadata over the same state and transactions.
    fn swarm_artifacts(&self) -> Result<&dyn ArtifactStore, StoreError> {
        Err(StoreError::Unsupported("session artifacts".to_owned()))
    }

    /// Reusable Agents over the same state and transactions.
    fn swarm_agents(&self) -> Result<&dyn AgentStore, StoreError> {
        Err(StoreError::Unsupported("agents".to_owned()))
    }

    /// Reusable environment templates over the same state and transactions.
    fn swarm_templates(&self) -> Result<&dyn TemplateStore, StoreError> {
        Err(StoreError::Unsupported("environment templates".to_owned()))
    }

    /// Automations and their invocations over the same state and transactions.
    fn swarm_automations(&self) -> Result<&dyn AutomationStore, StoreError> {
        Err(StoreError::Unsupported("automations".to_owned()))
    }

    async fn swarm_upsert_session(&self, row: SwarmSessionRow) -> Result<(), StoreError>;
    /// Atomically claim a new hosted session identity and attach its environment.
    /// An identity conflict must leave the existing environment binding intact.
    async fn swarm_create_hosted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        require_existing: bool,
    ) -> Result<(), StoreError>;
    async fn swarm_get_session(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmSessionRow>, StoreError>;
    async fn swarm_update_session(&self, update: SwarmSessionUpdate) -> Result<(), StoreError>;
    /// Replace the mutable `sessions.update` fields. Absent fields keep their
    /// stored value. Returns `NotFound` when the row does not exist.
    async fn swarm_patch_session(&self, patch: SwarmSessionPatch) -> Result<(), StoreError>;
    /// One keyset page over `(logical_id, order)` with metadata/agent filters.
    ///
    /// Returns at most `window.limit + 1` rows so the caller can derive
    /// `has_more` without a second query.
    async fn swarm_list_sessions(
        &self,
        window: &SessionsWindow,
    ) -> Result<Vec<SwarmSessionRow>, StoreError>;
    /// Sessions a restarted single-process host must reconcile: a durable
    /// `state=running` row or at least one open (`queued`/`in_progress`/
    /// `waiting`) turn.
    ///
    /// One keyset page ordered by `logical_id` (`after` exclusive, at most
    /// `limit` rows). The caller loops until a short page. Mini calls it before
    /// serving, when every such row provably belongs to a previous process;
    /// multi-host deployments must not use it as an ownership proof.
    async fn swarm_unsettled_sessions(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SwarmSessionRow>, StoreError>;
    /// Delete every Swarm-owned row of one session.
    ///
    /// The implementation must delete `swarm_sessions`, `swarm_items`,
    /// `swarm_inputs`, `swarm_turns`, `swarm_bindings` and any Vault mount as one unit: a
    /// partial delete that reports success is a contract violation.
    async fn swarm_delete_session(&self, logical_id: &str) -> Result<(), StoreError>;

    async fn swarm_append_item(&self, row: SwarmItemRow) -> Result<(), StoreError>;
    /// Append a contiguous run of items in one write unit.
    ///
    /// The caller has assigned consecutive `seq` values. `progress`, when
    /// present, records the session's item cursor and activity in the same
    /// unit, so a reader that observes the progress cannot be shown a cursor
    /// beyond the items that are durable. A failure must leave none of the run
    /// persisted; a seq/`item_id` conflict is reported as
    /// [`StoreError::Conflict`] so the caller can reload `MAX(seq)` and retry
    /// the whole run (a partial run would leave a hole in the log).
    async fn swarm_append_items(
        &self,
        rows: &[SwarmItemRow],
        progress: Option<SwarmSessionUpdate>,
    ) -> Result<(), StoreError>;
    /// Ascending page with `seq > after`.
    async fn swarm_items_after(
        &self,
        logical_id: &str,
        after: u64,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError>;
    /// Descending page with `seq < before` (newest first when `before` is `None`).
    ///
    /// Row-level read used by the SSE replay and the history lookback; it is
    /// not the `/items` pagination path.
    async fn swarm_items_before(
        &self,
        logical_id: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError>;
    /// Item-grouped page (`design §4.2`).
    ///
    /// `after` is an item boundary: an item belongs to an ascending page when
    /// its greatest `seq` is `> after`, and to a descending page when it is
    /// `< after`. Grouping happens in the store so a long message cannot
    /// consume the row budget and leave the page empty. `limit` caps both the
    /// item count and the page's aggregate row count; a single item larger than
    /// the budget is returned whole.
    async fn swarm_item_page(
        &self,
        logical_id: &str,
        order: ItemOrder,
        after: Option<u64>,
        limit: u32,
    ) -> Result<SwarmItemPage, StoreError>;
    async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError>;
    /// Row for `item_id`, preferring the greatest `seq` when an assistant
    /// message spans several frames. Used to resolve the official `after=id`
    /// cursor back to a seq.
    async fn swarm_get_item(
        &self,
        logical_id: &str,
        item_id: &str,
    ) -> Result<Option<SwarmItemRow>, StoreError>;

    async fn swarm_put_input(&self, row: SwarmInputRow) -> Result<InputPut, StoreError>;
    async fn swarm_get_input(
        &self,
        logical_id: &str,
        input_id: &str,
    ) -> Result<Option<SwarmInputRow>, StoreError>;
    /// Advance one receipt's delivery state (`accepted` → `handed_off` /
    /// `failed`).
    ///
    /// Receipts themselves are insert-only, so this is the only writer of the
    /// two later states. Repeating the same state succeeds. A deleted receipt or
    /// a late writer trying to change a settled receipt returns `false`.
    async fn swarm_set_input_state(
        &self,
        logical_id: &str,
        input_id: &str,
        state: InputState,
    ) -> Result<bool, StoreError>;

    async fn swarm_put_binding(&self, row: SwarmBindingRow) -> Result<(), StoreError>;
    async fn swarm_get_binding(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SwarmBindingRow>, StoreError>;
    /// 是否有任一 hosted session 引用该环境，与 binding 的属主无关。
    async fn swarm_environment_in_use(&self, logical_env_id: &str) -> Result<bool, StoreError>;
    /// 如果 binding 存在且没有 hosted session 引用，则原子删除。
    async fn swarm_delete_binding_if_unreferenced(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError>;
    /// One keyset page over `logical_env_id` (the public environment id).
    ///
    /// `after` is exclusive in the selected order. Implementations clamp
    /// `limit` to `1..=MAX_BINDING_PAGE` and return at most `limit + 1` rows so
    /// the caller can derive `has_more` without a second query.
    async fn swarm_list_bindings(
        &self,
        after: Option<&str>,
        order: ItemOrder,
        limit: u32,
    ) -> Result<Vec<SwarmBindingRow>, StoreError>;

    /// Insert or replace one turn row.
    ///
    /// `begin_turn` writes `in_progress`; the terminal write replaces status,
    /// `started_at`/`completed_at`, `error`, `usage` and `subagent_id` while
    /// keeping the opening `created_at`. A `None` usage keeps the stored value:
    /// a later write cannot erase usage an earlier observation persisted.
    /// Reopening a terminal row or requeuing a claimed turn is a conflict.
    async fn swarm_upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError>;

    /// Register an accepted turn exactly once (`INSERT ... ON CONFLICT DO NOTHING`).
    ///
    /// Production stores implement this atomically. The default built from
    /// `get` + `upsert` exists only for test doubles; it is not a substitute for
    /// the conflict clause.
    async fn swarm_reserve_turn(&self, row: SwarmTurnRow) -> Result<TurnReservation, StoreError> {
        if let Some(existing) = self.swarm_get_turn(&row.logical_id, &row.turn_id).await? {
            return Ok(TurnReservation::Existing(existing.status));
        }
        self.swarm_upsert_turn(row).await?;
        Ok(TurnReservation::Inserted)
    }

    /// Claim a reserved turn (`queued → in_progress`) exactly once.
    ///
    /// Production stores use a single conditional `UPDATE`; the default keeps
    /// test doubles on the same observable contract.
    async fn swarm_claim_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
        started_at: i64,
    ) -> Result<TurnClaim, StoreError> {
        let Some(existing) = self.swarm_get_turn(logical_id, turn_id).await? else {
            return Ok(TurnClaim::Missing);
        };
        match existing.status {
            TurnStatus::Queued => {}
            TurnStatus::InProgress | TurnStatus::Waiting => return Ok(TurnClaim::AlreadyRunning),
            status => return Ok(TurnClaim::Finished(status)),
        }
        self.swarm_upsert_turn(SwarmTurnRow {
            logical_id: logical_id.to_owned(),
            turn_id: turn_id.to_owned(),
            status: TurnStatus::InProgress,
            created_at: existing.created_at,
            started_at: Some(started_at),
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await?;
        Ok(TurnClaim::Claimed)
    }
    /// Record the open turn's cumulative usage without changing any other
    /// column.
    ///
    /// The actor writes on every `usage_update` so an interrupted turn keeps
    /// what it already spent. Only `usage_json` is touched on an existing row:
    /// a concurrently persisted terminal (status, completion time, error) must
    /// not be reverted to `in_progress` by a late observation, and a terminal
    /// row keeps its own usage. A missing row is created as `in_progress` so a
    /// usage fact that arrives before the opening write is not lost.
    async fn swarm_record_turn_usage(
        &self,
        logical_id: &str,
        turn_id: &str,
        created_at: i64,
        started_at: Option<i64>,
        usage: &Value,
    ) -> Result<(), StoreError>;
    async fn swarm_get_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError>;
    /// Most recent failed turn of one session (`created_at DESC, turn_id DESC`).
    ///
    /// The read-side `session.error` projection uses it so a `status=failed`
    /// session no longer reports `error: null`.
    async fn swarm_latest_failed_turn(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError>;
    /// Keyset page over `(created_at, turn_id)`; `after` must already be
    /// resolved to an existing turn by the caller. Returns at most
    /// `window.limit + 1` rows.
    async fn swarm_turn_page(
        &self,
        logical_id: &str,
        window: &TurnsWindow,
    ) -> Result<Vec<SwarmTurnRow>, StoreError>;
    /// Every turn of one session with its usage fact, newest first, at most
    /// `limit` rows.
    ///
    /// The session usage aggregate reads one query per session through this
    /// port; callers pass `limit + 1` when they need a truncation probe.
    async fn swarm_session_usage_turns(
        &self,
        logical_id: &str,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError>;
    /// Turns opened in `[start_at, end_at]` (Unix seconds) across sessions,
    /// newest first, at most `limit` rows.
    ///
    /// The Agent-metrics report scans one bounded window through this port;
    /// sessions deleted concurrently simply do not appear.
    async fn swarm_turn_usage_window(
        &self,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError>;
    /// Close every non-terminal turn of a session (crash reconciliation).
    /// Returns the number of rows updated.
    async fn swarm_close_open_turns(
        &self,
        logical_id: &str,
        status: TurnStatus,
        completed_at: i64,
        error: Option<Value>,
    ) -> Result<u64, StoreError>;
    /// Whether the session still owns a non-terminal (`queued`/`in_progress`/
    /// `waiting`) turn row.
    ///
    /// A crash can leave the session row `idle` after the turn row outlived its
    /// writer, so `session.state` alone cannot answer "was this turn closed?".
    /// This is the read side of [`Self::swarm_close_open_turns`].
    /// Update only rows in `from`; `turn_id=None` is the ownerless session path.
    /// A status transition never overwrites creation, start or usage facts.
    async fn swarm_transition_turns(
        &self,
        logical_id: &str,
        turn_id: Option<&str>,
        transition: TurnTransition,
    ) -> Result<u64, StoreError>;

    /// The (single) open root turn, if any. Prefer the most recent when
    /// inspecting an already inconsistent store rather than selecting a terminal.
    async fn swarm_open_turn(&self, logical_id: &str) -> Result<Option<SwarmTurnRow>, StoreError> {
        use crate::domain::ItemOrder;
        if !self.swarm_has_open_turn(logical_id).await? {
            return Ok(None);
        }
        let mut window = TurnsWindow {
            order: ItemOrder::Desc,
            after: None,
            limit: TurnsWindow::MAX_LIMIT,
        };
        loop {
            let rows = self.swarm_turn_page(logical_id, &window).await?;
            let count = rows.len();
            window.after = rows.last().map(|row| row.turn_id.clone());
            if let Some(open) = rows
                .into_iter()
                .find(|row| row.status.is_open() && row.subagent_id.is_none())
            {
                return Ok(Some(open));
            }
            if count <= window.limit as usize {
                return Ok(None);
            }
        }
    }

    async fn swarm_has_open_turn(&self, logical_id: &str) -> Result<bool, StoreError>;
}

/// 条件更新的允许集合；宿主丢失不能通过通用 close 升级为失败。
#[derive(Clone, Debug)]
pub enum TurnTransition {
    Wait,
    Resume,
    FailQueued { completed_at: i64, error: Value },
}

impl TurnTransition {
    fn parts(&self) -> (TurnStatus, TurnStatus, Option<i64>, Option<&Value>) {
        match self {
            Self::Wait => (TurnStatus::InProgress, TurnStatus::Waiting, None, None),
            Self::Resume => (TurnStatus::Waiting, TurnStatus::InProgress, None, None),
            Self::FailQueued {
                completed_at,
                error,
            } => (
                TurnStatus::Queued,
                TurnStatus::Failed,
                Some(*completed_at),
                Some(error),
            ),
        }
    }
}
