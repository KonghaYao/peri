//! Append-only item log for one root session (`design §6.1`).
//!
//! The ACP reader task feeds every host notification into [`ItemLog::ingest`].
//! The log is the only place that turns a notification into a `swarm_items`
//! row, allocates `seq`, and then broadcasts the persisted item — persistence
//! always precedes broadcast, so a client can never observe an item that
//! `GET /items` cannot return.
//!
//! Text streams keep one stable `itemId` per `(agentId, messageId, kind)`. The
//! stream is buffered in memory and written as one merged row when the turn
//! terminates (`payload.complete = true`, full text); live chunks travel as
//! [`StreamEvent::Delta`] frames that are never persisted and carry no `seq`, so
//! they cannot advance a resume cursor. Each root assistant chunk also emits an
//! official `output_text.delta`; the first chunk introduces the item with
//! `item.added`/`content_part.added`, so the terminal only closes it. New data
//! therefore replays one row per item and one synthetic full-text delta, never
//! the live chunk boundaries (`design §9`); historical per-chunk rows still
//! replay row by row as `item` frames, which clients fold by `itemId`. A
//! chunk that arrives after its stream was flushed by a terminal is dropped: it
//! cannot rewrite the durable terminal, must not leak into the next turn's
//! flush, and is re-checked at broadcast time in case the terminal closed the
//! stream while the chunk was staged.
//!
//! Rejected alternatives (so they are not reopened): merging in place with an
//! `UPDATE` breaks append-only replay and loses the final text for a client
//! resuming from `seq=N`; flushing at a tool-call boundary produces either a
//! dropped late chunk or a second row, and both break "one row is the item".
//!
//! Turn lifecycle (`turn: started/completed/failed`) is owned here as well:
//! the gateway opens the turn before `_peri/attempt` and closes it from the
//! prompt response, or — after a steer handoff — from the queued run that
//! continues the turn (running and idle `session/update` frames).
//!
//! A steer does not open a second Swarm turn: the host cancels the in-flight
//! attempt and runs the handed-off input as a queued run. The prompt resolves
//! `cancelled`, the queued run resumes the same transcript, and the turn stays
//! open until that run terminates (`design §2.5` input/append path).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::{broadcast, watch, Mutex as AsyncMutex};
use uuid::Uuid;

use crate::domain::official::{unix_from_rfc3339, unix_now};
use crate::domain::{
    declared_approvals, requires_answer, turn_id_for_item, ApprovalDecision, ErrorCode, ErrorKind,
    ItemDelta, ItemKind, ItemSource, ItemView, McpToolSpec, OfficialEvent, OfficialMessageItem,
    OfficialSession, OfficialTurn, RequiredAction, ServerApproval, SessionState, SessionStatus,
    SettlementReason, StreamEvent, SwarmError, TurnEvent, TurnStatus, TurnUsage,
    APPROVAL_ID_PREFIX,
};
use crate::store::{store_failure, SwarmItemRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow};

use super::projection::{self, Projected, ProjectedItem};
use super::vault_mount::VaultHold;

/// Quiet period that ends the drain fence before a turn terminal is published.
const INGEST_SETTLE_WINDOW: Duration = Duration::from_millis(15);
/// Upper bound of the drain fence, so a noisy stream cannot delay the terminal.
const INGEST_SETTLE_LIMIT: Duration = Duration::from_millis(500);
/// Host approval wait, mirrored from the contract (single fact source).
const APPROVAL_VALIDITY: Duration = peri_acp_types::interaction::APPROVAL_WAIT;

/// How a `session/request_permission` was handled.
#[derive(Clone, Debug, PartialEq)]
pub enum PermissionStart {
    /// The declaration does not cover this tool: answer `allow_once` now.
    AutoApprove,
    /// A current pending approval exists; the caller answers it later through
    /// [`ItemLog::respond_approval`] and the original ACP JSON-RPC id.
    Pending,
    /// The request cannot belong to a gateway turn (no open `_peri/attempt`).
    /// There is no one to answer it, so the caller refuses it explicitly
    /// instead of leaving a dangling approval forever.
    Refuse,
}

/// One pending approval, kept only in this actor generation.
#[derive(Clone, Debug)]
struct PendingApproval {
    action: Value,
    /// Original ACP request id; never public.
    acp_request_id: Value,
    /// ACP `_peri/attempt` request id that owned the tool call (execution
    /// generation). An answer from a later turn cannot match it.
    turn_request_id: String,
    /// `seq` of the persisted `approval` item that opened it.
    item_seq: u64,
    /// Unix deadline for the host wait, or i64::MAX if disabled.
    deadline_unix: i64,
}

/// Terminal fact of one approval, kept for idempotent retries and diagnostics.
#[derive(Clone, Debug)]
struct SettledApproval {
    decision: Option<&'static str>,
    reason: SettlementReason,
    /// `InputSubmission` idempotency key of the accepted answer, if any.
    input_id: Option<String>,
}

pub use crate::domain::approval::ApprovalReceipt;

impl SettledApproval {
    fn receipt(&self, request_id: &str, disposition: &'static str) -> ApprovalReceipt {
        ApprovalReceipt {
            request_id: request_id.to_owned(),
            decision: self.decision.map(str::to_owned),
            reason: self.reason.as_str().to_owned(),
            input_id: self.input_id.clone(),
            disposition: disposition.to_owned(),
        }
    }
}

/// Outcome of one answer attempt.
#[derive(Clone, Debug)]
pub enum ApprovalReply {
    /// Accepted: deliver this body to the still-open ACP request.
    Applied {
        acp_request_id: Value,
        receipt: ApprovalReceipt,
    },
    /// Same idempotency key: same receipt, nothing delivered twice.
    Duplicate { receipt: ApprovalReceipt },
    /// Already settled (or expired): a 409 with the persisted reason.
    Settled { reason: SettlementReason },
    /// Another answer is currently being delivered. Nothing was settled; the
    /// action remains answerable after that attempt finishes.
    InFlight,
    /// The settlement could not be persisted. The action was not removed.
    SettlementFailed { error: SwarmError },
    /// Not issued by this actor generation or this session.
    Unknown,
}

/// Outcome of phase one of an approval answer.
#[derive(Clone, Debug)]
pub enum ApprovalClaim {
    /// The action is reserved for delivery; the pending fact is still present.
    Claimed { acp_request_id: Value },
    /// Same idempotency key: same receipt, nothing delivered twice.
    Duplicate { receipt: ApprovalReceipt },
    /// The action expired or its turn ended before delivery could start.
    Settled { reason: SettlementReason },
    /// A concurrent answer already reserved the action for delivery.
    InFlight,
    /// The settlement row could not be persisted. Nothing was removed from the
    /// registry; the caller must report a `5xx` instead of a settlement.
    Failed { error: SwarmError },
    /// Not issued by this actor generation or this session.
    Unknown,
}

/// Outcome of phase two after successful delivery.
#[derive(Clone, Debug)]
pub enum ApprovalCompletion {
    /// Durably settled; this receipt is the HTTP success body.
    Completed { receipt: ApprovalReceipt },
    /// The action was settled by another path (for example the turn ended)
    /// while the delivery was in flight.
    Settled { reason: SettlementReason },
    /// The settlement row could not be persisted. The delivery claim was
    /// released and the pending action remains answerable.
    Failed { error: SwarmError },
    /// The claim no longer exists.
    Unknown,
}

/// Terminal outcome of a gateway turn, as reported by the gateway.
#[derive(Clone, Debug, PartialEq)]
pub enum TurnOutcome {
    Completed(String),
    Failed { code: i64, message: String },
}

/// Key of one streamed text message: `(agentId, messageId, kind)`.
///
/// Peri gives reasoning and answer chunks of one model call the same
/// `messageId`; the kind is part of the identity so a `thought` chunk cannot
/// fix the stream kind and swallow the later answer text.
type StreamKey = (String, String, &'static str);

/// Payload bytes one append group may carry.
///
/// The limit is set by the remote store, not by this reader. One group becomes
/// one item transaction, and the payload JSON travels as a bound parameter whose
/// escaped text can be several times the payload size (SQL text, ids, source
/// JSON, JSON escaping). A small budget keeps each write short on a loaded
/// server and bounds how much one failed transaction can lose; an item whose
/// fitted payload alone exceeds it still gets its own group.
const APPEND_BATCH_BYTES: usize = 8 * 1024;

/// Non-payload bytes one row adds to the statement batch (SQL text, ids, source
/// JSON, timestamps). Estimated high on purpose.
const APPEND_ROW_OVERHEAD: usize = 256;

struct MessageStream {
    kind: ItemKind,
    item_id: String,
    text: String,
    /// Arrival order of this stream; assigned once when the stream opens.
    ///
    /// Completion flushes happen after the turn, when no per-chunk `seq` exists
    /// to order two interleaved messages. The order a stream was first seen is
    /// the same arrival order the chunk seqs used to encode; it only orders the
    /// terminal flush and is never written to a payload.
    order: u64,
    /// Official `outputIndex` for a root assistant message, fixed when the
    /// first chunk opens the stream. The completion row persists this same
    /// value, so live deltas and replay agree without a new stored field.
    output_index: Option<u32>,
    /// Live chunks seen for this stream; drives the deterministic live delta
    /// `event_id` (chunks are never persisted, so no `seq` exists).
    chunks: u64,
    /// 是否已向订阅者发送实时 `item.added`；否则完成行补发条目和内容引入帧。
    live_broadcast: bool,
}

/// Durable append policy for the different item producers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProgressWrite {
    /// Mark the session `running` unconditionally: accepting input is progress
    /// even before the turn starts, and the deferred-turn test depends on it.
    Running,
    /// Mark `running` only while a turn is open. A straggler item after the
    /// terminal must not rewrite `idle` back to `running`, which would strand
    /// the session in `in_progress` with no turn to close.
    WhileTurnOpen,
    /// Same progress rule, with bounded redelivery of the frozen text batch.
    Completion,
}

/// One item prepared for a batched append: payload already fitted to the item
/// budget, identity already minted, so the batch loop only assigns seqs.
struct PreparedItem {
    kind: ItemKind,
    source: ItemSource,
    payload: Value,
    truncated: bool,
    item_id: String,
    /// Serialized payload size, used to keep one store transaction under the
    /// backend's request budget.
    payload_bytes: usize,
}

/// Entries staged by [`ItemLog::ingest_batch`] between two non-item events.
#[derive(Default)]
struct StagedItems {
    entries: Vec<StagedEntry>,
}

/// One staged entry, in host order.
///
/// A chunk stays live-only (never durable). An item is written with the batch
/// flush and broadcast only after its group commits, so a failed group skips
/// exactly its own rows.
enum StagedEntry {
    /// A live chunk: the custom `item` frame plus the official frames it
    /// implies. The first chunk of a root assistant stream also carries
    /// `item.added` and `content_part.added`; later chunks carry only the
    /// official delta.
    Chunk {
        delta: ItemDelta,
        official: Vec<OfficialEvent>,
    },
    Item {
        projected: ProjectedItem,
        item_id: Option<String>,
    },
}

/// User item whose `turn.created`/`turn.item.added` frames are published when
/// the accepted turn actually starts.
#[derive(Clone, Debug)]
struct PendingUserItem {
    seq: u64,
    item_id: String,
    text: String,
    created_at: i64,
}

/// One queued host run that continues the open turn after a steer handoff.
#[derive(Clone, Debug, PartialEq)]
struct ContinuationRun {
    request_id: String,
    /// Steer generation this run claimed when it started: the oldest
    /// generation that no earlier run had claimed and that had not been rolled
    /// back. A run older than a steer that is still unresolved has been
    /// superseded by that steer, so its terminal is not the turn's.
    generation: u64,
}

/// One terminal turn row write: every column a closing turn sets.
///
/// Grouped because the caller already holds all of it in one scope and the
/// values travel together: the live terminal frame reads the same ones.
#[derive(Clone, Debug)]
struct TerminalTurnRow {
    turn_id: String,
    status: TurnStatus,
    created_at: i64,
    started_at: Option<i64>,
    completed_at: i64,
    error: Option<Value>,
    /// Cumulative usage of the turn; `None` keeps whatever an earlier write
    /// stored.
    usage: Option<Value>,
}

/// A terminal whose durable write failed every bounded retry.
///
/// Kept in memory so the next read, cancel or accepted input can persist it
/// instead of leaving a permanent open turn (#732). The live frames were not
/// broadcast (they would announce a terminal `turns.retrieve` cannot confirm);
/// a reconnect reconstructs them from the row once the retry succeeds.
#[derive(Clone, Debug)]
struct PendingTerminal {
    request_id: String,
    outcome: TurnOutcome,
    row: TerminalTurnRow,
}

/// A terminal deferred by a steer, kept so [`ItemLog::abandon_steer`] can close
/// the turn when the handoff fails.
#[derive(Debug)]
struct SuppressedTerminal {
    /// Request id of the turn the deferred terminal belongs to.
    request_id: String,
    outcome: TurnOutcome,
    pending_continuation: bool,
    /// Request id of the continuation run that produced the terminal, or
    /// `None` for the prompt attempt of the turn. A rollback may only replay a
    /// terminal whose source still owns the turn: a prompt `cancelled` must not
    /// close a turn a live queued run owns.
    source: Option<String>,
}

#[derive(Default)]
struct LogState {
    /// Text streams opened in the current turn, keyed for deterministic flush.
    streams: BTreeMap<StreamKey, MessageStream>,
    /// Arrival order assigned to the next text stream that opens.
    stream_order: u64,
    /// Next official `outputIndex` for a root assistant message in this turn.
    /// In-memory only: the value is persisted in the completion payload, never
    /// as a new column or field on the chunk.
    next_output_index: u32,
    /// Streams already flushed by a turn terminal (or a recovered-root
    /// terminal). `(agentId, messageId, kind)` is not reused within a session,
    /// so a later chunk of one of these is dropped instead of opening a second
    /// stream that would only be written by the next turn's flush.
    closed: BTreeSet<StreamKey>,
    /// `(agentId, messageId, kind)` → stable `itemId`; kept across turns so a
    /// late chunk of an already-flushed message cannot mint a second identity.
    identities: HashMap<StreamKey, String>,
    /// 首个派发的锚点，或无 TurnJob 的续跑锚点。流式 steer 更换 ACP 请求但保留锚点，供原 TurnJob 等待交接。
    active: Option<String>,
    /// 当前被采纳的 ACP 请求；没有匹配 running/idle 的外部执行不能借用这个归属。
    active_request: Option<String>,
    waiting_continuation: bool,
    /// 未采纳的根执行单独缓冲，不能混入下次已采纳的 Attempt。
    unowned_request: Option<String>,
    unowned_streams: BTreeMap<StreamKey, MessageStream>,
    /// 已送达的用户取消优先于 steer 和 pendingContinuation。
    cancelled_request: Option<String>,
    /// Internal turn identity derived from the persisted user item that opened
    /// the turn; stable in replay.
    turn_id: Option<String>,
    /// Cluster keeps the actor awake while a continuation owns this Turn.
    turn_lease: Option<Arc<dyn Send + Sync>>,
    /// Unix seconds when this turn was opened, reused by `turn.created` and
    /// `turn.completed`/`turn.failed` so one turn reports one creation time.
    turn_created_at: Option<i64>,
    /// Unix seconds when execution started; persisted as `swarm_turns.started_at`.
    turn_started_at: Option<i64>,
    /// User item persisted at acceptance whose official frames wait for the
    /// turn to start (`begin_turn`). Emitting `turn.created` at acceptance
    /// would leave a created turn with no terminal if execution never starts.
    pending_user_item: Option<PendingUserItem>,
    /// A generation confirms the host admitted this turn's root execution.
    generation: Option<String>,
    /// Last fatal agent message observed while the turn was active.
    failure: Option<String>,
    /// Telemetry span covering the current gateway turn. It carries no actor
    /// semantics: `None` means no turn was opened (or the subscriber filtered
    /// the target) and every use is a no-op.
    turn_span: Option<tracing::Span>,
    /// Monotonic count of ingested notifications; used as a drain fence.
    ingested: u64,
    /// Last seq this log appended, cached so a batched append does not pay a
    /// `MAX(seq)` read per batch. Cleared on a seq conflict, which is the only
    /// way another writer can advance it.
    next_seq: Option<u64>,
    /// Monotonic generation of the steers handed to the session. Each steer
    /// cancels the in-flight attempt, so the turn is not finished by that
    /// attempt's terminal. A failed handoff rolls back the outstanding entry but
    /// never this counter: a closer may already have observed the value, and
    /// reusing it would let a stale closer close a turn a later steer owns.
    ///
    /// The counter is global to the log, not per turn: a late `abandon_steer`
    /// from a closed turn must never match the first steer of the next turn.
    /// Ownership itself is [`Self::max_unresolved`], not this counter: the
    /// counter only never reuses a value, while the unresolved set says which
    /// steers still wait for their run.
    steer_generation: u64,
    /// Steers whose handoff has been dispatched but that no queued run claimed
    /// yet and that were not rolled back. A single flag would forget how many
    /// steers still own the turn, so rolling back the second one would close a
    /// turn the first one still owns.
    ///
    /// A queued run claims the smallest generation left here when its
    /// a queued running state is ingested. Run starts arrive in claim order:
    /// the service serializes each steer's reservation with its enqueue and
    /// dispatch on one per-session lock, and the host starts a queued run in
    /// enqueue order, so the oldest unclaimed steer is the one that run was
    /// dispatched for.
    outstanding_steers: BTreeSet<u64>,
    /// Latest queued run adopted by the open turn.
    continuation: Option<ContinuationRun>,
    /// Terminal deferred by a steer, kept so [`ItemLog::abandon_steer`] can
    /// close the turn if the handoff fails.
    suppressed_terminal: Option<SuppressedTerminal>,
    /// 本代次是否已由正常 Turn 终结写入终态，供恢复根输出收尾避免覆盖。
    terminal_settled: bool,
    /// Token usage accumulated for the open turn. Reset when a turn opens;
    /// every persisted row and the live terminal carry the running total so no
    /// write erases an earlier observation.
    turn_usage: TurnUsage,
    /// 无 slot steer 的 Vault 输入保活；跟随 Turn/Attempt 生命周期释放，避免提前停止续租。
    steer_holds: Vec<Arc<VaultHold>>,
}

/// End the current turn span (if any) with a terminal status. Called only while
/// holding the log state lock; recording is cheap and non-blocking.
fn end_turn_span(state: &mut LogState, status: &'static str) {
    if let Some(span) = state.turn_span.take() {
        span.record("status", status);
        // Dropping the last handle ends the span in `tracing`; there is no
        // explicit `end` method.
        drop(span);
    }
}

/// Whether a steer's generation could be reserved for the turn the input was
/// admitted into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SteerReservation {
    /// The admitted turn is still open; this generation waits for its run.
    Reserved(u64),
    /// No turn is open: the input runs as a normal turn.
    NoTurn,
    /// Another turn owns the session now: the input must not be dispatched into
    /// it.
    OtherTurn,
}

impl LogState {
    fn owns_attempt_frames(&self) -> bool {
        self.active_request.is_some() && self.unowned_request.is_none()
    }

    fn text_streams(&mut self, owned: bool) -> &mut BTreeMap<StreamKey, MessageStream> {
        if owned {
            &mut self.streams
        } else {
            &mut self.unowned_streams
        }
    }

    /// Whether a steer still owns the open turn: an unrolled-back steer is
    /// outstanding, or a queued run was adopted as the turn's continuation.
    ///
    /// A rolled-back steer owns nothing. This decides whether a terminal is
    /// kept at all; whether a closer must yield is decided by
    /// [`Self::max_unresolved`] and the continuation identity, so a steer noted
    /// and rolled back while the closer settles does not defer the close to a
    /// safety net that only fires minutes later.
    fn steer_owns_turn(&self) -> bool {
        !self.outstanding_steers.is_empty() || self.continuation.is_some()
    }

    /// Reserve one steer generation for the open turn.
    ///
    /// The admission check and the insert share this lock on purpose: a caller
    /// that checked the turn elsewhere could find it closed and its replacement
    /// open, and its generation would then be claimed by that replacement's
    /// run. `admitted: None` accepts any open turn (the `note_steer` test
    /// helper); production callers name the turn the input was admitted into.
    fn reserve_steer(&mut self, admitted: Option<&str>) -> SteerReservation {
        let open = self.turn_id.is_some() && (self.active.is_some() || self.waiting_continuation);
        if !open {
            return SteerReservation::NoTurn;
        }
        let matches_admitted = admitted.is_none_or(|admitted| {
            self.turn_id.as_deref() == Some(admitted) || self.active.as_deref() == Some(admitted)
        });
        if !matches_admitted {
            return SteerReservation::OtherTurn;
        }
        let generation = self.steer_generation.saturating_add(1);
        self.steer_generation = generation;
        self.outstanding_steers.insert(generation);
        SteerReservation::Reserved(generation)
    }

    /// Generation of the newest steer that is still unresolved; `0` when none
    /// is.
    ///
    /// "Unresolved" means handed to the session but neither claimed by a queued
    /// run that started for it ([`ContinuationRun::generation`]) nor rolled
    /// back. A terminal belongs to the turn only while its run is at least this
    /// new: a run older than a steer that is still unresolved has been
    /// superseded by that steer.
    fn max_unresolved(&self) -> u64 {
        self.outstanding_steers.last().copied().unwrap_or(0)
    }

    /// Keep the terminal deferred by a steer.
    ///
    /// A continuation's terminal (`source: Some(_)`) is the turn's real
    /// terminal, the prompt attempt's terminal (`source: None`) only a fallback
    /// for a failed handoff, so a retained prompt terminal is replaced by a
    /// continuation's.
    ///
    /// A retained continuation terminal is replaced too when it comes from a
    /// run the turn no longer continues: the newer continuation's terminal is
    /// the only one [`ItemLog::abandon_steer`] may replay (a rollback only
    /// replays a terminal whose source still owns the turn). Keeping the first
    /// one would drop the newer run's terminal and leave a failed handoff to
    /// the safety net. Every other case keeps the first outcome, so a `Failed`
    /// timeout already queued as the turn's outcome is not overwritten by a
    /// later `Completed` from the same attempt.
    fn suppress_terminal(
        &mut self,
        request_id: &str,
        outcome: TurnOutcome,
        source: Option<&str>,
        pending_continuation: bool,
    ) {
        let replaces = match self.suppressed_terminal.as_ref() {
            None => true,
            Some(terminal) => match (terminal.source.as_deref(), source) {
                (None, Some(_)) => true,
                (Some(retained), Some(new)) => {
                    retained != new
                        && self
                            .continuation
                            .as_ref()
                            .is_some_and(|run| run.request_id == new)
                }
                _ => false,
            },
        };
        if replaces {
            self.suppressed_terminal = Some(SuppressedTerminal {
                request_id: request_id.to_owned(),
                outcome,
                source: source.map(str::to_owned),
                pending_continuation,
            });
        }
    }

    /// Whether a terminal produced by `source` still belongs to the turn's
    /// owner.
    ///
    /// The prompt attempt (`source: None`) owns the turn only while no queued
    /// run continues it; a continuation's terminal (`source: Some(run)`) only
    /// while that same run is the current continuation.
    fn terminal_owner_matches(&self, source: Option<&str>) -> bool {
        match source {
            Some(run) => self
                .continuation
                .as_ref()
                .is_some_and(|continuation| continuation.request_id == run),
            None => self.continuation.is_none(),
        }
    }
}

/// Persisted per-session item log shared by the reader, the gateway and SSE.
///
/// One instance belongs to one host generation; [`ItemLog::retire`] closes it
/// for late notifications while the session hub may stay open.
pub struct ItemLog {
    logical_id: String,
    store: Arc<dyn SwarmStore>,
    channel: broadcast::Sender<StreamEvent>,
    seq_lock: AsyncMutex<()>,
    /// 关闭时与 reader 的正常终态串行，避免覆盖已经写入的结果。
    turn_terminal: AsyncMutex<()>,
    /// Terminal whose write is still owed to the store (#732). The live slot and
    /// the in-memory turn are already cleared when this is set.
    pending_terminal: Mutex<Option<PendingTerminal>>,
    /// Shared `MAX(seq)` for SSE heartbeats; updated after each append.
    tail: Arc<AtomicU64>,
    state: Mutex<LogState>,
    /// 当前活跃 ACP Attempt；仅在结算写入后唤醒等待者。
    active_watch: watch::Sender<Option<String>>,
    /// 流式 steer 交接期间，原 TurnJob 仍负责释放其 slot。
    chain_watch: watch::Sender<Option<String>>,
    /// Declared MCP approval bindings (empty = no approval scope).
    declarations: Vec<ServerApproval>,
    /// Current/tombstoned approvals. Loaded once per actor generation: a
    /// restarted actor mints a fresh registry, so old public ids die with it.
    approvals: Mutex<ApprovalState>,
    /// 宿主代次已退役：迟到通知不得再写库或广播到（可能被保留的）hub。
    retired: AtomicBool,
}

/// Maximum settled receipts kept for duplicate-answer detection. Keys are
/// time-sortable UUIDv7 ids, so the cap drops the oldest fact first.
const SETTLED_APPROVAL_CAP: usize = 256;

#[derive(Default)]
struct ApprovalState {
    pending: BTreeMap<String, PendingApproval>,
    /// Pending actions reserved by an answer whose delivery has not completed.
    /// The pending row stays until [`ItemLog::complete_approval_claim`].
    delivering: std::collections::BTreeSet<String>,
    /// Pending actions reserved while their settlement row is being persisted.
    ///
    /// The in-memory transition happens only after the store accepted the
    /// settlement, so a storage failure leaves the action answerable instead of
    /// reporting a success that a restart would forget.
    settling: std::collections::BTreeSet<String>,
    settled: BTreeMap<String, SettledApproval>,
}

impl std::fmt::Debug for ItemLog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ItemLog")
            .field("logical_id", &self.logical_id)
            .finish_non_exhaustive()
    }
}

impl ItemLog {
    #[must_use]
    pub fn new(
        logical_id: impl Into<String>,
        store: Arc<dyn SwarmStore>,
        channel: broadcast::Sender<StreamEvent>,
        tail: Arc<AtomicU64>,
    ) -> Self {
        let (active_watch, _receiver) = watch::channel(None);
        Self {
            logical_id: logical_id.into(),
            store,
            channel,
            seq_lock: AsyncMutex::new(()),
            turn_terminal: AsyncMutex::new(()),
            pending_terminal: Mutex::new(None),
            tail,
            state: Mutex::new(LogState::default()),
            active_watch,
            chain_watch: watch::channel(None).0,
            declarations: Vec::new(),
            approvals: Mutex::new(ApprovalState::default()),
            retired: AtomicBool::new(false),
        }
    }

    /// 标记旧宿主代次的日志退役。之后的 append/ingest/broadcast 全部丢弃。
    ///
    /// 调用方必须先完成审批结算：结算行仍要经这个日志写入。
    pub(crate) fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    #[must_use]
    pub(crate) fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire)
    }

    /// Attach the session's declared approval bindings.
    ///
    /// Called once, before the log is shared with the reader.
    #[must_use]
    pub fn with_approval_declarations(mut self, tools: &[McpToolSpec]) -> Self {
        self.declarations = declared_approvals(tools);
        self
    }

    #[must_use]
    pub fn channel(&self) -> &broadcast::Sender<StreamEvent> {
        &self.channel
    }

    /// Shared session tail (`MAX(seq)`), also reported by SSE heartbeats.
    #[must_use]
    pub fn tail(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.tail)
    }

    pub fn logical_id(&self) -> &str {
        &self.logical_id
    }

    pub(in crate::actor) fn retain_open_turn(&self, turn_id: &str, lease: Arc<dyn Send + Sync>) {
        let mut state = self.state.lock();
        if state.turn_id.as_deref() == Some(turn_id) {
            state.turn_lease = Some(lease);
        }
    }

    /// 等待/无 slot 活跃 Turn 上已派发 steer 的 Vault 保活。
    ///
    /// 该 Attempt 的 Turn 结束（终态或回到等待）时统一释放；Turn 已被替换或
    /// 关闭时返回 `false`，调用方须立即丢弃保活作为回滚。
    pub(crate) fn retain_steer_hold(&self, turn_id: &str, hold: Arc<VaultHold>) -> bool {
        let mut state = self.state.lock();
        if state.turn_id.as_deref() != Some(turn_id)
            || (!state.waiting_continuation && state.active_request.is_none())
        {
            return false;
        }
        state.steer_holds.push(hold);
        true
    }

    #[cfg(test)]
    pub(super) async fn lock_seq_for_test(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.seq_lock.lock().await
    }

    /// Reconcile the lost host before ACP may launch any new work. A failed
    /// store write can be retried without interrupting a replacement runner.
    pub(super) async fn settle_interrupted_turn(&self) -> Result<(), SwarmError> {
        let cause = crate::service::TurnSettlement::Interrupted;
        let row = self
            .store
            .swarm_get_session(&self.logical_id)
            .await
            .map_err(|error| store_failure("get_session", error))?;
        let Some(row) = row else {
            // The session row is gone (a concurrent delete): no state to reset,
            // only orphan turn rows to close.
            crate::service::settle_lost_turn_rows(
                self.store.as_ref(),
                &self.logical_id,
                None,
                cause,
            )
            .await?;
            self.rehydrate_open_turn().await?;
            return Ok(());
        };
        crate::service::settle_ownerless_turns(
            self.store.as_ref(),
            &row,
            cause,
            // Attach has always returned the row to `idle`, even when the crash
            // reset the state before an open turn row was written.
            true,
        )
        .await?;
        // D4: an interrupted Turn is kept waiting in the store. Rebuild its
        // in-memory owner in the same settlement so attach/reattach (including
        // Vault hosts) cannot admit a second open Turn or drop the waiting lease.
        self.rehydrate_open_turn().await?;
        Ok(())
    }

    /// Recovered output has no new Swarm user turn. Its streams were buffered
    /// like any other turn's, so the actual ACP root terminal writes them as one
    /// merged row per stream (no `phase`/`outputIndex`, no official frames: no
    /// turn is open) before the session becomes available.
    pub(super) async fn finish_recovered_root(&self) {
        let host_failed = self.state.lock().failure.take().is_some();
        let settled = std::mem::take(&mut self.state.lock().terminal_settled);
        let flushed = self.flush_unowned_attempt().await;
        if self.has_open_turn() || settled {
            return;
        }
        // A flush that persisted nothing is a visible failure, not `idle` with
        // no text: the committed groups (if any) were broadcast, the failure was
        // logged, and the session state is decided here because the flush no
        // longer writes it.
        let failed = host_failed || flushed == Some(false);
        self.update_state_quiet(if failed {
            SessionState::Failed
        } else {
            SessionState::Idle
        })
        .await;
    }

    /// Consume one host notification. Projection errors are impossible by
    /// construction; persistence errors are logged and never abort the reader.
    pub async fn ingest(&self, method: &str, params: &Value) {
        self.ingest_batch(vec![(method.to_owned(), params.clone())])
            .await;
    }

    /// Consume a run of notifications in arrival order.
    ///
    /// Consecutive projected items are staged and appended as one store write,
    /// so a burst of stream deltas costs one transaction instead of one per
    /// chunk. A non-item projection flushes the staged run first: turn state and
    /// item order must stay exactly as the host emitted them.
    pub async fn ingest_batch(&self, messages: Vec<(String, Value)>) {
        if self.is_retired() {
            tracing::debug!(
                logical_id = %self.logical_id,
                dropped = messages.len(),
                "dropping host notifications for a retired item log"
            );
            return;
        }
        let mut staged = StagedItems::default();
        for (method, params) in messages {
            let projected = projection::project(&method, &params);
            {
                let mut state = self.state.lock();
                state.ingested = state.ingested.wrapping_add(1);
            }
            for event in projected {
                match event {
                    Projected::Item(item) => self.stage_item(item, &mut staged),
                    event => {
                        self.flush_staged(&mut staged).await;
                        self.dispatch_event(event).await;
                    }
                }
            }
        }
        self.flush_staged(&mut staged).await;
    }
}

/// Stream identity and delta of a chunk item, if it is one.
fn stream_parts(item: &ProjectedItem) -> Option<(StreamKey, String, String)> {
    if !matches!(item.kind, ItemKind::Message | ItemKind::Thought) {
        return None;
    }
    let message_id = item.payload.get("messageId")?.as_str()?.to_owned();
    let text = item.payload.get("text")?.as_str()?.to_owned();
    // The kind separates reasoning from the answer even when Peri assigns both
    // the same `messageId`.
    let key = (
        item.source.agent_id.clone(),
        message_id.clone(),
        item.kind.as_str(),
    );
    Some((key, message_id, text))
}

/// Rebuild the [`StreamKey`] of a staged live delta.
///
/// A staged chunk never carries the key itself (the delta frame is a public
/// shape), but the key is derivable from the frame: the source agent, the
/// `messageId` kept for client-side joining, and the item kind.
fn delta_stream_key(delta: &ItemDelta) -> Option<StreamKey> {
    let message_id = delta.payload.get("messageId")?.as_str()?.to_owned();
    Some((
        delta.source.agent_id.clone(),
        message_id,
        delta.kind.as_str(),
    ))
}

#[cfg(test)]
#[path = "reader_test.rs"]
mod tests;

#[cfg(test)]
#[path = "approval_test.rs"]
mod approval_tests;

mod append;
mod approvals;
mod attempts;
mod frames;
mod ingest;
mod steer;
mod turns;
