use super::*;
use crate::actor::projection::RunKind;
use crate::store::TurnTransition;

impl ItemLog {
    pub(super) async fn adopt_attempt(
        &self,
        request_id: String,
        generation: String,
        kind: RunKind,
    ) {
        let _terminal = self.turn_terminal.lock().await;
        let (turn_id, waiting, steer) = {
            let mut state = self.state.lock();
            if state.active_request.as_deref() == Some(&request_id) {
                // 初次派发只能由自己的 execution running 确认；不要让无关的 queued 帧授权取消。
                if kind == RunKind::Execution && state.generation.is_none() {
                    state.generation = Some(generation);
                    state.unowned_request = None;
                    self.active_watch.send_modify(|_| {});
                }
                return;
            }
            let steer = (kind == RunKind::Queued)
                .then(|| state.outstanding_steers.first().copied())
                .flatten();
            let waiting = state.waiting_continuation;
            let turn_id = state
                .turn_id
                .clone()
                .filter(|_| steer.is_some() || (waiting && kind == RunKind::Continuation));
            (turn_id, waiting, steer)
        };
        let _ = self.flush_unowned_attempt().await;
        let Some(turn_id) = turn_id else {
            tracing::debug!(
                logical_id = %self.logical_id,
                %request_id,
                ?kind,
                "swarm ignored running frame that does not own the open turn"
            );
            self.state.lock().unowned_request = Some(request_id);
            return;
        };
        if waiting {
            match self
                .store
                .swarm_transition_turns(&self.logical_id, Some(&turn_id), TurnTransition::Resume)
                .await
            {
                Ok(1) => {}
                Ok(_) => {
                    // 条件更新未命中：不能以 running 帧重新打开终态。
                    match self.store.swarm_get_turn(&self.logical_id, &turn_id).await {
                        Ok(None) => {
                            let mut state = self.state.lock();
                            state.turn_id = None;
                            state.turn_lease = None;
                            state.waiting_continuation = false;
                            state.outstanding_steers.clear();
                            state.steer_holds.clear();
                        }
                        Ok(Some(row)) if !row.status.is_open() => {
                            let mut state = self.state.lock();
                            state.turn_id = None;
                            state.turn_lease = None;
                            state.waiting_continuation = false;
                            state.outstanding_steers.clear();
                            state.steer_holds.clear();
                        }
                        Err(error) => {
                            tracing::warn!(%error, %turn_id, "swarm could not confirm the turn owner")
                        }
                        _ => {}
                    }
                    self.state.lock().unowned_request = Some(request_id);
                    return;
                }
                Err(error) => {
                    tracing::warn!(%error, %turn_id, "swarm could not resume the waiting turn");
                    self.state.lock().unowned_request = Some(request_id);
                    return;
                }
            }
        }
        let mut state = self.state.lock();
        if let Some(claimed) = steer {
            state.outstanding_steers.remove(&claimed);
            state.continuation = Some(ContinuationRun {
                request_id: request_id.clone(),
                generation: claimed,
            });
        } else {
            state.continuation = None;
        }
        if state.active.is_none() {
            state.active = Some(request_id.clone());
            self.chain_watch.send_replace(Some(request_id.clone()));
        }
        state.active_request = Some(request_id.clone());
        state.generation = Some(generation);
        state.failure = None;
        state.unowned_request = None;
        state.waiting_continuation = false;
        self.active_watch.send_replace(Some(request_id));
    }

    pub(super) async fn finish_attempt(
        &self,
        request_id: &str,
        mut outcome: TurnOutcome,
        mut pending_continuation: bool,
    ) {
        let observed = {
            let mut state = self.state.lock();
            if state.active_request.as_deref() != Some(request_id) {
                None
            } else {
                let Some(anchor) = state.active.clone() else {
                    return;
                };
                let unresolved = state.max_unresolved();
                let source = state
                    .continuation
                    .as_ref()
                    .map(|run| run.request_id.clone());
                if state.cancelled_request.as_deref() == Some(request_id) {
                    outcome = TurnOutcome::Completed("cancelled".to_owned());
                    pending_continuation = false;
                    state.outstanding_steers.clear();
                } else if unresolved > state.continuation.as_ref().map_or(0, |run| run.generation) {
                    state.suppress_terminal(
                        &anchor,
                        outcome,
                        source.as_deref(),
                        pending_continuation,
                    );
                    // 只保留回滚事实；这个 Attempt 已结束，之后的 usage 不再属于它。
                    state.active_request = None;
                    self.active_watch.send_replace(None);
                    return;
                }
                Some((anchor, unresolved, source))
            }
        };
        if let Some((anchor, unresolved, source)) = observed {
            self.finish_turn_observed_pending(
                &anchor,
                outcome,
                Some(unresolved),
                source.as_deref(),
                pending_continuation,
            )
            .await;
        } else {
            let should_flush = self.state.lock().unowned_request.as_deref() == Some(request_id);
            if should_flush {
                let _ = self.flush_unowned_attempt().await;
            } else {
                tracing::debug!(
                    logical_id = %self.logical_id,
                    %request_id,
                    "swarm ignored terminal frame that does not own the open Attempt"
                );
            }
        }
    }

    pub(super) async fn flush_unowned_attempt(&self) -> Option<bool> {
        let (had_work, streams) = {
            let mut state = self.state.lock();
            let had_request = state.unowned_request.take().is_some();
            let streams = std::mem::take(&mut state.unowned_streams);
            let had_work = had_request || !streams.is_empty();
            state.closed.extend(streams.keys().cloned());
            (had_work, streams)
        };
        if !had_work {
            return None;
        }
        Some(self.flush_streams(streams, None).await.is_ok())
    }

    /// 在 reader 接收第一帧前重建 waiting；不从迟到 idle 猜测已丢失的请求身份。
    pub(in crate::actor) async fn rehydrate_open_turn_locked(&self) -> Result<(), SwarmError> {
        if self.has_open_turn() {
            return Ok(());
        }
        let Some(row) = self
            .store
            .swarm_open_turn(&self.logical_id)
            .await
            .map_err(|err| store_failure("open_turn", err))?
            .filter(|row| row.status == TurnStatus::Waiting)
        else {
            return Ok(());
        };
        let mut after = 0;
        if let Some(item_id) = crate::domain::official::opening_item_id(&row.turn_id) {
            if let Some(item) = self
                .store
                .swarm_get_item(&self.logical_id, &item_id)
                .await
                .map_err(|err| store_failure("get_opening_item", err))?
            {
                after = item.seq;
            }
        }
        let mut next_output_index = 0;
        let mut identities = HashMap::new();
        loop {
            let rows = self
                .store
                .swarm_items_after(&self.logical_id, after, 500)
                .await
                .map_err(|err| store_failure("waiting_turn_items", err))?;
            let Some(last) = rows.last() else { break };
            after = last.seq;
            for item in rows {
                if item.payload["complete"] != true {
                    continue;
                }
                let Some(message_id) = item.payload["messageId"].as_str() else {
                    continue;
                };
                let key = (
                    item.source.agent_id.clone(),
                    message_id.to_owned(),
                    item.kind.as_str(),
                );
                identities.insert(key, item.item_id);
                if item.source.is_root()
                    && item.kind == ItemKind::Message
                    && item.payload["recovered"] != true
                {
                    if let Some(index) = item.payload["outputIndex"]
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                    {
                        next_output_index = next_output_index.max(index.saturating_add(1));
                    }
                }
            }
        }
        let mut state = self.state.lock();
        state.steer_holds.clear();
        state.turn_id = Some(row.turn_id);
        state.turn_created_at = Some(row.created_at);
        state.turn_started_at = row.started_at;
        state.turn_usage = row
            .usage
            .as_ref()
            .and_then(TurnUsage::from_json)
            .unwrap_or_default();
        state.waiting_continuation = true;
        state.active = None;
        state.active_request = None;
        state.next_output_index = next_output_index;
        state.closed.extend(identities.keys().cloned());
        state.identities.extend(identities);
        Ok(())
    }

    pub(in crate::actor) async fn rehydrate_open_turn(&self) -> Result<(), SwarmError> {
        let _terminal = self.lock_terminal().await;
        self.rehydrate_open_turn_locked().await
    }

    pub(in crate::actor) async fn fail_waiting_recovery(
        &self,
        reason: &str,
    ) -> Result<bool, SwarmError> {
        let _terminal = self.lock_terminal().await;
        self.rehydrate_open_turn_locked().await?;
        let Some(turn_id) = self.accepted_turn_id() else {
            return Ok(false);
        };
        self.finish_waiting_turn_locked(
            &turn_id,
            TurnOutcome::Failed {
                code: -32603,
                message: format!("session recovery failed: {reason}"),
            },
        )
        .await
    }

    pub(in crate::actor) async fn interrupt_turn(
        &self,
        request_id: &str,
        turn_id: &str,
    ) -> Result<(), SwarmError> {
        let _terminal = self.turn_terminal.lock().await;
        let (owned, streams) = {
            let mut state = self.state.lock();
            if state.turn_id.as_deref() != Some(turn_id)
                || state
                    .active
                    .as_deref()
                    .is_some_and(|active| active != request_id)
            {
                return Ok(());
            }
            let streams = std::mem::take(&mut state.streams);
            state.closed.extend(streams.keys().cloned());
            state.active.take();
            (state.active_request.take(), streams)
        };
        self.settle_attempt_approvals(owned.as_deref().unwrap_or(request_id))
            .await;
        // 被中断的 Attempt 已经产出的文本仍属于原 Turn，先落盘再保留等待态。
        if self.flush_streams(streams, Some(turn_id)).await.is_err() {
            tracing::warn!(
                logical_id = %self.logical_id,
                %turn_id,
                "swarm interrupted attempt text was not persisted"
            );
        }
        crate::service::settle_lost_turn_rows(
            self.store.as_ref(),
            &self.logical_id,
            Some(turn_id),
            crate::service::TurnSettlement::Interrupted,
        )
        .await?;
        let waiting = self
            .store
            .swarm_get_turn(&self.logical_id, turn_id)
            .await
            .map_err(|err| store_failure("get_turn", err))?
            .is_some_and(|row| row.status == TurnStatus::Waiting);
        {
            let mut state = self.state.lock();
            state.waiting_continuation = waiting;
            state.generation = None;
            state.failure = None;
            state.continuation = None;
            state.suppressed_terminal = None;
            state.outstanding_steers.clear();
            state.cancelled_request = None;
            state.steer_holds.clear();
            if !waiting {
                state.turn_id = None;
                state.turn_lease = None;
                state.turn_created_at = None;
                state.turn_started_at = None;
                state.turn_usage = TurnUsage::default();
                end_turn_span(&mut state, "failed");
            }
        }
        self.active_watch.send_replace(None);
        self.chain_watch.send_replace(None);
        self.set_session_state(SessionState::Idle, None).await
    }

    /// 无 active Attempt 时对 waiting Turn 写一次终态并发布事件。
    pub(in crate::actor) async fn finish_waiting_turn_locked(
        &self,
        turn_id: &str,
        outcome: TurnOutcome,
    ) -> Result<bool, SwarmError> {
        let (status, error) = match &outcome {
            TurnOutcome::Completed(reason) if reason == "cancelled" => {
                (TurnStatus::Cancelled, None)
            }
            TurnOutcome::Failed { message, .. } => (
                TurnStatus::Failed,
                Some(json!({ "code": "internal_error", "message": message })),
            ),
            _ => unreachable!("waiting only ends by cancellation or recovery failure"),
        };
        let terminal = {
            let state = self.state.lock();
            if !state.waiting_continuation || state.turn_id.as_deref() != Some(turn_id) {
                return Ok(false);
            }
            TerminalTurnRow {
                turn_id: turn_id.to_owned(),
                status,
                created_at: state.turn_created_at.unwrap_or_else(unix_now),
                started_at: state.turn_started_at,
                completed_at: unix_now(),
                error,
                usage: state.turn_usage.to_json(),
            }
        };
        self.persist_terminal_turn(terminal)
            .await
            .map_err(|err| store_failure("finish_waiting_turn", err))?;
        {
            let mut state = self.state.lock();
            state.turn_id = None;
            state.turn_lease = None;
            state.turn_created_at = None;
            state.turn_started_at = None;
            state.turn_usage = TurnUsage::default();
            state.waiting_continuation = false;
            state.outstanding_steers.clear();
            state.steer_holds.clear();
            state.cancelled_request = None;
            state.terminal_settled = true;
            end_turn_span(&mut state, status.as_str());
        }
        self.publish_terminal_turn("", turn_id, outcome).await;
        Ok(true)
    }

    /// 等待期取消：立即写 cancelled，保留 created/started/usage。
    pub(in crate::actor) async fn cancel_waiting_turn(
        &self,
        turn_id: &str,
    ) -> Result<bool, SwarmError> {
        let _terminal = self.lock_terminal().await;
        self.rehydrate_open_turn_locked().await?;
        self.finish_waiting_turn_locked(turn_id, TurnOutcome::Completed("cancelled".to_owned()))
            .await
    }

    /// 内存中是否处于等待自动续跑/steer 的阶段。
    pub(in crate::actor) fn is_waiting_turn(&self) -> bool {
        self.state.lock().waiting_continuation
    }

    pub(in crate::actor) fn active_request(&self) -> Option<String> {
        self.active_watch.borrow().clone()
    }

    pub(in crate::actor) fn mark_cancel_requested(&self, request_id: &str) {
        self.state.lock().cancelled_request = Some(request_id.to_owned());
    }

    /// 只清理结束的 Attempt；数据与事件身份仍属于原 Turn。
    pub(super) async fn keep_turn_waiting(&self, turn_id: &str) {
        if let Err(error) = self
            .store
            .swarm_transition_turns(&self.logical_id, Some(turn_id), TurnTransition::Wait)
            .await
        {
            tracing::warn!(%error, %turn_id, "swarm could not persist the waiting transition");
        }
        {
            let mut state = self.state.lock();
            state.steer_holds.clear();
        }
        self.active_watch.send_replace(None);
        self.chain_watch.send_replace(None);
    }
}
