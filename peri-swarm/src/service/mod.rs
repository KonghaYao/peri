//! Service port consumed by the HTTP layer.
//!
//! S3 ships [`InMemorySwarmService`] as a deterministic fake. S4 replaces it
//! with an ACP-backed actor service that implements the same trait; the HTTP
//! layer never branches on which implementation is present.

pub(crate) mod environments;
mod in_memory;
pub(crate) mod official_items;
pub(crate) mod session_vaults;
pub(crate) mod subagents;
pub(crate) mod usage;

pub use in_memory::{InMemorySwarmService, ServiceCall, ServiceConfig, TurnPolicy};

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

pub use crate::actor::reader::ApprovalReceipt;

use crate::domain::{
    AgentMetrics, EnvironmentFilePage, EnvironmentFileRequest, EnvironmentFilesWindow,
    EnvironmentKind, EnvironmentPage, EnvironmentsWindow, EventCursor, InputOutcome,
    InputSubmission, ItemPage, ItemsWindow, LogicalId, McpToolSpec, MetricsWindow,
    OfficialEnvironment, OfficialEnvironmentFile, OfficialEvent, OfficialMessageItem,
    OfficialSession, OfficialSubagent, OfficialTurn, PromptCacheOptions, SessionPage, SessionState,
    SessionStatus, SessionView, SessionsWindow, StreamEvent, SubagentPage, SubagentsWindow,
    SwarmError, TurnPage, TurnStatus, TurnsWindow,
};
use crate::store::{store_failure, SwarmSessionRow, SwarmStore};

/// Fully validated create command. The HTTP layer owns request parsing and cwd
/// normalization; the service owns identity and turn semantics.
#[derive(Clone, Debug)]
pub struct CreateSessionCommand {
    pub logical_id: LogicalId,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub instructions: Option<String>,
    /// Caller-declared MCP tools, already normalized by the HTTP layer. S8a
    /// persists and compares them; ACP injection is S8a2 (`design §5.1`).
    pub mcp_tools: Vec<McpToolSpec>,
    /// Caller metadata, validated by the HTTP layer.
    ///
    /// Tri-state so an attach can tell an omitted field (keep the stored
    /// value) from an explicit `{}`/`null` (assert "no metadata"). Only a
    /// provided value that differs from the stored one is an identity
    /// conflict.
    pub metadata: UpdateField<BTreeMap<String, String>>,
    /// Session-default prompt cache lifetime, validated by the HTTP layer.
    /// Same omission/clear/value distinction as [`Self::metadata`].
    pub prompt_cache_options: UpdateField<PromptCacheOptions>,
    pub initial_input: Option<String>,
    pub environment: EnvironmentKind,
    /// Caller-supplied hosted environment id (`environment.environment_id`).
    /// Only meaningful with [`EnvironmentKind::OpenAiHosted`]; an omitted id
    /// mints `env_<uuid>` at the actor.
    pub environment_id: Option<String>,
    pub vault_ids: crate::vaults::session::VaultIds,
    pub vault_allowed_domains: Option<Vec<String>>,
    /// Root ACP session id reserved by the caller (S5 gateway). A trusted host
    /// generates it before routing to the actor so a retried create addresses
    /// the same identity; `None` keeps the S4 behavior (service generates one).
    pub root_session_id: Option<String>,
    /// Internal `stream:true` switch: record the initial input and return its
    /// turn as [`CreateSessionResult::pending_initial`] instead of executing it
    /// before the response. Every other create runs the first turn inside
    /// `create_session`, so its errors surface as the HTTP status.
    ///
    /// The service still owns acceptance: the user item is persisted here, and
    /// the deferred [`PendingTurn`] reuses its `turn_id`, so running it later
    /// cannot duplicate the input.
    pub defer_initial_turn: bool,
}

impl CreateSessionCommand {
    /// Metadata to persist for a new row: omission, explicit `null` and `{}`
    /// all mean "no metadata" on create.
    #[must_use]
    pub fn metadata_for_new_row(&self) -> BTreeMap<String, String> {
        match &self.metadata {
            UpdateField::Set(metadata) => metadata.clone(),
            UpdateField::Keep | UpdateField::Clear => BTreeMap::new(),
        }
    }

    /// Prompt cache options to persist for a new row (same rule as
    /// [`Self::metadata_for_new_row`]).
    #[must_use]
    pub fn prompt_cache_options_for_new_row(&self) -> Option<PromptCacheOptions> {
        match &self.prompt_cache_options {
            UpdateField::Set(options) => Some(*options),
            UpdateField::Keep | UpdateField::Clear => None,
        }
    }

    /// Whether an attach request's metadata disagrees with the stored value.
    ///
    /// Omission keeps the stored value (`false`). An explicit value, including
    /// `null`/`{}`, must equal it; only a difference is an identity conflict.
    #[must_use]
    pub fn metadata_conflicts_with(&self, stored: &BTreeMap<String, String>) -> bool {
        match &self.metadata {
            UpdateField::Keep => false,
            UpdateField::Clear => !stored.is_empty(),
            UpdateField::Set(metadata) => metadata != stored,
        }
    }

    /// Whether an attach request's prompt cache options disagree with the
    /// stored value; `null` means "unset".
    #[must_use]
    pub fn prompt_cache_options_conflict_with(&self, stored: &Option<PromptCacheOptions>) -> bool {
        match &self.prompt_cache_options {
            UpdateField::Keep => false,
            UpdateField::Clear => stored.is_some(),
            UpdateField::Set(options) => stored.as_ref() != Some(options),
        }
    }
}

/// Tri-state write used by `sessions.update` across the process boundary.
///
/// Serde maps an omitted field (through `#[serde(default)]`) to [`Keep`] and an
/// explicit `null` to [`Clear`]. A plain `Option<Option<T>>` cannot express
/// this: `null` deserializes as the outer `None`, i.e. "keep".
///
/// [`Keep`]: UpdateField::Keep
/// [`Clear`]: UpdateField::Clear
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UpdateField<T> {
    #[default]
    Keep,
    Clear,
    Set(T),
}

impl<T> UpdateField<T> {
    #[must_use]
    pub fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }
}

impl<T: Serialize> Serialize for UpdateField<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Keep | Self::Clear => serializer.serialize_none(),
            Self::Set(value) => value.serialize(serializer),
        }
    }
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for UpdateField<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Null => Ok(Self::Clear),
            value => serde_json::from_value(value)
                .map(Self::Set)
                .map_err(serde::de::Error::custom),
        }
    }
}

/// Fully validated `sessions.update` command (official `SessionUpdateParams`).
///
/// `None` keeps the stored value for `model`/`mcp_tools`; the tri-state fields
/// distinguish omission, explicit `null` (clear) and a replacement.
#[derive(Clone, Debug, Default)]
pub struct SessionUpdateCommand {
    pub model: Option<String>,
    pub mcp_tools: Option<Vec<McpToolSpec>>,
    pub metadata: UpdateField<BTreeMap<String, String>>,
    pub prompt_cache_options: UpdateField<PromptCacheOptions>,
    pub vault_ids: crate::vaults::session::VaultIds,
}

impl SessionUpdateCommand {
    /// Whether the update changes the ACP host configuration (`model` or
    /// `mcpServers`). Such a change requires a host restart to take effect.
    #[must_use]
    pub fn changes_host(&self) -> bool {
        self.model.is_some() || self.mcp_tools.is_some()
    }

    /// Store-level prompt cache write.
    #[must_use]
    pub fn prompt_cache_patch(&self) -> Option<Option<PromptCacheOptions>> {
        match self.prompt_cache_options {
            UpdateField::Keep => None,
            UpdateField::Clear => Some(None),
            UpdateField::Set(options) => Some(Some(options)),
        }
    }

    /// Store-level metadata write; `Clear` becomes an empty replacement.
    #[must_use]
    pub fn metadata_patch(&self) -> Option<BTreeMap<String, String>> {
        match &self.metadata {
            UpdateField::Keep => None,
            UpdateField::Clear => Some(BTreeMap::new()),
            UpdateField::Set(metadata) => Some(metadata.clone()),
        }
    }
}

/// Create response payload shared by the in-memory fake and the actor.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionResult {
    pub session: SessionView,
    pub created: bool,
    /// First turn deferred by [`CreateSessionCommand::defer_initial_turn`].
    ///
    /// Never serialized: the actor runs it locally after answering the action,
    /// and the gateway envelope must not carry execution state across the
    /// process boundary. An in-process caller (the HTTP handler on the fake)
    /// consumes it to run the turn after returning the SSE response.
    #[serde(skip)]
    pub pending_initial: Option<PendingTurn>,
}

/// A live SSE subscription: persisted backlog first, then broadcast events.
///
/// Implementations must create the broadcast receiver **before** reading the
/// backlog so no event can fall between replay and live delivery.
///
/// `tail` is the session's current `MAX(seq)`, shared with the writer that
/// appends items. The SSE heartbeat reports it, so a client can distinguish
/// "no new items" from "the session is still progressing". It is progress
/// information only: the resume cursor stays the `seq` of a delivered item.
#[derive(Debug)]
pub struct EventSubscription {
    backlog: Vec<StreamEvent>,
    live: broadcast::Receiver<StreamEvent>,
    tail: Arc<AtomicU64>,
}

impl EventSubscription {
    #[must_use]
    pub fn new(
        backlog: Vec<StreamEvent>,
        live: broadcast::Receiver<StreamEvent>,
        tail: Arc<AtomicU64>,
    ) -> Self {
        Self {
            backlog,
            live,
            tail,
        }
    }

    /// Shared handle to the session tail; readers observe appends live.
    #[must_use]
    pub fn tail(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.tail)
    }

    #[must_use]
    pub fn into_parts(self) -> (Vec<StreamEvent>, broadcast::Receiver<StreamEvent>) {
        (self.backlog, self.live)
    }

    #[must_use]
    pub fn backlog(&self) -> &[StreamEvent] {
        &self.backlog
    }
}

/// A turn that became due during acceptance.
///
/// `turn_id` is derived from the persisted user item (see
/// [`crate::domain::turn_id_for_item`]); it must be reused by replay, so it is
/// carried here instead of being minted when the execution starts.
#[derive(Clone, Debug)]
pub struct PendingTurn {
    pub logical_id: LogicalId,
    pub text: String,
    pub turn_id: String,
    pub(crate) vault_hold: Option<Arc<crate::actor::vault_mount::VaultHold>>,
}

/// Result of the durable half of `POST /events`.
///
/// `outcome` is safe to return with `202`; `pending_turn` is the work the caller
/// may run after responding. The HTTP layer spawns it, so the response no longer
/// waits for the turn terminal.
#[derive(Clone, Debug)]
pub struct AcceptedInput {
    pub outcome: InputOutcome,
    pub pending_turn: Option<PendingTurn>,
}

impl AcceptedInput {
    #[must_use]
    pub fn settled(outcome: InputOutcome) -> Self {
        Self {
            outcome,
            pending_turn: None,
        }
    }
}

/// Resolve the official `after=<item id>` cursor to a seq.
///
/// A numeric cursor passes through. An id must exist in this session; when it
/// is combined with `afterSeq`, both must name the same position
/// (`400 conflicting_cursor`).
pub async fn resolve_window_after(
    store: &dyn crate::store::SwarmStore,
    logical_id: &LogicalId,
    window: &ItemsWindow,
) -> Result<Option<u64>, SwarmError> {
    let Some(item_id) = window.after_id.as_deref() else {
        return Ok(window.after);
    };
    let row = store
        .swarm_get_item(logical_id.as_str(), item_id)
        .await
        .map_err(|error| crate::store::store_failure("get_item", error))?
        .ok_or_else(|| {
            SwarmError::invalid_query("after must reference an existing item id")
                .with_details(json!({ "field": "after", "received": item_id }))
        })?;
    match window.after {
        Some(after) if after != row.seq => Err(SwarmError::conflicting_cursor()),
        _ => Ok(Some(row.seq)),
    }
}

/// Rebuild official frames from the persisted item log.
///
/// Live delivery and backlog replay share this mapping, so a reconnect sees the
/// same `turn_id`/`event_id` sequence. `swarm_items` has no turn-terminal row,
/// so a replay reconstructs the turn structure from the rows it can see:
///
/// - a user message opens a turn when no turn is open, or when the open turn
///   already produced its final assistant frame;
/// - a user message that arrives before the open turn produced output is a
///   steer and attaches to that turn;
/// - every `complete:true` assistant message attaches to the open turn (one
///   turn can persist several messages, e.g. across tool calls);
/// - a persisted turn row identifies its opener, including when the previous
///   attempt was interrupted without producing an answer. The persisted row
///   determines its terminal. Legacy items with no row use output boundaries
///   and the last recorded session state.
///
/// A turn that is still live is left open: its terminal arrives on the live
/// stream instead of being invented by the replay. `replay_backlog` seeds the
/// turn that was open at the cursor from history the client already consumed.
/// The remaining gaps are listed in
/// `docs/verification/peri-swarm-official-sdk-2026-11-21.md`.
struct OfficialReplay {
    logical_id: String,
    session_created_at: i64,
    session_last_active_at: i64,
    model: Option<String>,
    instructions: Option<String>,
    environment: crate::domain::EnvironmentRef,
    metadata: BTreeMap<String, String>,
    prompt_cache_options: Option<PromptCacheOptions>,
    vault_ids: Vec<String>,
    session_failed: bool,
    /// The session has a turn open in the live runtime right now.
    live_open_turn: bool,
    persisted: BTreeMap<String, crate::store::SwarmTurnRow>,
}

struct ReplayTurn {
    turn_id: String,
    created_at: i64,
    /// Unix seconds of the last persisted final assistant frame.
    completed_at: Option<i64>,
    /// Assistant completion rows already replayed for this turn. Used when the
    /// persisted payload predates `outputIndex`.
    assistant_outputs: u32,
}

/// Turn identity the replay window starts inside, recovered from history at or
/// before the reconnect cursor.
struct TurnSeed {
    turn_id: String,
    created_at: i64,
    /// Last assistant final frame of this turn before the cursor, if any. The
    /// window's own rows refine it.
    completed_at: Option<i64>,
}

/// A persisted turn whose opener is at or before the reconnect cursor.
pub(crate) struct PreviousTurn {
    turn_id: String,
    created_at: i64,
    /// Last assistant final frame of this turn at or before the cursor.
    completed_at: Option<i64>,
}

impl PreviousTurn {
    /// No assistant final frame after the opener: the turn had not produced
    /// output when the cursor was taken, so a user item right after it is a
    /// steer of this turn rather than a new turn.
    fn open(&self) -> bool {
        self.completed_at.is_none()
    }
}

/// Official frames one persisted row implies.
enum RowFrame {
    /// First row of a turn inside the replay window: `turn.created` + user item.
    OpensTurn { turn: usize, text: String },
    /// User message that joins an already-open turn (a steer).
    SteerUser { turn: usize, text: String },
    /// Final assistant message of the open turn.
    Assistant {
        turn: usize,
        text: String,
        phase: String,
        output_index: u32,
    },
    /// Non-message row (or a historical per-delta row): the custom `item`
    /// frame only.
    Nothing,
}

/// 回放与 items 投影共享用户消息的开 turn 判定。
fn user_opens_turn(has_turn: bool, has_output: bool, persisted_opener: bool) -> bool {
    !has_turn || has_output || persisted_opener
}

/// Classify one persisted row and advance the open-turn state.
///
/// Replay reads rows exactly as stored (`design §9.4`). New data holds one row
/// per item — an assistant/thought stream is a single `complete:true` row — so
/// classifying it yields each official frame once. Historical rows written
/// before item granularity add per-delta rows for the same `item_id`; they
/// classify as [`RowFrame::Nothing`] and only their final `complete:true` row
/// produces the official item. Both shapes therefore replay the same frames.
fn classify_row(
    item: &crate::domain::ItemView,
    turns: &mut Vec<ReplayTurn>,
    current: &mut Option<usize>,
    persisted: &BTreeMap<String, crate::store::SwarmTurnRow>,
) -> RowFrame {
    if item.is_recovered_row() {
        return RowFrame::Nothing;
    }
    if item.kind != crate::domain::ItemKind::Message || !item.source.is_root() {
        // Thought chunks share the answer's `messageId`; child agents own their
        // own source. Both stay on the custom `item` surface and must not open
        // turns, close them, or claim an official output index.
        return RowFrame::Nothing;
    }
    let text = item
        .payload
        .get("text")
        .and_then(|text| text.as_str())
        .unwrap_or_default();
    match item.payload.get("role").and_then(|role| role.as_str()) {
        Some("user") => {
            // A user item after the open turn produced its final assistant
            // frame starts the next turn: live accepts a new turn only while
            // no turn is open. Before that point it is a steer of the open turn.
            let produces_output = current.is_some_and(|turn| turns[turn].completed_at.is_some());
            let turn_id = crate::domain::turn_id_for_item(&item.item_id);
            if user_opens_turn(
                current.is_some(),
                produces_output,
                persisted.contains_key(&turn_id),
            ) {
                turns.push(ReplayTurn {
                    turn_id,
                    created_at: crate::domain::official::unix_from_rfc3339(&item.created_at),
                    completed_at: None,
                    assistant_outputs: 0,
                });
                *current = Some(turns.len() - 1);
                RowFrame::OpensTurn {
                    turn: turns.len() - 1,
                    text: text.to_owned(),
                }
            } else {
                RowFrame::SteerUser {
                    turn: (*current).expect("open turn"),
                    text: text.to_owned(),
                }
            }
        }
        Some("assistant") if item.payload.get("complete") == Some(&json!(true)) => {
            let Some(turn) = *current else {
                // An assistant frame whose opener is not in this window and
                // could not be seeded: no turn identity to attach it to.
                return RowFrame::Nothing;
            };
            turns[turn].completed_at =
                Some(crate::domain::official::unix_from_rfc3339(&item.created_at));
            // `finish_turn` persists both facts with the completion row. Rows
            // written before those keys existed replay as the final answer,
            // numbered by their order inside the turn.
            let phase = item
                .payload
                .get("phase")
                .and_then(|phase| phase.as_str())
                .unwrap_or("final_answer")
                .to_owned();
            let output_index = match item
                .payload
                .get("outputIndex")
                .and_then(|index| index.as_u64())
            {
                Some(index) => u32::try_from(index).unwrap_or(u32::MAX),
                None => turns[turn].assistant_outputs,
            };
            turns[turn].assistant_outputs = turns[turn]
                .assistant_outputs
                .max(output_index.saturating_add(1));
            RowFrame::Assistant {
                turn,
                text: text.to_owned(),
                phase,
                output_index,
            }
        }
        _ => RowFrame::Nothing,
    }
}

/// Fold one persisted approval row into the current `required_actions` set.
fn fold_approval(open: &mut BTreeMap<String, serde_json::Value>, item: &crate::domain::ItemView) {
    let Some(request_id) = item.payload.get("requestId").and_then(|id| id.as_str()) else {
        return;
    };
    match item.payload.get("state").and_then(|state| state.as_str()) {
        Some("pending") => {
            let turn_id = item
                .payload
                .get("turnId")
                .and_then(|turn| turn.as_str())
                .unwrap_or_default();
            open.insert(
                request_id.to_owned(),
                crate::domain::required_action_json(
                    request_id,
                    turn_id,
                    item.payload
                        .get("serverLabel")
                        .and_then(|label| label.as_str())
                        .unwrap_or_default(),
                    item.payload.get("name").and_then(|name| name.as_str()),
                    item.payload.get("arguments"),
                ),
            );
        }
        Some("settled") => {
            open.remove(request_id);
        }
        // A row this build does not understand stays out of the projection
        // instead of being guessed.
        _ => {}
    }
}

impl OfficialReplay {
    fn new(row: &SwarmSessionRow, live_open_turn: bool, vault_ids: Vec<String>) -> Self {
        Self {
            logical_id: row.logical_id.clone(),
            vault_ids,
            session_created_at: crate::domain::official::unix_from_rfc3339(&row.created_at),
            session_last_active_at: crate::domain::official::unix_from_rfc3339(
                &row.last_activity_at,
            ),
            model: row.model.clone(),
            instructions: row.instructions.clone(),
            environment: row.environment.clone().normalized(),
            metadata: row.metadata.clone(),
            prompt_cache_options: row.prompt_cache_options,
            session_failed: row.state == crate::domain::SessionState::Failed,
            live_open_turn,
            persisted: BTreeMap::new(),
        }
    }

    /// Interleave the custom `item` frames with the official frames they imply.
    ///
    /// `seed` names the turn that was already open when the window starts (the
    /// reconnect cursor points inside it, or the window is empty and the last
    /// turn's terminal was lost). Its `turn.created` is not repeated: the client
    /// received it before the cursor, and re-sending it would make a fresh
    /// `TurnState` follow the old turn and end on its terminal.
    fn render(
        &self,
        items: &[crate::domain::ItemView],
        seed: Option<&TurnSeed>,
    ) -> Vec<StreamEvent> {
        let mut turns: Vec<ReplayTurn> = Vec::new();
        let mut current: Option<usize> = None;
        if let Some(seed) = seed {
            turns.push(ReplayTurn {
                turn_id: seed.turn_id.clone(),
                created_at: seed.created_at,
                completed_at: seed.completed_at,
                assistant_outputs: 0,
            });
            current = Some(0);
        }
        let mut frames = Vec::with_capacity(items.len());
        for item in items {
            frames.push(classify_row(
                item,
                &mut turns,
                &mut current,
                &self.persisted,
            ));
        }

        let mut out = Vec::with_capacity(items.len().saturating_mul(2));
        let mut open: Option<usize> = if seed.is_some() { Some(0) } else { None };
        // Approval rows fold into a current `required_actions` set; each row
        // republishes the same snapshot the live stream sent for that `seq`, so
        // a reconnect never resurrects a settled action.
        let mut open_actions: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        for (item, frame) in items.iter().zip(frames.iter()) {
            if let RowFrame::OpensTurn { .. } = frame {
                if let Some(previous) = open {
                    self.push_terminal(&turns[previous], previous + 1 == turns.len(), &mut out);
                }
            }
            out.push(StreamEvent::Item(item.clone()));
            if item.kind == crate::domain::ItemKind::Approval {
                fold_approval(&mut open_actions, item);
                out.push(StreamEvent::Official(self.approval_frame(
                    item.seq,
                    open_actions.values().cloned().collect(),
                )));
                continue;
            }
            if let RowFrame::OpensTurn { turn, text } = frame {
                open = Some(*turn);
                out.push(StreamEvent::Official(OfficialEvent::session_in_progress(
                    &turns[*turn].turn_id,
                    self.official_session(crate::domain::SessionStatus::InProgress),
                )));
                out.push(StreamEvent::Official(OfficialEvent::turn_created(
                    &self.logical_id,
                    &turns[*turn].turn_id,
                    OfficialTurn::new(
                        &self.logical_id,
                        &turns[*turn].turn_id,
                        TurnStatus::InProgress,
                        turns[*turn].created_at,
                        None,
                    ),
                )));
                out.push(StreamEvent::Official(OfficialEvent::turn_in_progress(
                    &self.logical_id,
                    &turns[*turn].turn_id,
                    OfficialTurn::new(
                        &self.logical_id,
                        &turns[*turn].turn_id,
                        TurnStatus::InProgress,
                        turns[*turn].created_at,
                        None,
                    ),
                )));
                self.push_item_added(item, &turns[*turn].turn_id, text, &mut out);
                continue;
            }
            match frame {
                RowFrame::SteerUser { turn, text } => {
                    self.push_item_added(item, &turns[*turn].turn_id, text, &mut out);
                }
                RowFrame::Assistant {
                    turn,
                    text,
                    phase,
                    output_index,
                } => {
                    self.push_assistant_item(
                        item,
                        &turns[*turn].turn_id,
                        text,
                        phase,
                        *output_index,
                        &mut out,
                    );
                }
                RowFrame::OpensTurn { .. } | RowFrame::Nothing => {}
            }
        }
        if let Some(last) = open {
            self.push_terminal(&turns[last], last + 1 == turns.len(), &mut out);
        }
        out
    }

    /// Official session snapshot for the progress/terminal frames.
    ///
    /// Built from the same persisted session row as the live terminal frames,
    /// including metadata, prompt cache options and the recorded environment.
    /// No field is re-read from `swarm_turns`, and an unknown environment stays
    /// `none` instead of being invented.
    fn official_session(&self, status: SessionStatus) -> OfficialSession {
        self.official_session_with(status, Vec::new())
    }

    /// Approval snapshot carried by `agent.session.requires_action`.
    fn approval_frame(&self, seq: u64, required_actions: Vec<serde_json::Value>) -> OfficialEvent {
        let status = if required_actions.is_empty() {
            SessionStatus::InProgress
        } else {
            SessionStatus::RequiresAction
        };
        OfficialEvent::requires_action(seq, self.official_session_with(status, required_actions))
    }

    fn official_session_with(
        &self,
        status: SessionStatus,
        required_actions: Vec<serde_json::Value>,
    ) -> OfficialSession {
        OfficialSession::new(
            &self.logical_id,
            status,
            self.session_created_at,
            self.session_last_active_at,
            None,
            self.model.clone(),
            self.instructions.clone(),
        )
        .with_environment(self.environment.clone())
        .with_required_actions(required_actions)
        .with_metadata(self.metadata.clone())
        .with_prompt_cache_options(self.prompt_cache_options)
        .with_vault_ids(self.vault_ids.clone())
    }

    /// Emit one turn terminal plus the session frame the SDK reads after it.
    fn push_terminal(&self, turn: &ReplayTurn, is_last: bool, out: &mut Vec<StreamEvent>) {
        let persisted = self.persisted.get(&turn.turn_id);
        if persisted.is_some_and(|row| row.status.is_open())
            || (is_last && self.live_open_turn && persisted.is_none())
        {
            return;
        }
        let failed = persisted.map_or(is_last && self.session_failed, |row| {
            row.status == TurnStatus::Failed
        });
        let snapshot = persisted.map_or_else(
            || {
                OfficialTurn::new(
                    &self.logical_id,
                    &turn.turn_id,
                    if failed {
                        TurnStatus::Failed
                    } else {
                        TurnStatus::Completed
                    },
                    turn.created_at,
                    if failed { None } else { turn.completed_at },
                )
            },
            crate::store::SwarmTurnRow::to_official,
        );
        if failed {
            let message = snapshot
                .error
                .as_ref()
                .and_then(|error| error["message"].as_str())
                .unwrap_or_default()
                .to_owned();
            out.push(StreamEvent::Official(OfficialEvent::turn_failed(
                &self.logical_id,
                &turn.turn_id,
                snapshot,
            )));
            out.push(StreamEvent::Official(OfficialEvent::error(
                &turn.turn_id,
                &self.logical_id,
                &message,
            )));
            out.push(StreamEvent::Official(OfficialEvent::session_failed(
                &turn.turn_id,
                self.official_session(SessionStatus::Failed),
            )));
            return;
        }
        out.push(StreamEvent::Official(OfficialEvent::turn_completed(
            &self.logical_id,
            &turn.turn_id,
            snapshot,
        )));
        out.push(StreamEvent::Official(OfficialEvent::session_idle(
            &turn.turn_id,
            self.official_session(SessionStatus::Idle),
        )));
    }

    fn push_item_added(
        &self,
        item: &crate::domain::ItemView,
        turn_id: &str,
        text: &str,
        out: &mut Vec<StreamEvent>,
    ) {
        out.push(StreamEvent::Official(OfficialEvent::turn_item_added(
            item.seq,
            &self.logical_id,
            turn_id,
            OfficialMessageItem::user(&item.item_id, turn_id, text),
        )));
    }

    /// Assistant completion frames: the item, its one output text part, one
    /// full-text delta and the done frames, all keyed by the persisted row
    /// `seq`. Replay has no original chunk boundaries, so the single delta is
    /// the whole item text; its id therefore cannot match the live chunk ids.
    fn push_assistant_item(
        &self,
        item: &crate::domain::ItemView,
        turn_id: &str,
        text: &str,
        phase: &str,
        output_index: u32,
        out: &mut Vec<StreamEvent>,
    ) {
        let message =
            OfficialMessageItem::assistant(&item.item_id, turn_id, text).with_phase(Some(phase));
        out.push(StreamEvent::Official(
            OfficialEvent::turn_assistant_item_added(
                &item.item_id,
                &self.logical_id,
                turn_id,
                message.clone(),
            ),
        ));
        out.push(StreamEvent::Official(
            OfficialEvent::turn_content_part_added(
                &item.item_id,
                &self.logical_id,
                turn_id,
                output_index,
                text,
            ),
        ));
        out.push(StreamEvent::Official(
            OfficialEvent::turn_output_text_delta_replay(
                item.seq,
                &self.logical_id,
                turn_id,
                &item.item_id,
                output_index,
                text,
            ),
        ));
        out.push(StreamEvent::Official(OfficialEvent::turn_output_text_done(
            item.seq,
            &self.logical_id,
            turn_id,
            &item.item_id,
            output_index,
            text,
        )));
        out.push(StreamEvent::Official(
            OfficialEvent::turn_content_part_done(
                item.seq,
                &self.logical_id,
                turn_id,
                &item.item_id,
                output_index,
                text,
            ),
        ));
        out.push(StreamEvent::Official(OfficialEvent::turn_item_done(
            item.seq,
            &self.logical_id,
            turn_id,
            output_index,
            message,
        )));
    }
}

/// Rebuild the persisted backlog: custom `item` frames plus the official frames
/// every row implies.
///
/// Both replay call sites (actor and in-memory fake) use this, so a reconnect
/// observes the same identities as the live stream regardless of which service
/// served it. `live_open_turn` suppresses a fabricated terminal for a turn that
/// is still running.
///
/// [`EventCursor::Tail`] (no cursor supplied) has **no** backlog: it is the
/// "subscribe before the input" path, and replaying an older turn's terminal
/// would end the official SDK's stream on that turn.
pub async fn replay_backlog(
    store: &dyn crate::store::SwarmStore,
    session: &crate::store::SwarmSessionRow,
    start: EventCursor,
    live_open_turn: bool,
) -> Result<Vec<StreamEvent>, SwarmError> {
    let Some(cursor) = start.cursor() else {
        return Ok(Vec::new());
    };
    let mut items = Vec::new();
    let mut after = cursor.value();
    loop {
        let page = store
            .swarm_items_after(&session.logical_id, after, ItemsWindow::MAX_LIMIT)
            .await
            .map_err(|error| crate::store::store_failure("items_after", error))?;
        let page_len = page.len();
        if let Some(last) = page.last() {
            after = last.seq;
        }
        items.extend(page.into_iter().map(|row| row.to_view()));
        if page_len < ItemsWindow::MAX_LIMIT as usize {
            break;
        }
    }
    // A window that starts inside a turn has no opener row, and a window whose
    // first row is a steer user item would otherwise mint a second turn id for
    // the same turn. Look back past the cursor for the opener of the turn that
    // was open there; an empty window still uses it to republish a terminal the
    // client may have missed.
    let mut replay = OfficialReplay::new(
        session,
        live_open_turn || session.state == crate::domain::SessionState::Running,
        session_vaults::public_mount(store, session).await,
    );
    let previous = if cursor.value() == 0 {
        None
    } else {
        turn_at_cursor(
            store,
            &session.logical_id,
            cursor.value(),
            &mut replay.persisted,
            None,
        )
        .await?
    };
    let seed = seed_for(&items, previous.as_ref());
    use futures::{StreamExt, TryStreamExt};
    let user_turns: Vec<_> = items
        .iter()
        .filter(|item| {
            item.kind == crate::domain::ItemKind::Message
                && item.source.is_root()
                && item.payload["role"].as_str() == Some("user")
        })
        .map(|item| crate::domain::turn_id_for_item(&item.item_id))
        .collect();
    let lookups = futures::stream::iter(user_turns)
        .map(|id| async move { store.swarm_get_turn(&session.logical_id, &id).await })
        .buffer_unordered(8);
    let rows: Vec<_> = lookups
        .try_collect()
        .await
        .map_err(|error| store_failure("get_turn", error))?;
    for row in rows.into_iter().flatten() {
        replay.persisted.insert(row.turn_id.clone(), row);
    }
    Ok(replay.render(&items, seed.as_ref()))
}

/// Settle approvals left pending by an actor generation that no longer exists.
///
/// A hard crash leaves the opening `approval` row `state=pending`; the rebuilt
/// actor owns no pending registry, so its id can never be answered. Recovery
/// appends a settlement row (`actor_lost`, or `turn_ended` when the owning turn
/// already reached a terminal) so replay/retrieve/list stop projecting an
/// unanswerable action. The fold is idempotent: a second run sees the
/// settlement row and appends nothing.
pub(crate) async fn settle_orphan_approvals(
    store: &dyn SwarmStore,
    logical_id: &str,
) -> Result<usize, SwarmError> {
    let turn_open = store
        .swarm_has_open_turn(logical_id)
        .await
        .map_err(|error| store_failure("has_open_turn", error))?;
    let mut pending: BTreeMap<String, ()> = BTreeMap::new();
    let mut after = 0;
    loop {
        let page = store
            .swarm_items_after(logical_id, after, ItemsWindow::MAX_LIMIT)
            .await
            .map_err(|error| store_failure("items_after", error))?;
        let page_len = page.len();
        if let Some(last) = page.last() {
            after = last.seq;
        }
        for item in page {
            if item.kind != crate::domain::ItemKind::Approval {
                continue;
            }
            let Some(request_id) = item.payload.get("requestId").and_then(|id| id.as_str()) else {
                continue;
            };
            match item.payload.get("state").and_then(|state| state.as_str()) {
                Some("pending") => {
                    pending.insert(request_id.to_owned(), ());
                }
                Some("settled") => {
                    pending.remove(request_id);
                }
                _ => {}
            }
        }
        if page_len < ItemsWindow::MAX_LIMIT as usize {
            break;
        }
    }
    if pending.is_empty() {
        return Ok(0);
    }
    let reason = if turn_open {
        crate::domain::SettlementReason::ActorLost
    } else {
        crate::domain::SettlementReason::TurnEnded
    };
    let mut seq = store
        .swarm_last_seq(logical_id)
        .await
        .map_err(|error| store_failure("last_seq", error))?;
    for request_id in pending.keys() {
        seq = seq.saturating_add(1);
        store
            .swarm_append_item(crate::store::SwarmItemRow {
                logical_id: logical_id.to_owned(),
                seq,
                item_id: crate::domain::ItemView::new_item_id(),
                kind: crate::domain::ItemKind::Approval,
                source: crate::domain::ItemSource::root(),
                payload: json!({
                    "type": crate::domain::MCP_APPROVAL_REQUEST,
                    "state": "settled",
                    "requestId": request_id,
                    "decision": null,
                    "reason": reason.as_str(),
                    "inputId": null,
                }),
                created_at: peri_time::now_utc_rfc3339(),
                truncated: false,
            })
            .await
            .map_err(|error| store_failure("append_item", error))?;
    }
    Ok(pending.len())
}

/// Decide whether the window continues a turn from before the cursor.
///
/// The lookback only reads user items and root `complete:true` rows, the two
/// rows that open and close an official turn; live deltas were never part of it
/// and historical per-delta rows are skipped, so one-row-per-item data keeps
/// the same decision.
///
/// A window whose first turn-relevant row is a user item starts a new turn only
/// when the previous turn already produced output under the same boundary rule
/// [`classify_row`] applies (`!previous.open()`); otherwise that user item is a
/// steer and must keep the opener's `turn_id`. Any other first row (assistant
/// frame, tool frame) means the window starts inside the previous turn. An
/// empty window keeps the seed so the last turn's terminal can be republished.
fn seed_for(
    items: &[crate::domain::ItemView],
    previous: Option<&PreviousTurn>,
) -> Option<TurnSeed> {
    let previous = previous?;
    if first_turn_row_role(items) == Some("user") && !previous.open() {
        return None;
    }
    Some(TurnSeed {
        turn_id: previous.turn_id.clone(),
        created_at: previous.created_at,
        completed_at: previous.completed_at,
    })
}

/// Role of the first root row that participates in turn classification.
fn first_turn_row_role(items: &[crate::domain::ItemView]) -> Option<&'static str> {
    for item in items {
        if item.kind != crate::domain::ItemKind::Message
            || !item.source.is_root()
            || item.is_recovered_row()
        {
            continue;
        }
        match item.payload.get("role").and_then(|role| role.as_str()) {
            Some("user") => return Some("user"),
            Some("assistant") if item.payload.get("complete") == Some(&json!(true)) => {
                return Some("assistant");
            }
            _ => {}
        }
    }
    None
}

const TURN_LOOKBACK_LIMIT: &str = "turn_lookback_limit";

/// 从 `up_to` 向前找当时的 turn opener 及最后一个 assistant 完成帧。
///
/// 与 [`classify_row`] 一样，只有根消息影响 turn 归属；逐帧增量和恢复行都不参与。
/// 两条用户消息之间没有完成帧且没有持久 opener 时，较新的一条是 steer。
/// 投影限制单次回扫的页数；超限不能把尚未验证的 opener 当成真实归属。
pub(crate) async fn turn_at_cursor(
    store: &dyn crate::store::SwarmStore,
    logical_id: &str,
    up_to: u64,
    persisted: &mut BTreeMap<String, crate::store::SwarmTurnRow>,
    max_pages: Option<usize>,
) -> Result<Option<PreviousTurn>, SwarmError> {
    // The reconnect cursor is the last delivered seq, so its row is included.
    let mut before = Some(up_to.saturating_add(1));
    let mut opener: Option<crate::domain::ItemView> = None;
    let mut newest_complete: Option<(u64, i64)> = None;
    let mut complete_since_opener = false;
    let mut scanned_pages = 0;
    while let Some(bound) = before {
        if max_pages == Some(scanned_pages) {
            tracing::warn!(
                logical_id,
                up_to,
                scanned_pages,
                "条目投影达到 turn 历史回扫上限"
            );
            return Err(SwarmError::upstream_unavailable(TURN_LOOKBACK_LIMIT));
        }
        scanned_pages += 1;
        if scanned_pages == 11 {
            tracing::warn!(logical_id, up_to, "turn history lookup exceeds ten pages");
        }
        let page = store
            .swarm_items_before(logical_id, Some(bound), ItemsWindow::MAX_LIMIT)
            .await
            .map_err(|error| crate::store::store_failure("items_before", error))?;
        let Some(oldest_seq) = page.last().map(|row| row.seq) else {
            break;
        };
        let has_older_rows = page.len() == ItemsWindow::MAX_LIMIT as usize && oldest_seq > 1;
        for row in page {
            let view = row.to_view();
            // 子 agent、thought 和恢复行都不是根 turn 的边界。
            if view.kind != crate::domain::ItemKind::Message
                || !view.source.is_root()
                || view.is_recovered_row()
            {
                continue;
            }
            match view.payload.get("role").and_then(|role| role.as_str()) {
                Some("user") => {
                    if opener.is_some() && complete_since_opener {
                        return Ok(Some(previous_turn(opener, newest_complete)));
                    }
                    let turn_id = crate::domain::turn_id_for_item(&view.item_id);
                    if let Some(row) = store
                        .swarm_get_turn(logical_id, &turn_id)
                        .await
                        .map_err(|error| store_failure("get_turn", error))?
                    {
                        persisted.insert(turn_id, row);
                        return Ok(Some(previous_turn(Some(view), newest_complete)));
                    }
                    opener = Some(view);
                    complete_since_opener = false;
                }
                Some("assistant") if view.payload.get("complete") == Some(&json!(true)) => {
                    if newest_complete.is_none() {
                        newest_complete = Some((
                            view.seq,
                            crate::domain::official::unix_from_rfc3339(&view.created_at),
                        ));
                    }
                    if opener.is_some() {
                        complete_since_opener = true;
                    }
                }
                _ => {}
            }
        }
        // 倒序页的首个未读区间在其最老行之前。
        before = (has_older_rows && oldest_seq < bound).then_some(oldest_seq);
    }
    Ok(opener.map(|item| previous_turn(Some(item), newest_complete)))
}

/// Build the cursor turn; a completion older than its opener belongs to an
/// earlier turn.
fn previous_turn(
    opener: Option<crate::domain::ItemView>,
    newest_complete: Option<(u64, i64)>,
) -> PreviousTurn {
    let opener = opener.expect("a turn only exists once a user item opened it");
    PreviousTurn {
        turn_id: crate::domain::turn_id_for_item(&opener.item_id),
        created_at: crate::domain::official::unix_from_rfc3339(&opener.created_at),
        completed_at: newest_complete
            .filter(|(seq, _)| *seq > opener.seq)
            .map(|(_, at)| at),
    }
}

/// Project one persisted row into the public session shape.
///
/// `turn` is the live in-process turn slot: its presence is what makes
/// `status=in_progress` even before the row state catches up.
#[must_use]
pub(crate) fn project_session(
    row: &SwarmSessionRow,
    turn: Option<crate::domain::TurnView>,
    sandbox: Option<crate::domain::SandboxView>,
    required_actions: Vec<serde_json::Value>,
    vault_ids: Vec<String>,
) -> SessionView {
    let status = crate::domain::SessionStatus::project(
        row.state,
        turn.is_some(),
        !required_actions.is_empty(),
    );
    // Older rows stored the logical id even for `none`; the official shape has
    // only `type`, so normalize on projection instead of leaking that id.
    let mut environment = row.environment.clone();
    if environment.kind == EnvironmentKind::None {
        environment.id = None;
    }
    // 公开的 `cwd` 是工具实际执行目录：hosted 会话绑定沙箱后就是
    // `sandbox.workspacePath`。持久行的 `cwd` 仍是内部运行目录（子进程 cwd、
    // `session/new.cwd` 与身份冲突判定），只在没有沙箱绑定时回落。
    let cwd = sandbox
        .as_ref()
        .and_then(|view| view.workspace_path.clone())
        .unwrap_or_else(|| row.cwd.clone());
    SessionView {
        id: row.logical_id.clone(),
        object: "agent.session".to_owned(),
        logical_id: row.logical_id.clone(),
        root_session_id: row.root_session_id.clone(),
        cwd,
        state: row.state,
        status,
        turn: turn.unwrap_or_default(),
        last_item_seq: row.last_item_seq,
        created_at: crate::domain::official::unix_from_rfc3339(&row.created_at),
        last_active_at: crate::domain::official::unix_from_rfc3339(&row.last_activity_at),
        agent: crate::domain::AgentView {
            model: row.model.clone(),
            instructions: row.instructions.clone(),
        },
        environment,
        sandbox,
        required_actions,
        vault_ids,
        usage: None,
        error: None,
        metadata: row.metadata.clone(),
        prompt_cache_options: row.prompt_cache_options,
    }
}

/// Project the booked Bun environment without contacting Bun (`design §4.5`).
pub(crate) async fn sandbox_view(
    store: &dyn SwarmStore,
    row: &SwarmSessionRow,
) -> Result<Option<crate::domain::SandboxView>, SwarmError> {
    if row.environment.kind != EnvironmentKind::OpenAiHosted {
        return Ok(None);
    }
    let Some(env_id) = row.environment.id.as_deref() else {
        return Ok(None);
    };
    let binding = store
        .swarm_get_binding(env_id)
        .await
        .map_err(|error| store_failure("get_binding", error))?;
    Ok(binding.map(|binding| crate::domain::SandboxView {
        logical_env_id: binding.logical_env_id,
        sandbox_id: Some(binding.sandbox_id),
        run_id: binding.last_run_id,
        state: None,
        workspace_path: Some(binding.workspace_path),
    }))
}

/// One `sessions.list` page from the store (shared by both services).
pub(crate) async fn list_sessions_from_store(
    store: &dyn SwarmStore,
    window: &SessionsWindow,
) -> Result<SessionPage, SwarmError> {
    if window.limit == 0 || window.limit > SessionsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            SessionsWindow::MAX_LIMIT
        )));
    }
    let mut rows = store
        .swarm_list_sessions(window)
        .await
        .map_err(|error| store_failure("list_sessions", error))?;
    let probe = rows.len();
    rows.truncate(window.limit as usize);
    let has_more = probe > rows.len();
    let next_cursor = has_more
        .then(|| rows.last().map(|row| row.logical_id.clone()))
        .flatten();
    let mut mounts = session_vaults::public_mounts(store, &rows).await;
    let mut data = Vec::with_capacity(rows.len());
    for row in &rows {
        let sandbox = sandbox_view(store, row).await?;
        let vault_ids = mounts.remove(&row.logical_id).unwrap_or_default();
        data.push(project_session(row, None, sandbox, Vec::new(), vault_ids));
    }
    Ok(SessionPage::new(data, has_more, next_cursor))
}

/// One `turns.list` page from the store (shared by both services).
pub(crate) async fn list_turns_from_store(
    store: &dyn SwarmStore,
    logical_id: &str,
    window: &TurnsWindow,
) -> Result<TurnPage, SwarmError> {
    if window.limit == 0 || window.limit > TurnsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            TurnsWindow::MAX_LIMIT
        )));
    }
    if let Some(after) = window.after.as_deref() {
        let exists = store
            .swarm_get_turn(logical_id, after)
            .await
            .map_err(|error| store_failure("get_turn", error))?
            .is_some();
        if !exists {
            return Err(
                SwarmError::invalid_query("after must name a turn of this session")
                    .with_details(json!({ "field": "after", "received": after })),
            );
        }
    }
    let mut rows = store
        .swarm_turn_page(logical_id, window)
        .await
        .map_err(|error| store_failure("turn_page", error))?;
    let probe = rows.len();
    rows.truncate(window.limit as usize);
    let has_more = probe > rows.len();
    let next_cursor = has_more
        .then(|| rows.last().map(|row| row.turn_id.clone()))
        .flatten();
    let data = rows
        .iter()
        .map(crate::store::SwarmTurnRow::to_official)
        .collect();
    Ok(TurnPage::new(data, has_more, next_cursor))
}

/// One `turns.retrieve` read; a turn of another session is not found.
pub(crate) async fn get_turn_from_store(
    store: &dyn SwarmStore,
    logical_id: &str,
    turn_id: &str,
) -> Result<OfficialTurn, SwarmError> {
    store
        .swarm_get_turn(logical_id, turn_id)
        .await
        .map_err(|error| store_failure("get_turn", error))?
        .map(|row| row.to_official())
        .ok_or_else(|| {
            SwarmError::new(
                crate::domain::ErrorKind::NotFound,
                crate::domain::ErrorCode::UnknownAgent,
                "unknown turn for this session",
            )
            .with_details(json!({ "logicalId": logical_id, "turnId": turn_id }))
        })
}

/// Whether the persisted session still owns an unfinished turn.
///
/// A crash between the opening write and the terminal leaves `state=running`; a
/// crash that reset the session row first can leave an open turn row behind.
/// Either fact means the session must be resumed, not mutated or deleted.
///
/// This is the single admission rule shared by `ensure_live` and the
/// update/delete paths: callers that already hold a live turn answer
/// `409 turn_in_progress` themselves and only reach this probe when the runtime
/// has no turn.
pub(crate) async fn persisted_turn_resume_required(
    store: &dyn SwarmStore,
    row: &SwarmSessionRow,
) -> Result<bool, SwarmError> {
    if row.state == SessionState::Running {
        return Ok(true);
    }
    store
        .swarm_has_open_turn(&row.logical_id)
        .await
        .map_err(|error| store_failure("has_open_turn", error))
}

/// Typed port between HTTP and the session runtime (S4 actor / S3 fake).
#[async_trait]
pub trait SwarmService: Send + Sync {
    /// Create or reuse the session.
    ///
    /// With [`CreateSessionCommand::defer_initial_turn`] the initial user item
    /// is persisted but its turn is returned as
    /// [`CreateSessionResult::pending_initial`] for the caller to run through
    /// [`SwarmService::run_pending_turn`].
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError>;

    async fn get_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError>;

    /// HTTP retrieve 可补充有界的沙箱实时状态，其它会话投影不访问桥。
    async fn retrieve_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        self.get_session(logical_id).await
    }

    /// `sessions.list`: one id-keyset page with optional metadata/agent filters.
    async fn list_sessions(&self, window: SessionsWindow) -> Result<SessionPage, SwarmError>;

    /// `sessions.update`: replace the mutable official fields.
    ///
    /// A live turn owns the session (`409 turn_in_progress`). A model or MCP
    /// tools change restarts the ACP host, because both are fixed at
    /// `session/new`; the next interaction reattaches with the new values.
    async fn update_session(
        &self,
        logical_id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError>;

    /// `sessions.delete`: remove every Swarm row and invalidate live runtime
    /// state so a later create with the same id starts clean.
    async fn delete_session(&self, logical_id: &LogicalId) -> Result<(), SwarmError>;

    /// `sessions.turns.list`: one `(created_at, turn_id)` keyset page.
    async fn list_turns(
        &self,
        logical_id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError>;

    /// `sessions.turns.retrieve`; a turn of another session is `404`.
    async fn get_turn(
        &self,
        logical_id: &LogicalId,
        turn_id: &str,
    ) -> Result<OfficialTurn, SwarmError>;

    /// `sessions.subagents.list`: one `(opened_at, id)` keyset page over the
    /// root's whole child tree, including nested and closed children.
    async fn list_subagents(
        &self,
        logical_id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError>;

    /// `sessions.subagents.retrieve`; an id outside this session is `404`.
    async fn get_subagent(
        &self,
        logical_id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError>;

    /// `GET /v1/agents/metrics`: per-session token totals for one bounded
    /// window. The aggregate comes from persisted turn usage, so it survives
    /// restarts and never counts a replayed `usage_update` twice.
    async fn agent_metrics(&self, window: MetricsWindow) -> Result<AgentMetrics, SwarmError>;

    /// Durably accept one input: idempotency resolution, receipt write, and the
    /// user item. The returned [`AcceptedInput::pending_turn`] is the execution
    /// the caller runs **after** the `202`.
    async fn accept_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<AcceptedInput, SwarmError>;

    /// Execute a turn previously accepted by [`SwarmService::accept_input`].
    async fn run_pending_turn(&self, pending: PendingTurn) -> Result<(), SwarmError>;

    /// Accept and execute in one call. Tests and internal callers use this;
    /// the HTTP layer uses [`SwarmService::accept_input`] plus a spawned
    /// [`SwarmService::run_pending_turn`] so `202` never waits for a terminal.
    async fn submit_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        let accepted = self.accept_input(logical_id, submission).await?;
        if let Some(pending) = accepted.pending_turn {
            self.run_pending_turn(pending).await?;
        }
        Ok(accepted.outcome)
    }

    async fn list_items(
        &self,
        logical_id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError>;

    /// Subscribe to an existing session; unknown sessions are `404 unknown_agent`.
    ///
    /// [`EventCursor::Tail`] means the caller supplied no cursor: the
    /// subscription carries live events only and never replays an older turn.
    async fn subscribe(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError>;

    /// Register a stream before `POST /sessions` executes the first turn.
    /// Must not create or touch session rows.
    async fn open_stream(&self, logical_id: &LogicalId) -> EventSubscription;

    /// Answer one pending MCP approval (`agent.session.input.mcp_approval_request_result`).
    ///
    /// Implementations that never project `requires_action` (the in-memory fake)
    /// reject every id as unknown instead of pretending to settle it.
    async fn respond_required_action(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        decision: crate::domain::ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError>;

    /// Official `environments.create`: reserve one standalone hosted
    /// environment (`env_<uuidv7>`) without starting SRT.
    ///
    /// The default refuses with `503 sandbox_bridge_unavailable`: the
    /// in-memory fake owns no Bun bridge, and an environment must never be
    /// invented without the bridge that hosts its workspace.
    async fn create_environment(&self) -> Result<OfficialEnvironment, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable("create_environment"))
    }

    /// Official `environments.retrieve`: observe one known environment.
    ///
    /// An unknown id is `404 unknown_environment`; an existing binding whose
    /// bridge entry is gone projects as `failed` (`sandbox_not_found`).
    async fn get_environment(
        &self,
        _environment_id: &str,
    ) -> Result<OfficialEnvironment, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable("get_environment"))
    }

    /// Peri 扩展：停止并移除没有 hosted session 引用的环境。
    async fn delete_environment(&self, environment_id: &str) -> Result<(), SwarmError> {
        Err(SwarmError::unknown_environment(environment_id))
    }

    /// Official `environments.list`: one id-keyset page.
    ///
    /// Every item is observed through the bridge, so a bridge failure fails the
    /// page with `503` instead of returning a partly invented status.
    async fn list_environments(
        &self,
        _window: EnvironmentsWindow,
    ) -> Result<EnvironmentPage, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable("list_environments"))
    }

    /// Official `environments.files.create` (inline only).
    ///
    /// The default refuses with `503 sandbox_bridge_unavailable`: a file can
    /// only be written through the bridge that owns the workspace.
    async fn create_environment_file(
        &self,
        _environment_id: &str,
        _request: EnvironmentFileRequest,
    ) -> Result<OfficialEnvironmentFile, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable(
            "create_environment_file",
        ))
    }

    /// Official `environments.files.list`.
    async fn list_environment_files(
        &self,
        _environment_id: &str,
        _window: EnvironmentFilesWindow,
    ) -> Result<EnvironmentFilePage, SwarmError> {
        Err(SwarmError::sandbox_bridge_unavailable(
            "list_environment_files",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Deserialize, Serialize)]
    struct PatchBody {
        #[serde(default)]
        prompt_cache_options: UpdateField<PromptCacheOptions>,
        #[serde(default)]
        metadata: UpdateField<BTreeMap<String, String>>,
    }

    #[test]
    fn update_field_distinguishes_absent_null_and_value() {
        let absent: PatchBody = serde_json::from_str("{}").expect("absent");
        assert!(absent.prompt_cache_options.is_keep());
        assert!(absent.metadata.is_keep());

        let cleared: PatchBody =
            serde_json::from_str(r#"{"prompt_cache_options": null, "metadata": null}"#)
                .expect("cleared");
        assert_eq!(cleared.prompt_cache_options, UpdateField::Clear);
        assert_eq!(cleared.metadata, UpdateField::Clear);

        let set: PatchBody = serde_json::from_str(
            r#"{"prompt_cache_options": {"ttl": "12h"}, "metadata": {"team": "x"}}"#,
        )
        .expect("set");
        assert_eq!(
            set.prompt_cache_options,
            UpdateField::Set(PromptCacheOptions::new(
                crate::domain::PromptCacheTtl::TwelveHours
            ))
        );
        assert_eq!(
            set.metadata,
            UpdateField::Set([("team".to_owned(), "x".to_owned())].into())
        );
    }

    #[test]
    fn a_kept_update_field_is_omitted_and_a_cleared_one_is_null() {
        #[derive(Serialize)]
        struct Patch<'a> {
            #[serde(skip_serializing_if = "UpdateField::is_keep")]
            prompt_cache_options: &'a UpdateField<PromptCacheOptions>,
        }

        let keep = Patch {
            prompt_cache_options: &UpdateField::Keep,
        };
        assert_eq!(
            serde_json::to_value(keep).expect("serialize"),
            serde_json::json!({})
        );

        let clear = Patch {
            prompt_cache_options: &UpdateField::Clear,
        };
        assert_eq!(
            serde_json::to_value(clear).expect("serialize"),
            serde_json::json!({ "prompt_cache_options": null })
        );

        let set = Patch {
            prompt_cache_options: &UpdateField::Set(PromptCacheOptions::new(
                crate::domain::PromptCacheTtl::ThirtyMinutes,
            )),
        };
        assert_eq!(
            serde_json::to_value(set).expect("serialize"),
            serde_json::json!({ "prompt_cache_options": { "ttl": "30m" } })
        );
    }

    fn create_command(
        metadata: UpdateField<BTreeMap<String, String>>,
        prompt_cache_options: UpdateField<PromptCacheOptions>,
    ) -> CreateSessionCommand {
        CreateSessionCommand {
            logical_id: LogicalId::parse("agent-attach").expect("logical id"),
            cwd: std::path::PathBuf::from("/tmp"),
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            metadata,
            prompt_cache_options,
            initial_input: None,
            environment: EnvironmentKind::None,
            environment_id: None,
            vault_ids: crate::vaults::session::VaultIds::Keep,
            vault_allowed_domains: None,
            root_session_id: None,
            defer_initial_turn: false,
        }
    }

    #[test]
    fn create_attach_only_conflicts_on_an_explicit_different_value() {
        let stored_metadata: BTreeMap<String, String> =
            [("team".to_owned(), "alpha".to_owned())].into();
        let stored_cache_value =
            PromptCacheOptions::new(crate::domain::PromptCacheTtl::TwelveHours);
        let stored_cache = Some(stored_cache_value);

        let omitted = create_command(UpdateField::Keep, UpdateField::Keep);
        assert!(!omitted.metadata_conflicts_with(&stored_metadata));
        assert!(!omitted.prompt_cache_options_conflict_with(&stored_cache));
        assert!(omitted.metadata_for_new_row().is_empty());
        assert_eq!(omitted.prompt_cache_options_for_new_row(), None);

        let same = create_command(
            UpdateField::Set(stored_metadata.clone()),
            UpdateField::Set(stored_cache_value),
        );
        assert!(!same.metadata_conflicts_with(&stored_metadata));
        assert!(!same.prompt_cache_options_conflict_with(&stored_cache));

        let different = create_command(
            UpdateField::Set([("team".to_owned(), "beta".to_owned())].into()),
            UpdateField::Set(PromptCacheOptions::new(
                crate::domain::PromptCacheTtl::ThirtyMinutes,
            )),
        );
        assert!(different.metadata_conflicts_with(&stored_metadata));
        assert!(different.prompt_cache_options_conflict_with(&stored_cache));

        // Explicit `{}`/`null` assert "unset" and conflict with a stored value.
        let cleared = create_command(UpdateField::Clear, UpdateField::Clear);
        assert!(cleared.metadata_conflicts_with(&stored_metadata));
        assert!(cleared.prompt_cache_options_conflict_with(&stored_cache));
        assert!(cleared.metadata_for_new_row().is_empty());
        assert_eq!(cleared.prompt_cache_options_for_new_row(), None);

        // The same explicit empties match a session that has no value.
        assert!(!cleared.metadata_conflicts_with(&BTreeMap::new()));
        assert!(!cleared.prompt_cache_options_conflict_with(&None));
    }

    #[test]
    fn create_action_keeps_omission_across_the_actor_boundary() {
        let keep = create_command(UpdateField::Keep, UpdateField::Keep);
        let action = crate::actor::swarm::Create {
            logical_id: keep.logical_id.as_str().to_owned(),
            cwd: keep.cwd.to_string_lossy().into_owned(),
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            metadata: keep.metadata,
            prompt_cache_options: keep.prompt_cache_options,
            initial_input: None,
            environment: EnvironmentKind::None,
            environment_id: None,
            vault_ids: crate::vaults::session::VaultIds::Keep,
            vault_allowed_domains: None,
            root_session_id: None,
            defer_initial_turn: false,
        };
        let encoded = serde_json::to_value(&action).expect("serialize");
        assert!(
            encoded.get("metadata").is_none() && encoded.get("promptCacheOptions").is_none(),
            "a kept create field must be omitted, not `null`: {encoded}"
        );
        let decoded: crate::actor::swarm::Create =
            serde_json::from_value(encoded).expect("deserialize");
        assert!(decoded.metadata.is_keep());
        assert!(decoded.prompt_cache_options.is_keep());

        let cleared = create_command(UpdateField::Clear, UpdateField::Clear);
        let action = crate::actor::swarm::Create {
            logical_id: cleared.logical_id.as_str().to_owned(),
            cwd: cleared.cwd.to_string_lossy().into_owned(),
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            metadata: cleared.metadata,
            prompt_cache_options: cleared.prompt_cache_options,
            initial_input: None,
            environment: EnvironmentKind::None,
            environment_id: None,
            vault_ids: crate::vaults::session::VaultIds::Keep,
            vault_allowed_domains: None,
            root_session_id: None,
            defer_initial_turn: false,
        };
        let encoded = serde_json::to_value(&action).expect("serialize");
        assert_eq!(encoded["metadata"], serde_json::Value::Null);
        assert_eq!(encoded["promptCacheOptions"], serde_json::Value::Null);
        let decoded: crate::actor::swarm::Create =
            serde_json::from_value(encoded).expect("deserialize");
        assert_eq!(decoded.metadata, UpdateField::Clear);
        assert_eq!(decoded.prompt_cache_options, UpdateField::Clear);
    }

    #[test]
    fn project_session_normalizes_legacy_none_environment_and_official_defaults() {
        let row = crate::store::SwarmSessionRow {
            logical_id: "agent-legacy".to_owned(),
            root_session_id: "0192f0c5-0000-7000-8000-000000000001".to_owned(),
            actor_key: "agent/agent-legacy".to_owned(),
            cwd: "/tmp".to_owned(),
            state: SessionState::Idle,
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            // Old rows stored the logical id even for `none`.
            environment: crate::domain::EnvironmentRef {
                kind: EnvironmentKind::None,
                id: Some("agent-legacy".to_owned()),
            },
            metadata: Default::default(),
            prompt_cache_options: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
            last_item_seq: 0,
        };
        let view = project_session(&row, None, None, Vec::new(), Vec::new());
        let value = serde_json::to_value(&view).expect("serialize");
        assert_eq!(value["environment"], serde_json::json!({ "type": "none" }));
        assert!(value["environment"].get("id").is_none(), "{value}");
        assert_eq!(value["required_actions"], serde_json::json!([]));
        assert_eq!(value["vault_ids"], serde_json::json!([]));
        assert_eq!(value["usage"], serde_json::Value::Null);
        assert_eq!(value["error"], serde_json::Value::Null);
        // The persisted RFC3339 strings project to official snake_case Unix
        // seconds; the camelCase spellings are gone.
        assert_eq!(value["created_at"], serde_json::json!(1_767_225_600));
        assert_eq!(value["last_active_at"], serde_json::json!(1_767_225_600));
        assert!(value.get("createdAt").is_none(), "{value}");
        assert!(value.get("lastActivityAt").is_none(), "{value}");
    }

    #[test]
    fn a_current_approval_projects_requires_action_and_the_official_item() {
        let row = crate::store::SwarmSessionRow {
            logical_id: "agent-live".to_owned(),
            root_session_id: "0192f0c5-0000-7000-8000-000000000002".to_owned(),
            actor_key: "agent/agent-live".to_owned(),
            cwd: "/tmp".to_owned(),
            state: SessionState::Running,
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            environment: crate::domain::EnvironmentRef::none(),
            metadata: Default::default(),
            prompt_cache_options: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
            last_item_seq: 3,
        };
        let action = serde_json::json!({
            "type": "mcp_approval_request",
            "id": "appr_1",
            "server_label": "server-a",
            "name": "search",
            "arguments": {},
        });
        let view = project_session(&row, None, None, vec![action.clone()], Vec::new());
        assert_eq!(view.status, crate::domain::SessionStatus::RequiresAction);
        assert_eq!(view.required_actions, vec![action]);
        // Settled: the same row without a current action is in_progress.
        assert_eq!(
            project_session(&row, None, None, Vec::new(), Vec::new()).status,
            crate::domain::SessionStatus::InProgress
        );
    }

    #[tokio::test]
    async fn replay_folds_approval_rows_and_never_revives_a_settled_action() {
        let store: Arc<dyn crate::store::SwarmStore> =
            Arc::new(crate::store::MemorySwarmStore::new());
        let row = crate::store::SwarmSessionRow {
            logical_id: "agent-replay".to_owned(),
            root_session_id: "0192f0c5-0000-7000-8000-000000000003".to_owned(),
            actor_key: "agent/agent-replay".to_owned(),
            cwd: "/tmp".to_owned(),
            state: SessionState::Running,
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            environment: crate::domain::EnvironmentRef::none(),
            metadata: Default::default(),
            prompt_cache_options: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
            last_item_seq: 0,
        };
        store
            .swarm_upsert_session(row.clone())
            .await
            .expect("session row");
        for (seq, payload) in [
            (
                1,
                serde_json::json!({
                    "type": "mcp_approval_request",
                    "state": "pending",
                    "requestId": "appr_1",
                    "turnId": "turn_1",
                    "serverLabel": "server-a",
                    "name": "search",
                    "arguments": {},
                }),
            ),
            (
                2,
                serde_json::json!({
                    "type": "mcp_approval_request",
                    "state": "settled",
                    "requestId": "appr_1",
                    "decision": "deny",
                    "reason": "answered",
                }),
            ),
        ] {
            store
                .swarm_append_item(crate::store::SwarmItemRow {
                    logical_id: "agent-replay".to_owned(),
                    seq,
                    item_id: format!("itim_approval_{seq}"),
                    kind: crate::domain::ItemKind::Approval,
                    source: crate::domain::ItemSource::root(),
                    payload,
                    created_at: "2026-01-01T00:00:00Z".to_owned(),
                    truncated: false,
                })
                .await
                .expect("item");
        }
        let events = replay_backlog(&*store, &row, EventCursor::after(0), true)
            .await
            .expect("replay");
        let snapshots: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Official(official)
                    if official.event_type() == "agent.session.requires_action" =>
                {
                    match official {
                        crate::domain::OfficialEvent::RequiresAction { event_id, session } => {
                            Some((event_id.clone(), session.required_actions.clone()))
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .collect();
        assert_eq!(snapshots.len(), 2);
        assert_eq!(snapshots[0].0, "evt_item_1_requires_action");
        assert_eq!(snapshots[0].1.len(), 1);
        assert_eq!(snapshots[0].1[0]["request_id"], "appr_1");
        assert_eq!(snapshots[0].1[0]["turn_id"], "turn_1");
        assert_eq!(snapshots[0].1[0]["request"]["type"], "mcp_tool_call");
        assert_eq!(snapshots[0].1[0]["request"]["server_label"], "server-a");
        assert_eq!(snapshots[0].1[0]["request"]["name"], "search");
        // The settlement row republishes an empty set: the action is gone and
        // cannot be revived by replaying its opening row.
        assert_eq!(snapshots[1].0, "evt_item_2_requires_action");
        assert!(snapshots[1].1.is_empty());
    }

    fn orphan_row(logical_id: &str) -> crate::store::SwarmSessionRow {
        crate::store::SwarmSessionRow {
            logical_id: logical_id.to_owned(),
            root_session_id: "0192f0c5-0000-7000-8000-00000000000a".to_owned(),
            actor_key: format!("agent/{logical_id}"),
            cwd: "/tmp".to_owned(),
            state: SessionState::Idle,
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            environment: crate::domain::EnvironmentRef::none(),
            metadata: Default::default(),
            prompt_cache_options: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
            last_item_seq: 0,
        }
    }

    async fn append_pending_approval(store: &dyn crate::store::SwarmStore, logical_id: &str) {
        store
            .swarm_append_item(crate::store::SwarmItemRow {
                logical_id: logical_id.to_owned(),
                seq: 1,
                item_id: "itim_approval_pending".to_owned(),
                kind: crate::domain::ItemKind::Approval,
                source: crate::domain::ItemSource::root(),
                payload: serde_json::json!({
                    "type": "mcp_approval_request",
                    "state": "pending",
                    "requestId": "appr_orphan",
                    "turnId": "turn_orphan",
                    "turnRequestId": "prompt-orphan",
                    "serverLabel": "server-a",
                    "name": "search",
                    "arguments": {},
                }),
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                truncated: false,
            })
            .await
            .expect("pending item");
    }

    async fn settled_reason(
        store: &dyn crate::store::SwarmStore,
        logical_id: &str,
    ) -> Vec<serde_json::Value> {
        store
            .swarm_items_after(logical_id, 1, 10)
            .await
            .expect("items")
            .into_iter()
            .filter(|item| item.kind == crate::domain::ItemKind::Approval)
            .map(|item| item.payload)
            .collect()
    }

    #[tokio::test]
    async fn recovery_settles_orphan_approvals_and_replay_stops_projecting_them() {
        let store: Arc<dyn crate::store::SwarmStore> =
            Arc::new(crate::store::MemorySwarmStore::new());
        let row = orphan_row("agent-orphan");
        store.swarm_upsert_session(row.clone()).await.expect("row");
        append_pending_approval(store.as_ref(), &row.logical_id).await;

        assert_eq!(
            settle_orphan_approvals(store.as_ref(), &row.logical_id)
                .await
                .expect("settle"),
            1
        );
        let settlements = settled_reason(store.as_ref(), &row.logical_id).await;
        assert_eq!(settlements.len(), 1);
        assert_eq!(settlements[0]["state"], "settled");
        assert_eq!(settlements[0]["reason"], "turn_ended");
        assert!(settlements[0]["decision"].is_null());

        // Idempotent: the settlement row is the new fold fact.
        assert_eq!(
            settle_orphan_approvals(store.as_ref(), &row.logical_id)
                .await
                .expect("second settle"),
            0
        );

        let events = replay_backlog(&*store, &row, EventCursor::after(0), false)
            .await
            .expect("replay");
        let projected: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::Official(official)
                    if official.event_type() == "agent.session.requires_action" =>
                {
                    match official {
                        crate::domain::OfficialEvent::RequiresAction { session, .. } => {
                            Some(session.required_actions.clone())
                        }
                        _ => None,
                    }
                }
                _ => None,
            })
            .collect();
        assert_eq!(projected.len(), 2);
        assert_eq!(projected[0].len(), 1);
        assert!(projected.last().expect("last snapshot").is_empty());
    }

    #[tokio::test]
    async fn recovery_marks_orphan_approvals_actor_lost_while_the_turn_is_open() {
        let store: Arc<dyn crate::store::SwarmStore> =
            Arc::new(crate::store::MemorySwarmStore::new());
        let row = orphan_row("agent-orphan-open");
        store.swarm_upsert_session(row.clone()).await.expect("row");
        store
            .swarm_upsert_turn(crate::store::SwarmTurnRow {
                logical_id: row.logical_id.clone(),
                turn_id: "turn_orphan".to_owned(),
                status: TurnStatus::InProgress,
                created_at: 1,
                started_at: Some(1),
                completed_at: None,
                error: None,
                usage: None,
                subagent_id: None,
            })
            .await
            .expect("open turn");
        append_pending_approval(store.as_ref(), &row.logical_id).await;

        assert_eq!(
            settle_orphan_approvals(store.as_ref(), &row.logical_id)
                .await
                .expect("settle"),
            1
        );
        let settlements = settled_reason(store.as_ref(), &row.logical_id).await;
        assert_eq!(settlements[0]["reason"], "actor_lost");
    }
}
