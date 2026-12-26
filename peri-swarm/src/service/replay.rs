//! Backlog replay, cursor resolution and orphan-approval settlement.
//!
//! Child module of `service/mod.rs`: it uses the parent's imports and domain
//! items. The public entry points are re-exported by the parent.

use super::*;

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
    agent: crate::domain::SessionAgentResource,
    environment: crate::domain::EnvironmentRef,
    metadata: BTreeMap<String, String>,
    prompt_cache_options: Option<PromptCacheOptions>,
    vault_ids: Vec<String>,
    session_failed: bool,
    /// The session has a turn open in the live runtime right now.
    live_open_turn: bool,
    persisted: BTreeMap<String, crate::store::SwarmTurnRow>,
}

pub(crate) struct ReplayTurn {
    pub(super) turn_id: String,
    pub(super) created_at: i64,
    /// Unix seconds of the last persisted final assistant frame.
    pub(super) completed_at: Option<i64>,
    /// Assistant completion rows already replayed for this turn. Used when the
    /// persisted payload predates `outputIndex`.
    assistant_outputs: u32,
}

/// Turn identity the replay window starts inside, recovered from history at or
/// before the reconnect cursor.
struct TurnSeed {
    pub(super) turn_id: String,
    pub(super) created_at: i64,
    /// Last assistant final frame of this turn before the cursor, if any. The
    /// window's own rows refine it.
    pub(super) completed_at: Option<i64>,
}

/// A persisted turn whose opener is at or before the reconnect cursor.
pub(crate) struct PreviousTurn {
    pub(super) turn_id: String,
    pub(super) created_at: i64,
    /// Last assistant final frame of this turn at or before the cursor.
    pub(super) completed_at: Option<i64>,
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
pub(crate) enum RowFrame {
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
pub(crate) fn user_opens_turn(has_turn: bool, has_output: bool, persisted_opener: bool) -> bool {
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
pub(crate) fn classify_row(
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
    match item.message_role() {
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
            if item.payload["type"] == crate::domain::elicitation::REQUEST_TYPE {
                open.insert(
                    request_id.to_owned(),
                    crate::domain::elicitation::action(
                        request_id,
                        turn_id,
                        &item.payload["request"],
                    ),
                );
                return;
            }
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
            agent: row.agent_resource(),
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
                let turn_id = &turns[*turn].turn_id;
                if let Some(row) = self.persisted.get(turn_id).filter(|row| {
                    row.started_at.is_none()
                        && matches!(row.status, TurnStatus::Queued | TurnStatus::Cancelled)
                }) {
                    // A queued cancellation has an opener but no execution.
                    out.push(StreamEvent::Official(OfficialEvent::queued_turn_created(
                        &self.logical_id,
                        turn_id,
                        row.created_at,
                    )));
                    self.push_item_added(item, turn_id, text, &mut out);
                    continue;
                }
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
            None,
            None,
        )
        .with_agent(self.agent.clone())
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
        if item.truncated {
            return;
        }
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
        out.extend(
            OfficialEvent::assistant_start(&item.item_id, &self.logical_id, turn_id, output_index)
                .into_iter()
                .map(StreamEvent::Official),
        );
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
        out.extend(
            OfficialEvent::assistant_done(
                item.seq,
                &self.logical_id,
                turn_id,
                &item.item_id,
                output_index,
                text,
                phase,
            )
            .into_iter()
            .map(StreamEvent::Official),
        );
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
                && item.message_role() == Some("user")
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
                    "type": crate::domain::elicitation::request_type(request_id),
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
        match item.message_role() {
            Some("user") => return Some("user"),
            Some("assistant") if item.payload.get("complete") == Some(&json!(true)) => {
                return Some("assistant");
            }
            _ => {}
        }
    }
    None
}

pub(crate) const TURN_LOOKBACK_LIMIT: &str = "turn_lookback_limit";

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
            match view.message_role() {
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
