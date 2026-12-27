//! 输入收据、turn 准入和 ACP 派发。

use super::*;
use crate::domain::TurnStatus;

impl AcpSwarmService {
    pub(super) async fn existing_input(
        store: &dyn SwarmStore,
        logical_id: &LogicalId,
        submission: &InputSubmission,
        fingerprint: &str,
        inflight: &parking_lot::Mutex<std::collections::HashSet<String>>,
    ) -> Result<Option<InputOutcome>, SwarmError> {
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
        if existing.state == InputState::Accepted
            && submission.kind == InputKind::User
            && submission.mode == InputMode::Turn
            && !super::commit::is_inflight(inflight, logical_id.as_str(), input_id)
        {
            // The commit that wrote this receipt is gone (another process or a
            // crash before the item/reservation). D5: never replay it; make the
            // spent key explicit and require a new one.
            let turn_id = crate::domain::turn_id_for_input(input_id);
            match store
                .swarm_get_turn(logical_id.as_str(), &turn_id)
                .await
                .map_err(|error| store_failure("get_turn", error))?
            {
                Some(row) if row.status.is_open() => {}
                Some(row) if row.status == TurnStatus::Failed => {
                    let _ = store
                        .swarm_set_input_state(logical_id.as_str(), input_id, InputState::Failed)
                        .await;
                    return Err(Self::failed_input_replay(input_id));
                }
                Some(_) => {}
                None => {
                    let _ = store
                        .swarm_set_input_state(logical_id.as_str(), input_id, InputState::Failed)
                        .await;
                    return Err(Self::failed_input_replay(input_id));
                }
            }
        }
        let outcome =
            Self::input_outcome(store, logical_id, submission, Disposition::Existing).await?;
        Ok(Some(outcome))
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

    /// Persist the create's initial input through the same commit as
    /// `POST /events`.
    ///
    /// Every first turn gets a receipt: an explicit `initial_input_id` keeps the
    /// caller key, otherwise the internal `initial:<rootSessionId>` key is used
    /// and its `inputId` is not written into the public user item (D2). The
    /// deterministic item id makes a replay look up the same turn, so a crash
    /// after the receipt can never append a second opener.
    pub(super) async fn accept_initial_input(
        &self,
        runtime: &Arc<SessionRuntime>,
        logical_id: &LogicalId,
        text: &str,
        input_id: Option<&str>,
        defer: bool,
    ) -> Result<(), SwarmError> {
        self.activate().await?;
        self.settle_unstarted_turns(logical_id).await?;
        runtime.ready_for_input().await?;
        let prepared = {
            let admission = Arc::clone(runtime.gate.admission()).lock_owned().await;
            self.require_current_runtime(logical_id, runtime)?;
            let key = input_id
                .map(str::to_owned)
                .unwrap_or_else(|| format!("initial:{}", runtime.child.session_id()));
            let submission = crate::vaults::session::initial_submission(&key, text);
            let fingerprint = submission.fingerprint();
            if Self::existing_input(
                self.store.as_ref(),
                logical_id,
                &submission,
                &fingerprint,
                &self.inflight_commits,
            )
            .await?
            .is_some()
            {
                return Ok(());
            }
            // A retry of the same opener observes its receipt even while its
            // own turn is queued or running. Only a fresh key needs the slot.
            if runtime.is_running() || runtime.log.has_open_turn() {
                return Err(SwarmError::turn_in_progress());
            }
            PreparedInput {
                logical_id: logical_id.clone(),
                submission,
                fingerprint,
                runtime: Some(Arc::clone(runtime)),
                admission: Some(admission),
                vault: runtime.vault.clone(),
                cancel_target: None,
                expose_input_id: input_id.is_some(),
                wait_terminal: !defer,
            }
        };
        self.run_commit(prepared).await.map(|_| ())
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
        inflight: &parking_lot::Mutex<std::collections::HashSet<String>>,
    ) -> Result<Option<InputOutcome>, SwarmError> {
        if let Some(outcome) =
            Self::existing_input(store, logical_id, submission, fingerprint, inflight).await?
        {
            return Ok(Some(outcome));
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
        result.map(Some)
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
        self.ensure_key(logical_id.as_str())?;
        self.require_row(logical_id).await?;
        let runtime = self
            .slot_for(logical_id)
            .ok_or_else(|| SwarmError::required_action_settled(request_id, "actor_lost"))?;
        // 审批属于产生它的宿主代次：旧 runtime 已被替换时不得把答案送进新
        // log 的 turn；新 log 也不会认识旧 request id。
        self.require_current_runtime(logical_id, &runtime)
            .map_err(|_| SwarmError::required_action_settled(request_id, "actor_lost"))?;
        // A decision in flight is activity: retirement must not stop the host
        // between claiming the pending row and persisting its settlement.
        let _activity = self.activity.acquire(ActivityKind::Approval);
        match runtime
            .log
            .claim_approval(request_id, &decision, input_id.clone())
            .await
        {
            ApprovalClaim::Claimed { acp_request_id } => {
                if let Err(error) = runtime
                    .child
                    .respond_permission(&acp_request_id, &decision)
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
    /// reach the host and therefore cannot stop a later turn. With no running
    /// slot and no expected target, the accepted-but-unstarted turn is closed
    /// as `cancelled` under the same gate admission `claim_turn` uses, so a
    /// queued runner either claims first or observes `Finished(Cancelled)` and
    /// never prompts.
    pub async fn cancel_turn(
        &self,
        logical_id: &LogicalId,
        expected: Option<&str>,
    ) -> Result<(), SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        let runtime = self.runtime(logical_id)?;
        let (active, in_slot) = {
            let _admission = runtime.gate.admission().lock().await;
            if let Some(slot) = runtime.gate.slot() {
                if expected.is_some_and(|expected| expected != slot.request_id) {
                    return Ok(());
                }
                (slot.request_id, true)
            } else {
                match (expected, runtime.log.active_request()) {
                    (Some(expected), Some(active)) if expected == active => (active, false),
                    // 无 slot 的等待期/续跑只接受命中当前 Attempt 的显式目标。
                    (Some(_), _) => return Ok(()),
                    (None, Some(active)) => (active, false),
                    (None, None) => {
                        let Some(turn_id) = runtime.log.accepted_turn_id() else {
                            return Ok(());
                        };
                        if runtime.log.is_waiting_turn() {
                            runtime
                                .log
                                .cancel_waiting_turn(&turn_id)
                                .await
                                .map_err(cancel_delivery_failure)?;
                            drop(_admission);
                            if let Err(error) = runtime.child.cancel(None).await {
                                tracing::warn!(
                                    logical_id = logical_id.as_str(),
                                    %error,
                                    "swarm waiting cancel could not notify the host"
                                );
                            }
                            return Ok(());
                        }
                        runtime.log.cancel_unstarted_turn(&turn_id).await?;
                        return Ok(());
                    }
                }
            }
        };
        let deadline = tokio::time::Instant::now() + cancel_settle_wait();
        let started = tokio::time::timeout_at(deadline, runtime.log.await_execution(&active))
            .await
            .map_err(|_| {
                SwarmError::queue_unavailable("session/cancel").with_details(json!({
                    "operation": "session/cancel",
                    "reason": "execution_start_timeout",
                }))
            })?;
        let mut closed_waiting = false;
        if started {
            let _admission = runtime.gate.admission().lock().await;
            let current = if in_slot {
                runtime.gate.is_current(&active)
                    && runtime.log.active_turn().as_deref() == Some(active.as_str())
            } else {
                runtime.log.active_request().as_deref() == Some(active.as_str())
            };
            if current {
                runtime
                    .child
                    .cancel(None)
                    .await
                    .map_err(|error| queue_unavailable("session/cancel", error))?;
                let target = runtime
                    .log
                    .active_request()
                    .unwrap_or_else(|| active.clone());
                runtime.log.mark_cancel_requested(&target);
            } else if !in_slot && runtime.log.is_waiting_turn() {
                // Attempt 在发送取消前进入等待：用户取消仍应立即关闭 Turn。
                if let Some(turn_id) = runtime.log.accepted_turn_id() {
                    runtime
                        .log
                        .cancel_waiting_turn(&turn_id)
                        .await
                        .map_err(cancel_delivery_failure)?;
                    drop(_admission);
                    if let Err(error) = runtime.child.cancel(None).await {
                        tracing::warn!(
                            logical_id = logical_id.as_str(),
                            %error,
                            "swarm waiting cancel could not notify the host"
                        );
                    }
                    closed_waiting = true;
                }
            }
        }
        if !closed_waiting {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if in_slot {
                if !runtime.gate.wait_closed(&active, remaining).await {
                    tracing::warn!(
                        logical_id = logical_id.as_str(),
                        request_id = %active,
                        "swarm cancel did not observe the turn terminal within the wait bound"
                    );
                }
            } else if !runtime.log.wait_attempt_closed(&active, remaining).await {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    request_id = %active,
                    "swarm cancel did not observe the attempt terminal within the wait bound"
                );
            }
        }
        Ok(())
    }

    /// Remember (or forget) the live turn an accepted cancel may still need to
    /// address on a same-key replay.
    ///
    /// The entry survives only while the target turn holds the slot: once the
    /// host left it, a retry is an `existing` no-op and cannot reach a later
    /// turn. The map is in-memory by design — a new actor has no host to
    /// re-notify. One executor serves one key, so `inputId` alone is unique.
    /// Re-deliver a cancel that was accepted but did not stop its turn.
    ///
    /// Only the turn bound at acceptance is targeted, so a retry cannot cancel
    /// a turn that started afterwards.
    pub(super) async fn redeliver_cancel(
        &self,
        logical_id: &LogicalId,
        input_id: &str,
    ) -> Result<(), SwarmError> {
        let Some(runtime) = self.slot_for(logical_id) else {
            return Ok(());
        };
        let Some(target) = runtime.gate.cancel_target(input_id) else {
            return Ok(());
        };
        if !runtime.gate.is_current(&target) {
            runtime.gate.forget_cancel(input_id);
            return Ok(());
        }
        self.cancel_turn(logical_id, Some(&target))
            .await
            .map_err(cancel_redelivery_failure)?;
        if !runtime.gate.is_current(&target) {
            runtime.gate.forget_cancel(input_id);
        }
        Ok(())
    }
}
