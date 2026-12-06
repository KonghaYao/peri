use super::*;

impl ItemLog {
    /// Persist one accepted user input as a single-frame `message` item.
    ///
    /// The gateway records the input when the `swarm_inputs` receipt is
    /// inserted; the host's `user_message_chunk` echo is dropped by the
    /// projection, so this is the only user frame in the log. `inputId` keys
    /// the item identity (`itim_input_<inputId>`), while `seq` remains the
    /// ordering cursor. The frame deliberately has no `complete` flag: it is
    /// not part of an assistant delta stream and must not terminate a replay.
    pub async fn record_user_input(
        &self,
        input_id: Option<&str>,
        text: &str,
    ) -> Result<(u64, String), SwarmError> {
        let mut payload = json!({ "role": "user", "text": text });
        if let Some(input_id) = input_id {
            payload["inputId"] = json!(input_id);
        }
        let item_id = input_id
            .map(|input_id| format!("itim_input_{input_id}"))
            .unwrap_or_else(ItemView::new_item_id);
        let seq = self
            .append_starting_item(
                ProjectedItem {
                    kind: ItemKind::Message,
                    source: ItemSource::root(),
                    payload,
                },
                Some(item_id.clone()),
            )
            .await?;
        Ok((seq, item_id))
    }

    pub async fn begin_turn(&self, request_id: &str, turn_id: &str) -> Result<(), SwarmError> {
        let started_at = unix_now();
        let (created, added) = {
            let mut state = self.state.lock();
            if state.active.is_some() {
                return Err(SwarmError::turn_in_progress());
            }
            state.active = Some(request_id.to_owned());
            let (created, added) = match state.turn_id.clone() {
                Some(open) if open == turn_id => {
                    // The accepted user item opened this turn; publish its
                    // frames now that execution starts.
                    match state.pending_user_item.clone() {
                        Some(pending) => {
                            let created_at = state.turn_created_at.unwrap_or(pending.created_at);
                            (
                                Some(OfficialEvent::turn_created(
                                    &self.logical_id,
                                    turn_id,
                                    OfficialTurn::new(
                                        &self.logical_id,
                                        turn_id,
                                        TurnStatus::InProgress,
                                        created_at,
                                        None,
                                    ),
                                )),
                                Some(OfficialEvent::turn_item_added(
                                    pending.seq,
                                    &self.logical_id,
                                    turn_id,
                                    OfficialMessageItem::user(
                                        &pending.item_id,
                                        turn_id,
                                        &pending.text,
                                    ),
                                )),
                            )
                        }
                        None => (None, None),
                    }
                }
                open => {
                    if let Some(stale) = open {
                        tracing::warn!(
                            logical_id = %self.logical_id,
                            stale_turn = stale,
                            turn_id,
                            "opening a turn while a previously announced turn was never closed"
                        );
                    }
                    let created_at = unix_now();
                    state.turn_id = Some(turn_id.to_owned());
                    state.turn_created_at = Some(created_at);
                    state.pending_user_item = None;
                    (
                        Some(OfficialEvent::turn_created(
                            &self.logical_id,
                            turn_id,
                            OfficialTurn::new(
                                &self.logical_id,
                                turn_id,
                                TurnStatus::InProgress,
                                created_at,
                                None,
                            ),
                        )),
                        None,
                    )
                }
            };
            state.generation = None;
            state.failure = None;
            state.streams.clear();
            // Output indexes belong to one turn and restart with its streams.
            state.next_output_index = 0;
            // `stream_order` and `closed` are not reset: the order only needs to
            // be monotonic, and a late chunk from a flushed stream of the
            // previous turn must stay rejected instead of opening a stream the
            // new turn would later flush.
            // `steer_generation` keeps counting across turns: a late rollback
            // from the previous turn must not match this turn's first steer.
            state.outstanding_steers.clear();
            state.continuation = None;
            state.suppressed_terminal = None;
            state.turn_usage = TurnUsage::default();
            state.turn_started_at = Some(started_at);
            state.turn_span = Some(tracing::info_span!(
                target: crate::telemetry::TURN_SPAN_TARGET,
                "peri_swarm.turn",
                session_id = %self.logical_id,
                request_id = request_id,
                turn_id = turn_id,
                status = tracing::field::Empty,
            ));
            (created, added)
        };
        let created_at = self.state.lock().turn_created_at.unwrap_or(started_at);
        if let Err(error) = self.set_session_state(SessionState::Running, None).await {
            let mut state = self.state.lock();
            state.active = None;
            end_turn_span(&mut state, "failed");
            return Err(error);
        }
        // The turn is durable before its first frame: a client can never see
        // `turn.created` for a turn that `turns.retrieve` does not know.
        if let Err(error) = self
            .store
            .swarm_upsert_turn(SwarmTurnRow {
                logical_id: self.logical_id.clone(),
                turn_id: turn_id.to_owned(),
                status: TurnStatus::InProgress,
                created_at,
                started_at: Some(started_at),
                completed_at: None,
                error: None,
                usage: None,
                subagent_id: None,
            })
            .await
        {
            // No frame was published yet. Return the session to `idle` so the
            // persisted `running` row does not outlive a turn nobody can close;
            // the caller abandons the pending turn.
            {
                let mut state = self.state.lock();
                state.active = None;
                end_turn_span(&mut state, "failed");
            }
            self.update_state_quiet(SessionState::Idle).await;
            return Err(store_failure("upsert_turn", error));
        }
        if let Some(event) = created {
            // The session enters `in_progress` before its first turn is
            // announced; the SDK observes the same order on replay.
            if let Some(session) = self.official_session(SessionStatus::InProgress, None).await {
                self.broadcast(StreamEvent::Official(OfficialEvent::session_in_progress(
                    turn_id, session,
                )));
            }
            self.broadcast(StreamEvent::Official(event));
            self.broadcast(StreamEvent::Official(OfficialEvent::turn_in_progress(
                &self.logical_id,
                turn_id,
                OfficialTurn::new(
                    &self.logical_id,
                    turn_id,
                    TurnStatus::InProgress,
                    created_at,
                    None,
                ),
            )));
        }
        if let Some(event) = added {
            self.broadcast(StreamEvent::Official(event));
        }
        {
            let mut state = self.state.lock();
            state.pending_user_item = None;
        }
        self.broadcast(StreamEvent::Turn(TurnEvent::started(request_id, turn_id)));
        // Publish after the terminal-safe state is visible: `wait_turn_closed`
        // subscribes to this watch, and a stale `None` would let a caller treat
        // the still-open turn as already closed (a steer's `cancelled` attempt
        // terminal must not close it before the queued run takes over).
        self.active_watch.send_replace(Some(request_id.to_owned()));
        Ok(())
    }

    /// Whether a turn is open or accepted-but-not-yet-started.
    #[must_use]
    pub fn has_open_turn(&self) -> bool {
        self.state.lock().turn_id.is_some()
    }

    /// Drop a pending turn whose execution never started.
    ///
    /// No turn row and no official frame exist for it (both wait for
    /// [`Self::begin_turn`]), so the stream simply never learns about that turn;
    /// the persisted user item stays readable from `/items`.
    pub fn abandon_pending_turn(&self, turn_id: &str) {
        let mut state = self.state.lock();
        if state.active.is_none() && state.turn_id.as_deref() == Some(turn_id) {
            state.turn_id = None;
            state.turn_created_at = None;
            state.turn_started_at = None;
            state.turn_usage = TurnUsage::default();
            state.pending_user_item = None;
        }
    }

    pub(in crate::actor) async fn interrupt_turn(
        &self,
        request_id: &str,
        turn_id: &str,
    ) -> Result<(), SwarmError> {
        const MESSAGE: &str = "the turn was interrupted before it reached a terminal";
        let (created_at, started_at) = {
            let state = self.state.lock();
            (state.turn_created_at, state.turn_started_at)
        };
        self.finish_turn_inner(
            request_id,
            TurnOutcome::Failed {
                code: -32603,
                message: MESSAGE.to_owned(),
            },
            None,
            None,
            true,
        )
        .await;

        // 被丢弃的 future 可能已经取走内存 turn，但尚未来得及写终态。
        let _terminal = self.turn_terminal.lock().await;
        let stored = self
            .store
            .swarm_get_turn(&self.logical_id, turn_id)
            .await
            .map_err(|error| store_failure("get_turn", error))?;
        let state = match stored {
            Some(row) if !row.status.is_open() => match row.status {
                TurnStatus::Failed => SessionState::Failed,
                _ => SessionState::Idle,
            },
            row => {
                let completed_at = unix_now();
                self.persist_terminal_turn(TerminalTurnRow {
                    turn_id: turn_id.to_owned(),
                    status: TurnStatus::Failed,
                    created_at: row
                        .as_ref()
                        .map(|row| row.created_at)
                        .or(created_at)
                        .unwrap_or(completed_at),
                    started_at: row.and_then(|row| row.started_at).or(started_at),
                    completed_at,
                    error: Some(json!({"code": "internal_error", "message": MESSAGE})),
                    usage: None,
                })
                .await
                .map_err(|error| store_failure("upsert_turn", error))?;
                SessionState::Failed
            }
        };
        self.abandon_pending_turn(turn_id);
        self.set_session_state(state, None).await?;
        self.active_watch.send_if_modified(|active| {
            if active.as_deref() != Some(request_id) {
                return false;
            }
            *active = None;
            true
        });
        Ok(())
    }

    /// Close a gateway turn: flush streamed text, then publish the terminal.
    ///
    /// Idempotent: a terminal for a turn that is no longer active (late
    /// `peri/agent_event_done`, or the prompt response after an early cancel)
    /// is a no-op, so a cancel bound to turn N can never terminate turn N+1.
    ///
    /// If a steer takes over during `settle`, keep the full `outcome` for a
    /// failed handoff instead of closing the turn immediately.
    pub async fn finish_turn(&self, request_id: &str, outcome: TurnOutcome) {
        self.finish_turn_observed(request_id, outcome, None, None)
            .await;
    }

    /// Close the turn whose terminal was observed under `request_id`, unless a
    /// steer that is still unresolved owns it.
    ///
    /// `expected_max_unresolved` is the [`LogState::max_unresolved`] the caller
    /// based its decision on; `None` means the caller decided unconditionally (a
    /// timeout or a lost terminal). `source` names the continuation run that
    /// produced `outcome` (`None` for the prompt attempt) and is only stored
    /// when the terminal is deferred.
    ///
    /// When the caller decided from an observation (`Some`), `source` must
    /// still own the turn when the close actually happens: the caller's decision
    /// and this method are separate critical sections, and a run adopted in
    /// between claims the generation the caller's expected value counted. The
    /// unresolved maximum then falls back to what the caller saw while a new
    /// continuation owns the turn, so closing would end that run's turn with a
    /// superseded terminal.
    ///
    /// That owner check runs once, immediately before the turn is cleared: the
    /// decision value and the snapshot come from separate earlier critical
    /// sections, so the close is the only place where ownership is still
    /// current. The entry block does not repeat it — one rule, one maintenance
    /// location.
    pub(super) async fn finish_turn_observed(
        &self,
        request_id: &str,
        outcome: TurnOutcome,
        expected_max_unresolved: Option<u64>,
        source: Option<&str>,
    ) {
        self.finish_turn_inner(request_id, outcome, expected_max_unresolved, source, false)
            .await;
    }

    async fn finish_turn_inner(
        &self,
        request_id: &str,
        outcome: TurnOutcome,
        expected_max_unresolved: Option<u64>,
        source: Option<&str>,
        interrupted: bool,
    ) {
        let snapshot = {
            let mut state = self.state.lock();
            if state.active.as_deref() != Some(request_id) {
                return;
            }
            // A steer that is still unresolved owns the turn; keep the terminal
            // for a failed handoff instead of closing it. The token is the
            // maximum unresolved generation, not the counter: a steer noted and
            // rolled back before this closer wakes up leaves nothing unresolved,
            // and deferring on it would leave the turn to a safety net that only
            // fires minutes later.
            let snapshot = (
                state.max_unresolved(),
                state
                    .continuation
                    .as_ref()
                    .map(|run| run.request_id.clone()),
            );
            if expected_max_unresolved.is_some_and(|expected| snapshot.0 > expected) {
                state.suppress_terminal(request_id, outcome, source);
                return;
            }
            snapshot
        };
        // Notifications and JSON-RPC responses leave the host on the same
        // transport but are dispatched to the reader and the request router
        // separately; wait for the reader to go quiet so the completion item
        // carries the whole message rather than the text seen so far.
        if !interrupted {
            self.settle().await;
        }
        let _terminal = self.turn_terminal.lock().await;
        let (streams, failure, turn_id, turn_span) = {
            let mut state = self.state.lock();
            if state.active.as_deref() != Some(request_id) {
                return;
            }
            // Same rule after settle: only a steer that still owns the turn when
            // the closer wakes up keeps its duty. A steer noted and rolled back
            // during `settle` leaves the maximum at its snapshot, so this closer
            // closes the turn now.
            //
            // A continuation adopted during `settle` claims its generation out
            // of the unresolved set, so the maximum can fall back to the
            // snapshot even though a queued run now owns the turn: the
            // continuation identity is part of the snapshot for that reason.
            //
            // The owner check lives only here, immediately before the close: the
            // decision value and the snapshot come from earlier critical
            // sections, so this is the last point where the terminal's source can
            // still be compared with a live owner. A run adopted between them
            // claims the generation the caller's `expected` counted, so the
            // maximum falls back to the caller's value and the entry snapshot
            // already carries the new continuation — the two snapshot comparisons
            // then see no change, and only the owner check still catches the
            // superseded terminal. An unconditional closer (`None`) skips the
            // check: a timeout or lost terminal must still close the turn.
            let unresolved = state.max_unresolved();
            let continuation = state
                .continuation
                .as_ref()
                .map(|run| run.request_id.as_str());
            let superseded = !interrupted
                && ((expected_max_unresolved.is_some() && !state.terminal_owner_matches(source))
                    || unresolved > snapshot.0
                    || continuation != snapshot.1.as_deref());
            if superseded {
                state.suppress_terminal(request_id, outcome, source);
                return;
            }
            state.active = None;
            state.generation = None;
            state.outstanding_steers.clear();
            state.continuation = None;
            state.suppressed_terminal = None;
            let streams = std::mem::take(&mut state.streams);
            // Same critical section as the take: a chunk that arrives after this
            // point sees its key closed and is dropped, so it can neither extend
            // the flushed row nor open a stream for the next turn.
            state.closed.extend(streams.keys().cloned());
            let turn_id = state.turn_id.clone();
            let turn_span = state.turn_span.take();
            (streams, state.failure.take(), turn_id, turn_span)
        };
        // Approvals owned by this turn can no longer be answered: the prompt
        // attempt (and its ACP waiter) is gone. Persist the settlement and
        // publish the empty snapshot before the turn terminal, so a reconnecting
        // client never believes a dead approval is still pending. A store
        // failure is logged: the turn terminal still has to be published, and
        // the durable pending row is settled again by actor recovery.
        if let Err(error) = self.settle_turn_approvals(request_id).await {
            tracing::warn!(
                logical_id = %self.logical_id,
                request_id,
                error = %error,
                "swarm turn-ended approval settlement was not persisted"
            );
        }
        // The turn identity stays set while completion items are flushed: their
        // `turn.item.added` frames belong to this turn.
        let flush_failed = self
            .flush_streams(streams, turn_id.as_deref())
            .await
            .is_err();
        let (turn_id, created_at, started_at, usage) = {
            let mut state = self.state.lock();
            (
                state.turn_id.take(),
                state.turn_created_at.take(),
                state.turn_started_at.take(),
                // Take the accumulator with the turn identity: a usage frame
                // that arrives after this point belongs to no open turn.
                std::mem::take(&mut state.turn_usage).to_json(),
            )
        };
        self.state.lock().pending_user_item = None;
        let Some(turn_id) = turn_id else {
            // Unreachable by construction: `begin_turn` always records the
            // turn id it was given. Neither custom nor official frames can name
            // a turn, so do not fabricate one.
            tracing::error!(
                logical_id = %self.logical_id,
                request_id,
                "swarm turn closed without a recorded turn id"
            );
            if let Some(span) = turn_span {
                span.record("status", "failed");
                drop(span);
            }
            self.active_watch.send_replace(None);
            return;
        };
        // A completion flush that persisted no row cannot end a normal
        // `turn.completed`: the client would see a successful turn with no
        // text. Committed groups were already broadcast; the turn now reports
        // the failure. A turn that was already failing keeps its own
        // code/message (the flush error was logged by `log_append_failure`).
        //
        // A cancelled turn is the exception: the user's cancel is the outcome,
        // and losing the text does not turn it into a failure. It keeps
        // `turn.completed(status="cancelled")`/`TurnStatus::Cancelled` and the
        // session still returns to idle; only the log records the lost row.
        let outcome = match outcome {
            TurnOutcome::Completed(stop_reason) if flush_failed && stop_reason != "cancelled" => {
                TurnOutcome::Failed {
                    code: -32603,
                    message: "the turn's assistant output was not persisted".to_owned(),
                }
            }
            outcome => outcome,
        };
        let turn_status = match &outcome {
            TurnOutcome::Completed(stop_reason) if stop_reason == "cancelled" => "cancelled",
            TurnOutcome::Completed(_) => "completed",
            TurnOutcome::Failed { .. } => "failed",
        };
        match outcome {
            TurnOutcome::Completed(stop_reason) => {
                let completed_at = unix_now();
                // A host-side cancel is still a `turn.completed` frame, but the
                // official `Turn.status` carries `cancelled`; persisting
                // `completed` would make `turns.retrieve` disagree with the
                // official status vocabulary (`turns.d.ts`).
                let status = if stop_reason == "cancelled" {
                    TurnStatus::Cancelled
                } else {
                    TurnStatus::Completed
                };
                if let Err(error) = self
                    .persist_terminal_turn(TerminalTurnRow {
                        turn_id: turn_id.clone(),
                        status,
                        created_at: created_at.unwrap_or(completed_at),
                        started_at,
                        completed_at,
                        error: None,
                        usage: usage.clone(),
                    })
                    .await
                {
                    tracing::warn!(
                        logical_id = %self.logical_id,
                        turn_id,
                        error = %error,
                        "swarm completed turn row was not persisted"
                    );
                }
                self.update_state_quiet(SessionState::Idle).await;
                self.broadcast(StreamEvent::Turn(TurnEvent::completed(
                    request_id,
                    &turn_id,
                    stop_reason,
                )));
                self.broadcast(StreamEvent::Official(OfficialEvent::turn_completed(
                    &self.logical_id,
                    &turn_id,
                    OfficialTurn::new(
                        &self.logical_id,
                        &turn_id,
                        status,
                        created_at.unwrap_or(completed_at),
                        Some(completed_at),
                    )
                    // Same object the row now holds: the live terminal and a
                    // later `turns.retrieve` never disagree about usage.
                    .with_usage(usage.clone()),
                )));
                // Immediately after the terminal: the SDK's `TurnState` only
                // treats `agent.session.idle` as terminal after it observed the
                // matching `turn.completed`.
                if let Some(session) = self.official_session(SessionStatus::Idle, None).await {
                    self.broadcast(StreamEvent::Official(OfficialEvent::session_idle(
                        &turn_id, session,
                    )));
                }
            }
            TurnOutcome::Failed { code, message } => {
                let message = failure.unwrap_or(message);
                let completed_at = unix_now();
                if let Err(error) = self
                    .persist_terminal_turn(TerminalTurnRow {
                        turn_id: turn_id.clone(),
                        status: TurnStatus::Failed,
                        created_at: created_at.unwrap_or(completed_at),
                        started_at,
                        completed_at,
                        error: Some(json!({
                            "code": "internal_error",
                            "message": message,
                        })),
                        usage: usage.clone(),
                    })
                    .await
                {
                    tracing::warn!(
                        logical_id = %self.logical_id,
                        turn_id,
                        error = %error,
                        "swarm failed turn row was not persisted"
                    );
                }
                self.update_state_quiet(SessionState::Failed).await;
                self.broadcast(StreamEvent::Turn(TurnEvent::failed(
                    request_id,
                    &turn_id,
                    code,
                    message.clone(),
                )));
                self.broadcast(StreamEvent::Official(OfficialEvent::turn_failed(
                    &self.logical_id,
                    &turn_id,
                    OfficialTurn::new(
                        &self.logical_id,
                        &turn_id,
                        TurnStatus::Failed,
                        created_at.unwrap_or(completed_at),
                        Some(completed_at),
                    )
                    // The failure text is now persisted on the turn row; the
                    // live frame and a later `turns.retrieve` agree.
                    .with_error(Some(message.clone()))
                    .with_usage(usage.clone()),
                )));
                self.broadcast(StreamEvent::Official(OfficialEvent::error(
                    &turn_id,
                    &self.logical_id,
                    &message,
                )));
                if let Some(session) = self
                    .official_session(SessionStatus::Failed, Some(message))
                    .await
                {
                    self.broadcast(StreamEvent::Official(OfficialEvent::session_failed(
                        &turn_id, session,
                    )));
                }
            }
        }
        if let Some(span) = turn_span {
            span.record("status", turn_status);
            drop(span);
        }
        // Wake `wait_turn_closed` only after the terminal is out, so a caller
        // that returns from the prompt observes a fully closed turn.
        self.active_watch.send_replace(None);
    }

    /// Persist one terminal turn row, keeping the opening `created_at`.
    ///
    /// `usage` is the turn's accumulated usage; `None` means the turn observed
    /// no usage fact and the store keeps whatever an earlier write stored.
    pub(super) async fn persist_terminal_turn(
        &self,
        turn: TerminalTurnRow,
    ) -> Result<(), crate::store::StoreError> {
        self.store
            .swarm_upsert_turn(SwarmTurnRow {
                logical_id: self.logical_id.clone(),
                turn_id: turn.turn_id,
                status: turn.status,
                created_at: turn.created_at,
                started_at: turn.started_at,
                completed_at: Some(turn.completed_at),
                error: turn.error,
                usage: turn.usage,
                subagent_id: None,
            })
            .await
    }
    /// Official session snapshot for a live `agent.session.*` frame.
    ///
    /// The snapshot is the persisted row itself (`SwarmSessionRow::agent_resource`),
    /// so a saved-agent session keeps its frozen `agent` and MCP tools even when
    /// the registry changed or the definition was deleted. A missing or
    /// unreadable row yields `None` instead of fabricating a `root` projection:
    /// callers keep the turn terminal (and any error frame) and simply omit this
    /// snapshot.
    #[must_use]
    pub(super) async fn official_session(
        &self,
        status: SessionStatus,
        error: Option<String>,
    ) -> Option<OfficialSession> {
        let required_actions = self.required_actions();
        let row = match self.store.swarm_get_session(&self.logical_id).await {
            Ok(Some(row)) => row,
            Ok(None) => {
                tracing::warn!(
                    logical_id = %self.logical_id,
                    "swarm session row was not readable for the official session frame"
                );
                return None;
            }
            Err(read_error) => {
                tracing::warn!(
                    logical_id = %self.logical_id,
                    error = %read_error,
                    "swarm session row was not readable for the official session frame"
                );
                return None;
            }
        };
        let vault_ids =
            crate::service::session_vaults::public_mount(self.store.as_ref(), &row).await;
        Some(
            OfficialSession::new(
                &self.logical_id,
                status,
                unix_from_rfc3339(&row.created_at),
                unix_from_rfc3339(&row.last_activity_at),
                error,
                None,
                None,
            )
            .with_agent(row.agent_resource())
            .with_environment(row.environment.normalized())
            .with_required_actions(required_actions)
            .with_metadata(row.metadata)
            .with_prompt_cache_options(row.prompt_cache_options)
            .with_vault_ids(vault_ids),
        )
    }
}
