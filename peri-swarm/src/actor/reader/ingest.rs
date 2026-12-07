use super::*;

impl ItemLog {
    pub(super) async fn dispatch_event(&self, event: Projected) {
        match event {
            // `ingest_batch` stages items; this arm keeps the match total for
            // callers that hand over a single projected event.
            Projected::Item(item) => self.push_item(item).await,
            // The gateway opens the turn before `session/prompt`, so the
            // host's own start frame only confirms the generation. A queued
            // (MQ) run has its own request id: it is adopted as the
            // continuation of the open turn, never a second Swarm turn.
            Projected::TurnStarted {
                request_id,
                generation,
                queued,
            } => {
                let mut state = self.state.lock();
                if state.active.as_deref() == Some(request_id.as_str())
                    && state.generation.is_none()
                {
                    state.generation = generation;
                } else if queued && state.active.is_some() {
                    // A queued run continues the turn only while a steer still
                    // waits to be adopted: an adopted run alone does not adopt a
                    // second one, so a run that starts after the last handoff
                    // was rolled back is late and stays ignored.
                    //
                    // It claims the OLDEST unresolved generation, not the
                    // current counter. The ordering that makes "oldest" mean
                    // "this run's steer" is established before the host sees
                    // the input: the service serializes reservation with
                    // enqueue and dispatch per session, and the host starts a
                    // queued run in enqueue order, so run starts reach the
                    // reader in claim order. A run_started can reach the reader
                    // after a later steer was noted (`runtime` coalesces frames
                    // for up to 60ms); inheriting the counter would hand that
                    // older run the newer steer's generation, and its
                    // `cancelled` terminal would then close a turn the newer
                    // steer owns.
                    if let Some(claimed) = state.outstanding_steers.first().copied() {
                        state.outstanding_steers.remove(&claimed);
                        state.continuation = Some(ContinuationRun {
                            request_id,
                            generation: claimed,
                        });
                    }
                }
            }
            Projected::QueueChanged { .. } => {}
            Projected::TurnCompleted {
                request_id,
                stop_reason,
            } => {
                let closes = {
                    let mut state = self.state.lock();
                    let Some(active) = state.active.clone() else {
                        // A terminal for a turn that is already closed: the
                        // turn was finished early and this one is stranded.
                        tracing::debug!(?request_id, "turn terminal ignored: no active turn");
                        return;
                    };
                    let max_unresolved = state.max_unresolved();
                    let steer_owns = state.steer_owns_turn();
                    match request_id.as_deref() {
                        // The prompt attempt of the open turn. A steer
                        // cancels it on purpose: the turn continues in the
                        // queued run, so this terminal is not the turn's.
                        Some(running) if running == active => {
                            if !steer_owns {
                                // No steer and no continuation own the turn,
                                // so the unresolved maximum is `0`.
                                Some((
                                    active,
                                    TurnOutcome::Completed(stop_reason),
                                    max_unresolved,
                                    None,
                                ))
                            } else {
                                // Keep the prompt outcome in case the handoff
                                // fails. It carries no source: only a replay
                                // with no queued run owning the turn may use it.
                                state.suppress_terminal(
                                    running,
                                    TurnOutcome::Completed(stop_reason),
                                    None,
                                );
                                None
                            }
                        }
                        // The queued run continuing the turn. Only the run the
                        // turn currently continues may terminate it; an older
                        // run's terminal is stranded.
                        //
                        // A continuation older than a steer that is still
                        // unresolved has been superseded by that steer: its
                        // terminal is kept (with its source) instead of
                        // dropped, because the newer steer's handoff may still
                        // fail and then this run's terminal is the turn's. A
                        // dropped terminal could never be replayed.
                        Some(running) => {
                            let continuation = state
                                .continuation
                                .as_ref()
                                .filter(|run| run.request_id == running);
                            match continuation.map(|run| run.generation) {
                                Some(generation) if generation < max_unresolved => {
                                    // `active` is the turn the terminal would
                                    // close; the run id is only its source.
                                    state.suppress_terminal(
                                        &active,
                                        TurnOutcome::Completed(stop_reason),
                                        Some(running),
                                    );
                                    None
                                }
                                Some(_) => Some((
                                    active,
                                    TurnOutcome::Completed(stop_reason),
                                    max_unresolved,
                                    Some(running.to_owned()),
                                )),
                                None => None,
                            }
                        }
                        // Legacy/terminal frames without a request id only
                        // close a turn that no steer has taken over.
                        None if !steer_owns => Some((
                            active,
                            TurnOutcome::Completed(stop_reason),
                            max_unresolved,
                            None,
                        )),
                        None => None,
                    }
                };
                if let Some((closed, outcome, expected, source)) = closes {
                    self.finish_turn_observed(&closed, outcome, Some(expected), source.as_deref())
                        .await;
                }
            }
            Projected::ExecutionFailed { message } => {
                let mut state = self.state.lock();
                if state.active.is_some() {
                    state.failure = Some(message);
                }
            }
            Projected::Usage(sample) => self.observe_usage(&sample).await,
        }
    }

    /// Fold one `usage_update` into the open turn and persist the running total.
    ///
    /// Only an open turn accumulates: a usage frame that arrives after the turn
    /// closed (or before it started) is dropped instead of being attributed to
    /// the next turn. Persisting on every observation means a turn that is
    /// interrupted still reports what it spent; the write touches only
    /// `usage_json`, so a late frame cannot revive a turn another path already
    /// closed, and the terminal write carries the same accumulated object.
    ///
    /// A call receipt (`tokensReported=false`, `tokens = None`) is a non-empty
    /// fact (`model_calls`), so it is persisted here as well; the turn's
    /// `usage_json` never claims token counts it did not observe.
    pub(super) async fn observe_usage(&self, sample: &crate::domain::UsageSample) {
        let (turn_id, created_at, started_at, usage) = {
            let mut state = self.state.lock();
            if state.active.is_none() {
                return;
            }
            let Some(turn_id) = state.turn_id.clone() else {
                return;
            };
            state.turn_usage.observe(sample);
            let usage = state.turn_usage.to_json();
            (
                turn_id,
                state.turn_created_at.unwrap_or_else(unix_now),
                state.turn_started_at,
                usage,
            )
        };
        // No fact in the observation (an empty `usage_update`): nothing to
        // persist, and writing `NULL` would not add information either.
        let Some(usage) = usage else {
            return;
        };
        if let Err(error) = self
            .store
            .swarm_record_turn_usage(&self.logical_id, &turn_id, created_at, started_at, &usage)
            .await
        {
            // The turn terminal writes the accumulator again, so a failed
            // intermediate write is not the only chance to persist the total.
            tracing::warn!(
                logical_id = %self.logical_id,
                turn_id,
                error = %error,
                "swarm turn usage was not persisted"
            );
        }
    }
}
