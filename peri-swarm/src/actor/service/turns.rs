//! 输入收据、turn 准入和 ACP 派发。

use super::*;

/// `turn.error` of a reserved turn whose runner could not start. The receipt
/// moves to `failed` at the same time, so the input is never reported as
/// handed off.
const TURN_NOT_STARTED_MESSAGE: &str = "the turn was accepted but could not start";

/// Bounded attempts for the 202's turn reservation. The receipt and user item
/// were just written, so a failure here is a transient store fault; retrying
/// keeps the "queued row before 202" promise.
const TURN_RESERVATION_ATTEMPTS: u32 = 3;
const TURN_RESERVATION_BACKOFF: Duration = Duration::from_millis(50);

impl AcpSwarmService {
    pub(super) async fn existing_input(
        store: &dyn SwarmStore,
        logical_id: &LogicalId,
        submission: &InputSubmission,
        fingerprint: &str,
    ) -> Result<Option<AcceptedInput>, SwarmError> {
        let input_id = &submission.input_id;
        let Some(existing) = store
            .swarm_get_input(logical_id.as_str(), input_id)
            .await
            .map_err(|error| store_failure("get_input", error))?
        else {
            return Ok(None);
        };
        if existing.fingerprint != fingerprint {
            return Err(SwarmError::input_conflict(input_id));
        }
        if existing.state == InputState::Failed {
            return Err(Self::failed_input_replay(input_id));
        }
        let outcome =
            Self::input_outcome(store, logical_id, submission, Disposition::Existing).await?;
        Ok(Some(AcceptedInput::settled(outcome)))
    }

    /// `503` for a same-key replay of a receipt whose turn never ran.
    ///
    /// The receipt is the only public fact of an input. Answering `202 existing`
    /// would claim acceptance a second time although no turn row exists (or a
    /// failed one does), so a caller that lost the first `503` could never learn
    /// that this key is spent.
    fn failed_input_replay(input_id: &str) -> SwarmError {
        SwarmError::new(
            ErrorKind::Unavailable,
            ErrorCode::QueueUnavailable,
            "the input was recorded as failed when its turn could not be reserved or started; resubmit it with a new key",
        )
        .with_details(json!({
            "operation": "replay_failed_input",
            "inputId": input_id,
            "receipt": "failed",
        }))
    }

    pub(super) async fn put_input(
        store: &dyn SwarmStore,
        logical_id: &LogicalId,
        submission: &InputSubmission,
        fingerprint: &str,
        vault: Option<&VaultLive>,
    ) -> Result<(Disposition, Option<Arc<VaultHold>>), SwarmError> {
        let receipt = SwarmInputRow {
            logical_id: logical_id.as_str().to_owned(),
            input_id: submission.input_id.clone(),
            fingerprint: fingerprint.to_owned(),
            state: InputState::Accepted,
            created_at: peri_time::now_utc_rfc3339(),
        };
        let (put, hold) = if let Some(live) = vault {
            live.admit(store, receipt).await?
        } else {
            let put = store.swarm_put_input(receipt).await.map_err(|error| {
                tracing::warn!(error = %error, "swarm input receipt write failed");
                SwarmError::queue_unavailable("put_input")
            })?;
            (put, None)
        };
        match put {
            InputPut::Inserted => Ok((Disposition::Inserted, hold)),
            InputPut::Existing(existing) if existing.fingerprint != fingerprint => {
                Err(SwarmError::input_conflict(&submission.input_id))
            }
            // A concurrent acceptance may have written the failed receipt after
            // the early idempotency check; never turn it into `202 existing`.
            InputPut::Existing(existing) if existing.state == InputState::Failed => {
                Err(Self::failed_input_replay(&submission.input_id))
            }
            InputPut::Existing(_) => Ok((Disposition::Existing, None)),
        }
    }

    pub(super) async fn input_outcome(
        store: &dyn SwarmStore,
        logical_id: &LogicalId,
        submission: &InputSubmission,
        disposition: Disposition,
    ) -> Result<InputOutcome, SwarmError> {
        Ok(InputOutcome::new(
            submission.input_id.clone(),
            disposition,
            submission.mode,
            Self::last_seq_in(store, logical_id).await?,
        ))
    }

    /// Persist the queued turn reservation that backs the `202`.
    ///
    /// The row is keyed by the same `(logicalId, turn_input_<inputId>)` that
    /// [`Self::run_turn`] later opens, so `begin_turn` reuses it (one row, not
    /// two). A crash before execution therefore leaves a visible `queued` row
    /// that recovery settles as `failed`, instead of an accepted input with no
    /// trace at all (#731).
    pub(super) async fn reserve_turn(
        &self,
        runtime: &SessionRuntime,
        input_id: &str,
        turn_id: &str,
    ) -> Result<(), SwarmError> {
        let row = SwarmTurnRow {
            logical_id: runtime.log.logical_id().to_owned(),
            turn_id: turn_id.to_owned(),
            status: crate::domain::TurnStatus::Queued,
            created_at: runtime
                .log
                .pending_turn_created_at()
                .unwrap_or_else(crate::domain::official::unix_now),
            started_at: None,
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        };
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.store.swarm_upsert_turn(row.clone()).await {
                Ok(()) => return Ok(()),
                Err(error) if attempt < TURN_RESERVATION_ATTEMPTS => {
                    tracing::warn!(
                        event = "swarm_turn_reservation_retry",
                        logical_id = row.logical_id,
                        input_id,
                        turn_id,
                        attempt,
                        error = %error,
                        "swarm turn reservation failed; retrying"
                    );
                    tokio::time::sleep(TURN_RESERVATION_BACKOFF * attempt).await;
                }
                Err(error) => {
                    tracing::error!(
                        event = "swarm_turn_reservation_failed",
                        logical_id = row.logical_id,
                        input_id,
                        turn_id,
                        attempts = TURN_RESERVATION_ATTEMPTS,
                        error = %error,
                        "swarm turn reservation could not be persisted; the input is recorded as failed"
                    );
                    runtime.log.abandon_pending_turn(turn_id);
                    self.note_input_state(runtime, Some(input_id), InputState::Failed)
                        .await;
                    return Err(SwarmError::new(
                        ErrorKind::Unavailable,
                        ErrorCode::QueueUnavailable,
                        "the turn reservation could not be persisted; this input is recorded as failed and must be resubmitted with a new key",
                    )
                    .with_details(json!({
                        "operation": "reserve_turn",
                        "inputId": input_id,
                        "receipt": "failed",
                    })));
                }
            }
        }
    }

    /// Advance one receipt, logging a store failure instead of failing the turn.
    ///
    /// The turn row is the authoritative execution fact; a receipt projection
    /// that could not follow must not abort a prompt that is otherwise durable.
    async fn note_input_state(
        &self,
        runtime: &SessionRuntime,
        input_id: Option<&str>,
        state: InputState,
    ) {
        let Some(input_id) = input_id else {
            return;
        };
        let logical_id = runtime.log.logical_id();
        match self
            .store
            .swarm_set_input_state(logical_id, input_id, state)
            .await
        {
            Ok(true) => {}
            Ok(false) => tracing::debug!(
                logical_id,
                input_id,
                state = state.as_str(),
                "swarm input receipt disappeared before its state could advance"
            ),
            Err(error) => tracing::warn!(
                logical_id,
                input_id,
                state = state.as_str(),
                error = %error,
                "swarm input receipt state was not persisted"
            ),
        }
    }

    pub(super) async fn run_turn(
        &self,
        runtime: &Arc<SessionRuntime>,
        text: &str,
        turn_id: &str,
        input_id: Option<&str>,
        vault_hold: Option<Arc<VaultHold>>,
    ) -> Result<(), SwarmError> {
        if !runtime.owns_vault_hold(vault_hold.as_deref()) {
            // The hold that acceptance used is gone, so this runner can never
            // start. Close the queued reservation and the receipt here: Vault
            // sessions are skipped by the startup scan and the read-side
            // reconciliation, so nothing else would ever settle them.
            runtime
                .log
                .fail_unstarted_turn(turn_id, TURN_NOT_STARTED_MESSAGE)
                .await;
            self.note_input_state(runtime, input_id, InputState::Failed)
                .await;
            return Err(crate::actor::vault_mount::runtime_unavailable());
        }
        let _vault_hold = vault_hold;
        let request_id = Uuid::now_v7().to_string();
        let started_at = peri_time::now_utc_rfc3339();
        {
            let _admission = runtime.admission.lock().await;
            if runtime.is_running() {
                // Acceptance reserved this turn; a competing owner means it can
                // never start, so close the reservation instead of leaving an
                // open row behind.
                runtime
                    .log
                    .fail_unstarted_turn(turn_id, TURN_NOT_STARTED_MESSAGE)
                    .await;
                self.note_input_state(runtime, input_id, InputState::Failed)
                    .await;
                return Err(SwarmError::turn_in_progress());
            }
            runtime.turn.send_replace(Some(TurnSlot {
                request_id: request_id.clone(),
                started_at,
                steer_holds: Vec::new(),
            }));
        }
        // From here on the lease is the only writer of the slot terminal.
        let mut lease = TurnLease {
            runtime: Arc::clone(runtime),
            request_id: request_id.clone(),
            turn_id: turn_id.to_owned(),
            finished: false,
        };
        if let Err(error) = runtime.log.begin_turn(&request_id, turn_id).await {
            // Execution cannot start, so the reservation written at acceptance
            // must not stay open for a stream that can never terminate it.
            runtime
                .log
                .fail_unstarted_turn(turn_id, TURN_NOT_STARTED_MESSAGE)
                .await;
            self.note_input_state(runtime, input_id, InputState::Failed)
                .await;
            lease.finished = true;
            return Err(error);
        }
        // The receipt now names its execution: later failures belong to the
        // turn terminal, not to the input.
        self.note_input_state(runtime, input_id, InputState::HandedOff)
            .await;
        let result = tokio::select! {
            biased;
            _ = self.actor_stop.cancelled() => {
                runtime.child.close_admission();
                runtime.log.interrupt_turn(&request_id, turn_id).await?;
                Err(SwarmError::upstream_unavailable("turn_interrupted"))
            }
            _ = runtime.wait_vault_loss() => {
                let (error, outcome) = vault_sessions::vault_turn_failure();
                let _ = runtime.child.shutdown().await;
                runtime.log.finish_turn(&request_id, outcome).await;
                Err(error)
            }
            result = async {
                let result = Self::prompt_turn(runtime, text, &request_id).await;
                // prompt 的兜底可能把终态留给 steer；slot 和 actor 保活不能先释放。
                runtime.log.await_turn_closed(&request_id).await;
                result
            } => result,
        };
        lease.finished = true;
        result
    }

    pub(super) async fn prompt_turn(
        runtime: &Arc<SessionRuntime>,
        text: &str,
        request_id: &str,
    ) -> Result<(), SwarmError> {
        match runtime.child.prompt(text, request_id).await {
            Ok(reply) => {
                let steered = runtime.log.steer_pending();
                // A steer cancels this attempt on purpose and the host continues
                // the turn as a queued run; that run owns the terminal now, so
                // the turn slot stays occupied until it reports one.
                if steered
                    && !runtime
                        .log
                        .wait_turn_closed(request_id, STEER_CONTINUATION_TIMEOUT)
                        .await
                {
                    tracing::warn!(
                        logical_id = %runtime.log.logical_id(),
                        request_id = %request_id,
                        "steer continuation reported no terminal; closing the turn"
                    );
                    // A steered attempt that was cancelled reports no stop
                    // reason; leaving the turn open would reject every later
                    // input with `turn_in_progress`, so close it the same way
                    // the unsteered timeout does.
                    let outcome = match reply.stop_reason.clone() {
                        Some(stop_reason) => TurnOutcome::Completed(stop_reason),
                        None => TurnOutcome::Failed {
                            code: -32603,
                            message: "steer continuation reported no terminal".to_owned(),
                        },
                    };
                    // Arm the detached closer before the first
                    // `finish_turn().await`: if `settle` is dropped with this
                    // future, the turn still has a closer. The task waits for a
                    // continuation terminal first and only force-closes after
                    // its grace.
                    arm_deferred_close(runtime, request_id, outcome.clone());
                    runtime.log.finish_turn(request_id, outcome).await;
                } else if !steered {
                    // The prompt reply is **not** the turn terminal:
                    // `peri/agent_event_done`, ingested in item order, is.
                    // Closing on the reply flushed live streams as
                    // `complete:true` while the session's items were still
                    // queued, then discarded the real terminal as late and left
                    // the session `in_progress` forever. Wait for the reader's
                    // terminal; only a lost one trips the safety net.
                    tracing::debug!(
                        logical_id = %runtime.log.logical_id(),
                        request_id = %request_id,
                        stop_reason = ?reply.stop_reason,
                        pending_tasks = reply.pending_tasks,
                        "session/prompt replied; waiting for the turn terminal"
                    );
                    if !runtime
                        .log
                        .wait_turn_closed(request_id, ATTEMPT_REPLY_TERMINAL_TIMEOUT)
                        .await
                    {
                        tracing::warn!(
                            logical_id = %runtime.log.logical_id(),
                            request_id = %request_id,
                            "agent turn reported no terminal"
                        );
                        let outcome = TurnOutcome::Failed {
                            code: -32603,
                            message: "agent turn reported no terminal".to_owned(),
                        };
                        // Arm before the cancellable close, same as the steer
                        // path above.
                        arm_deferred_close(runtime, request_id, outcome.clone());
                        runtime.log.finish_turn(request_id, outcome).await;
                    }
                }
                if reply.pending_tasks > 0 {
                    tracing::debug!(
                        logical_id = %runtime.log.logical_id(),
                        pending_tasks = reply.pending_tasks,
                        "swarm turn finished with pending background tasks"
                    );
                }
                Ok(())
            }
            Err(error) => {
                if runtime.vault.is_some() {
                    let (failure, outcome) = vault_sessions::vault_turn_failure();
                    runtime.log.finish_turn(request_id, outcome).await;
                    return Err(failure);
                }
                let (code, message) = match &error {
                    ChildError::Rpc { code, message } => (*code, message.clone()),
                    ChildError::ProviderUnavailable(_) => (
                        -32603,
                        "no LLM provider is configured for this deployment".to_owned(),
                    ),
                    ChildError::Local(_) => (-32603, "agent runtime failed locally".to_owned()),
                    ChildError::Closed => (-32603, "agent transport is closed".to_owned()),
                };
                let outcome = TurnOutcome::Failed { code, message };
                // Arm before the cancellable close: a steer may defer this
                // terminal, and dropping the prompt future must not drop the
                // only closer of the turn.
                arm_deferred_close(runtime, request_id, outcome.clone());
                runtime.log.finish_turn(request_id, outcome).await;
                Err(child_error(error))
            }
        }
    }

    /// Persist the create's initial input and either run it or defer it.
    ///
    /// The user item is written exactly once in both modes. A deferred turn
    /// carries the `turn_id` derived from that item, so running it later opens
    /// the same turn the synchronous path would and cannot duplicate the input.
    ///
    /// Admission follows [`Self::accept_input`] and happens **before** the user
    /// item is recorded: a running turn, or a turn accepted earlier that has not
    /// started yet, owns the session. Recording the initial input there would
    /// append an opener whose turn can never start (`run_turn` reports
    /// `turn_in_progress`), leaving a stray user item and no terminal on a
    /// streamed create. The in-memory fake answers `409` in the same situation
    /// (`design §4.3`).
    pub(super) async fn accept_initial_input(
        &self,
        runtime: &Arc<SessionRuntime>,
        logical_id: &LogicalId,
        text: &str,
        input_id: Option<&str>,
        defer: bool,
    ) -> Result<Option<PendingTurn>, SwarmError> {
        runtime.ready_for_input().await?;
        let (item_id, vault_hold) = {
            let _admission = runtime.admission.lock().await;
            // Same rule as `accept_input`: a running turn owns the session.
            if runtime.is_running() {
                return Err(SwarmError::turn_in_progress());
            }
            // A turn accepted earlier but not started yet owns it too; a second
            // opener would race its user item into that turn.
            if runtime.log.has_open_turn() {
                return Err(SwarmError::turn_in_progress());
            }
            self.require_current_runtime(logical_id, runtime)?;
            // A vault session without a caller key keeps the internal receipt
            // keyed by its persisted root, so a reattached create replays once.
            let key = input_id.map(str::to_owned).or_else(|| {
                runtime
                    .vault
                    .is_some()
                    .then(|| format!("initial:{}", runtime.child.session_id()))
            });
            match key {
                Some(key) => {
                    let submission = crate::vaults::session::initial_submission(&key, text);
                    let fingerprint = submission.fingerprint();
                    if Self::existing_input(
                        self.store.as_ref(),
                        logical_id,
                        &submission,
                        &fingerprint,
                    )
                    .await?
                    .is_some()
                    {
                        return Ok(None);
                    }
                    let (disposition, hold) = Self::put_input(
                        self.store.as_ref(),
                        logical_id,
                        &submission,
                        &fingerprint,
                        runtime.vault.as_ref(),
                    )
                    .await?;
                    if disposition == Disposition::Existing {
                        return Ok(None);
                    }
                    let (_, item_id) = runtime
                        .log
                        .record_user_input(Some(&submission.input_id), text)
                        .await?;
                    (item_id, hold)
                }
                None => (runtime.log.record_user_input(None, text).await?.1, None),
            }
        };
        let turn_id = turn_id_for_item(&item_id);
        if defer {
            return Ok(Some(PendingTurn {
                logical_id: logical_id.clone(),
                text: text.to_owned(),
                turn_id,
                input_id: input_id.map(str::to_owned),
                vault_hold,
            }));
        }
        self.run_turn(runtime, text, &turn_id, input_id, vault_hold)
            .await?;
        Ok(None)
    }

    /// 在调用方交出的 guard 内检查幂等、预留 generation 并派发。
    /// 返回 `None` 表示 turn 已关闭且没有替换者；由调用方重新准入。
    pub(super) async fn handoff_steer(
        store: &dyn SwarmStore,
        runtime: &SessionRuntime,
        submission: &InputSubmission,
        logical_id: &LogicalId,
        fingerprint: &str,
        admitted_turn: &str,
    ) -> Result<Option<AcceptedInput>, SwarmError> {
        if let Some(accepted) =
            Self::existing_input(store, logical_id, submission, fingerprint).await?
        {
            return Ok(Some(accepted));
        }

        // 先预留，才能阻止被 dispatch 取消的原 attempt 提前关闭 turn。
        let epoch = match runtime.log.note_steer_for(admitted_turn) {
            SteerReservation::Reserved(epoch) => epoch,
            SteerReservation::NoTurn => return Ok(None),
            SteerReservation::OtherTurn => return Err(SwarmError::turn_superseded()),
        };
        let result = Self::persist_and_dispatch_steer(
            store,
            runtime,
            logical_id,
            submission,
            fingerprint,
            admitted_turn,
        )
        .await;
        if !matches!(&result, Ok(outcome) if outcome.disposition == Disposition::Inserted) {
            // 必须在释放 guard 前回滚，避免下一次派发的 run 认领错误的 generation。
            runtime.log.abandon_steer(epoch).await;
        }
        result.map(|outcome| Some(AcceptedInput::settled(outcome)))
    }

    pub(super) async fn persist_and_dispatch_steer(
        store: &dyn SwarmStore,
        runtime: &SessionRuntime,
        logical_id: &LogicalId,
        submission: &InputSubmission,
        fingerprint: &str,
        admitted_turn: &str,
    ) -> Result<InputOutcome, SwarmError> {
        let (disposition, hold) = Self::put_input(
            store,
            logical_id,
            submission,
            fingerprint,
            runtime.vault.as_ref(),
        )
        .await?;
        if disposition != Disposition::Inserted {
            return Self::input_outcome(store, logical_id, submission, disposition).await;
        }
        let text = submission.effective_text();
        runtime
            .log
            .record_user_input(Some(&submission.input_id), &text)
            .await?;
        // 在最后一个可能失败的本地步骤完成后才派发，避免在已派发后回滚。
        let outcome = Self::input_outcome(store, logical_id, submission, disposition).await?;
        Self::dispatch_steer(runtime, submission, &text).await?;
        if let Some(hold) = hold {
            runtime.retain_steer_hold(admitted_turn, hold);
        }
        Ok(outcome)
    }

    /// Enqueue and dispatch one input into the host's user-input queue.
    pub(super) async fn dispatch_steer(
        runtime: &SessionRuntime,
        submission: &InputSubmission,
        text: &str,
    ) -> Result<(), SwarmError> {
        let snapshot = runtime
            .child
            .snapshot()
            .await
            .map_err(|error| queue_unavailable("session/input/snapshot", error))?;
        let generation = snapshot
            .get("generation")
            .and_then(Value::as_str)
            .filter(|generation| !generation.is_empty())
            .ok_or_else(|| SwarmError::queue_unavailable("session/input/snapshot"))?
            .to_owned();
        // `commandId` is the host's idempotency key *per RPC*: enqueue and
        // dispatch must not share it, or dispatch is rejected as IdentityConflict.
        let enqueue_command = Uuid::now_v7().to_string();
        runtime
            .child
            .enqueue_input(&submission.input_id, &generation, &enqueue_command, text)
            .await
            .map_err(|error| queue_unavailable("session/input/enqueue", error))?;
        let dispatch_command = Uuid::now_v7().to_string();
        runtime
            .child
            .dispatch_inputs(
                &generation,
                &dispatch_command,
                std::slice::from_ref(&submission.input_id),
            )
            .await
            .map_err(|error| queue_unavailable("session/input/dispatch", error))?;
        Ok(())
    }

    /// Answer one pending approval (`agent.session.input.mcp_approval_request_result`).
    ///
    /// Settlement is single-shot: the approval registry removes the pending fact
    /// before this returns, so a duplicate, a concurrent loser and an answer from
    /// an older actor generation observe `Settled`/`Unknown` and get a 4xx.
    /// The answer is delivered to the **original** ACP JSON-RPC request; it never
    /// creates or queues a turn.
    pub async fn respond_required_action(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        decision: ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        self.require_row(logical_id).await?;
        let runtime = self
            .sessions
            .lock()
            .get(logical_id.as_str())
            .cloned()
            .ok_or_else(|| SwarmError::required_action_settled(request_id, "actor_lost"))?;
        match runtime
            .log
            .claim_approval(request_id, input_id.clone())
            .await
        {
            ApprovalClaim::Claimed { acp_request_id } => {
                if let Err(error) = runtime
                    .child
                    .respond_permission(&acp_request_id, decision)
                    .await
                {
                    // The reservation is released and the pending action stays
                    // answerable: a 502 must never describe a settled action.
                    runtime.log.release_approval_claim(request_id);
                    tracing::warn!(
                        logical_id = logical_id.as_str(),
                        request_id,
                        error = %error,
                        "swarm approval decision could not reach the host; action remains pending"
                    );
                    return Err(SwarmError::upstream_unavailable("approval_delivery")
                        .with_details(json!({ "requestId": request_id })));
                }
                match runtime
                    .log
                    .complete_approval_claim(request_id, decision, input_id)
                    .await
                {
                    ApprovalCompletion::Completed { receipt } => Ok(receipt),
                    // The turn ended while delivery was in flight: the durable
                    // fact wins and the caller is told it is no longer
                    // answerable instead of receiving a false success.
                    ApprovalCompletion::Settled { reason } => Err(
                        SwarmError::required_action_settled(request_id, reason.as_str()),
                    ),
                    // Delivery reached the host but the durable settlement did
                    // not. Report the storage failure; the claim was released
                    // and the pending fact remains answerable.
                    ApprovalCompletion::Failed { error } => Err(error),
                    ApprovalCompletion::Unknown => {
                        Err(SwarmError::unknown_required_action(request_id))
                    }
                }
            }
            ApprovalClaim::Duplicate { receipt } => Ok(receipt),
            ApprovalClaim::Settled { reason } => Err(SwarmError::required_action_settled(
                request_id,
                reason.as_str(),
            )),
            // The settlement row could not be persisted; the pending fact was
            // not removed and no success receipt may be returned.
            ApprovalClaim::Failed { error } => Err(error),
            // A concurrent answer owns the delivery. Nothing was settled; the
            // next retry observes the real outcome.
            ApprovalClaim::InFlight => Err(SwarmError::required_action_settled(
                request_id,
                "delivering",
            )),
            ApprovalClaim::Unknown => Err(SwarmError::unknown_required_action(request_id)),
        }
    }

    /// Cancel the turn that is running **now** (or the one named by
    /// `expected`), and wait for it to leave the slot.
    ///
    /// `expected = Some(request_id)` makes a stale cancel a no-op: it does not
    /// reach the host and therefore cannot stop a later turn.
    pub async fn cancel_turn(
        &self,
        logical_id: &LogicalId,
        expected: Option<&str>,
    ) -> Result<(), SwarmError> {
        let runtime = self.runtime(logical_id)?;
        let active = {
            let _admission = runtime.admission.lock().await;
            let receiver = runtime.turn.subscribe();
            let Some(slot) = receiver.borrow().clone() else {
                // Nothing is running: a late cancel is accepted as a no-op.
                return Ok(());
            };
            if expected.is_some_and(|expected| expected != slot.request_id) {
                return Ok(());
            }
            runtime
                .child
                .cancel(None)
                .await
                .map_err(|error| queue_unavailable("session/cancel", error))?;
            slot.request_id
        };
        // Wait for *this* turn to leave the slot. A new turn cannot occupy it
        // before that happens, and the predicate also releases us if the slot
        // was already taken by a newer turn.
        let mut receiver = runtime.turn.subscribe();
        let waited = tokio::time::timeout(
            cancel_settle_wait(),
            receiver.wait_for(|slot| {
                slot.as_ref()
                    .map(|slot| slot.request_id.as_str())
                    .is_none_or(|running| running != active.as_str())
            }),
        )
        .await;
        if waited.is_err() {
            tracing::warn!(
                logical_id = logical_id.as_str(),
                request_id = %active,
                "swarm cancel did not observe the turn terminal within the wait bound"
            );
        }
        Ok(())
    }

    /// Remember (or forget) the live turn an accepted cancel may still need to
    /// address on a same-key replay.
    ///
    /// The entry survives only while the target turn holds the slot: once the
    /// host left it, a retry is an `existing` no-op and cannot reach a later
    /// turn. The map is in-memory by design — a new actor has no host to
    /// re-notify.
    pub(super) fn note_cancel_target(&self, logical_id: &LogicalId, input_id: &str, target: &str) {
        let key = (logical_id.as_str().to_owned(), input_id.to_owned());
        let live = self.live_slot_request(logical_id).as_deref() == Some(target);
        let mut cancels = self.accepted_cancels.lock();
        if live {
            cancels.insert(key, target.to_owned());
        } else {
            cancels.remove(&key);
        }
    }

    /// Re-deliver a cancel that was accepted but did not stop its turn.
    ///
    /// Only the turn bound at acceptance is targeted, so a retry cannot cancel
    /// a turn that started afterwards.
    pub(super) async fn redeliver_cancel(
        &self,
        logical_id: &LogicalId,
        input_id: &str,
    ) -> Result<(), SwarmError> {
        let key = (logical_id.as_str().to_owned(), input_id.to_owned());
        let Some(target) = self.accepted_cancels.lock().get(&key).cloned() else {
            return Ok(());
        };
        if self.live_slot_request(logical_id).as_deref() != Some(target.as_str()) {
            self.accepted_cancels.lock().remove(&key);
            return Ok(());
        }
        self.cancel_turn(logical_id, Some(&target))
            .await
            .map_err(cancel_redelivery_failure)?;
        if self.live_slot_request(logical_id).as_deref() != Some(target.as_str()) {
            self.accepted_cancels.lock().remove(&key);
        }
        Ok(())
    }

    /// The request id currently holding the turn slot, if a live runtime has one.
    pub(super) fn live_slot_request(&self, logical_id: &LogicalId) -> Option<String> {
        let runtime = self.sessions.lock().get(logical_id.as_str()).cloned()?;
        let slot = runtime.turn.borrow().clone();
        slot.map(|slot| slot.request_id)
    }
}
