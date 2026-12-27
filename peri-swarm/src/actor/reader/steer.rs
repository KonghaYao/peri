use super::*;

impl ItemLog {
    /// Key/value projection of the last item appended (test and gateway aid).
    #[must_use]
    pub fn active_turn(&self) -> Option<String> {
        self.state.lock().active.clone()
    }

    /// Record a steer handed to the running turn and return its generation.
    ///
    /// Test helper: it accepts any open turn, while the service names the turn
    /// it admitted the input into ([`Self::note_steer_for`]). Returns `0` when
    /// no turn is open, so the caller runs the input as a normal turn.
    #[cfg(test)]
    #[must_use]
    pub fn note_steer(&self) -> u64 {
        match self.state.lock().reserve_steer(None) {
            SteerReservation::Reserved(generation) => generation,
            SteerReservation::NoTurn => 0,
            // `None` accepts any open turn, so there is nothing to disagree
            // with.
            SteerReservation::OtherTurn => unreachable!("no admitted turn to reject"),
        }
    }

    /// Record a steer handed to `admitted_turn` and reserve its generation.
    ///
    /// The host answers a dispatched steer by cancelling the in-flight attempt,
    /// so the turn must survive that attempt's `cancelled` terminal. The
    /// generation stays in [`LogState::outstanding_steers`] until a queued run
    /// claims it or the caller passes it to [`Self::abandon_steer`].
    ///
    /// The previous `note_steer` only asked whether *a* turn was active. A caller
    /// waiting for the service's steer lock could find that turn closed and its
    /// replacement open, and the dispatch then landed in the replacement. The
    /// admission check and the insert happen in one `state.lock()`, so a turn
    /// that is no longer `admitted_turn` yields [`SteerReservation::OtherTurn`]
    /// and no generation at all.
    #[must_use]
    pub(crate) fn note_steer_for(&self, admitted_turn: &str) -> SteerReservation {
        self.state.lock().reserve_steer(Some(admitted_turn))
    }

    /// Undo [`Self::note_steer_for`] after a failed handoff.
    ///
    /// Only the rolled-back generation leaves the unresolved set, so an
    /// out-of-order rollback (a later steer first) never releases an earlier
    /// one. A generation already claimed by a queued run is no longer in the
    /// set, so rolling back a superseded steer cannot hand that run's ownership
    /// to the next one: the claim, not the rollback, decides which generation a
    /// run owns.
    ///
    /// A retained terminal is replayed only while it still belongs to the
    /// turn's owner: the prompt attempt's terminal (`source: None`) when no
    /// queued run took over and no earlier steer is still unresolved, or a
    /// continuation's own terminal while that same run still owns the turn and
    /// no newer steer supersedes it. A prompt `cancelled` must never close a
    /// turn a live run owns, and a superseded run's terminal must not close a
    /// turn a newer steer owns.
    pub async fn abandon_steer(&self, generation: u64) {
        let terminal = {
            let mut state = self.state.lock();
            if !state.outstanding_steers.remove(&generation) {
                // Already rolled back, already claimed by a queued run, or never
                // noted here (a late rollback from a closed turn): the current
                // steer set stays untouched.
                return;
            }
            let replayable = match state.suppressed_terminal.as_ref() {
                // No queued run took the turn over, so the prompt attempt's own
                // terminal is still the turn's. An earlier steer that is still
                // unresolved may yet hand the turn to its run, so the prompt
                // terminal has to wait for that steer to resolve too.
                Some(SuppressedTerminal { source: None, .. }) => {
                    state.continuation.is_none() && state.outstanding_steers.is_empty()
                }
                // A continuation's terminal closes the turn only while that
                // same run still owns it and no newer unresolved steer has
                // superseded it.
                Some(SuppressedTerminal {
                    source: Some(source),
                    ..
                }) => state.continuation.as_ref().is_some_and(|run| {
                    run.request_id == *source && run.generation >= state.max_unresolved()
                }),
                None => false,
            };
            if !replayable {
                return;
            }
            state.suppressed_terminal.take()
        };
        if let Some(suppressed) = terminal {
            // Replay with no steer unresolved: the rollback removed the last
            // one, and a retained continuation terminal implies its own
            // generation was claimed out of the set when its run started. A
            // steer admitted in the meantime makes the guard yield and retain
            // the terminal again, with the same source.
            self.finish_turn_observed_pending(
                &suppressed.request_id,
                suppressed.outcome,
                Some(0),
                suppressed.source.as_deref(),
                suppressed.pending_continuation,
            )
            .await;
        }
    }

    /// Monotonic generation of the session's steers (`0` before the first).
    #[must_use]
    pub fn steer_generation(&self) -> u64 {
        self.state.lock().steer_generation
    }

    /// Whether a steer still owns the open turn: one is outstanding, or a
    /// queued run was adopted as its continuation.
    #[must_use]
    pub fn steer_pending(&self) -> bool {
        self.state.lock().steer_owns_turn()
    }

    /// Sending a session-wide cancel before the host admits its prompt can lose
    /// the cancel or abort admission before the host can emit a terminal.
    /// Return false if this turn closes before a matching execution starts.
    pub(in crate::actor) async fn await_execution(&self, request_id: &str) -> bool {
        let mut changes = self.active_watch.subscribe();
        loop {
            {
                let state = self.state.lock();
                if state.active.as_deref() != Some(request_id) {
                    return false;
                }
                if state.generation.is_some() || state.continuation.is_some() {
                    return true;
                }
            }
            if changes.changed().await.is_err() {
                return false;
            }
        }
    }

    pub(in crate::actor) async fn wait_attempt_closed(
        &self,
        request_id: &str,
        within: Duration,
    ) -> bool {
        let mut receiver = self.active_watch.subscribe();
        let closed = |active: &Option<String>| active.as_deref() != Some(request_id);
        if closed(&receiver.borrow()) {
            return true;
        }
        let closed = matches!(
            tokio::time::timeout(within, receiver.wait_for(closed)).await,
            Ok(Ok(_))
        );
        closed
    }

    /// 等到 TurnJob 的流式 steer 交接结束，或进入无需旧 slot 的 waiting。
    pub async fn wait_turn_closed(&self, request_id: &str, within: Duration) -> bool {
        tokio::time::timeout(within, self.await_turn_closed(request_id))
            .await
            .is_ok()
    }

    pub(in crate::actor) async fn await_turn_closed(&self, request_id: &str) {
        let mut receiver = self.chain_watch.subscribe();
        let _ = receiver
            .wait_for(|active| active.as_deref() != Some(request_id))
            .await;
    }

    /// Close a turn whose run no longer reports a terminal.
    ///
    /// [`Self::finish_turn`] defers the close while a steer admitted during
    /// `settle` owns the turn. Wait up to `within` between retries so a host
    /// that accepts the steer and then goes silent cannot leave the turn open
    /// forever.
    ///
    /// The caller should run this on its own task: the retries must outlive the
    /// future that triggered them.
    pub async fn close_lost_turn(&self, request_id: &str, outcome: TurnOutcome, within: Duration) {
        self.finish_turn(request_id, outcome.clone()).await;
        while self.active_turn().as_deref() == Some(request_id) {
            if self.wait_turn_closed(request_id, within).await {
                return;
            }
            self.finish_turn(request_id, outcome.clone()).await;
        }
    }

    /// Close a turn whose run stopped reporting, but only after a grace period.
    ///
    /// A steer hands the turn to a queued run that may still be executing; an
    /// immediate [`Self::finish_turn`] would pre-empt it with one settle window
    /// and drop its terminal. Wait up to `within` for the continuation to close
    /// the turn itself; only a turn still open after that grace is force-closed
    /// (then retried like [`Self::close_lost_turn`]).
    ///
    /// The caller should run this on its own task: the grace and retries must
    /// outlive the future that triggered them.
    pub async fn close_lost_turn_after_grace(
        &self,
        request_id: &str,
        outcome: TurnOutcome,
        within: Duration,
    ) {
        if self.wait_turn_closed(request_id, within).await {
            return;
        }
        self.close_lost_turn(request_id, outcome, within).await;
    }

    // ── MCP approvals (`requires_action`) ──────────────────────────────────
}
