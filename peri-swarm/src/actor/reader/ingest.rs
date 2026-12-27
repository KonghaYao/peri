use super::*;

impl ItemLog {
    pub(super) async fn dispatch_event(&self, event: Projected) {
        match event {
            Projected::Item(item) => self.push_item(item).await,
            Projected::TurnStarted {
                request_id,
                generation,
                run_kind,
            } => {
                self.adopt_attempt(request_id, generation, run_kind).await;
            }
            Projected::QueueChanged { .. } => {}
            Projected::TurnCompleted {
                request_id,
                stop_reason,
                pending_continuation,
            } => {
                let outcome = if stop_reason == "error" {
                    TurnOutcome::Failed {
                        code: -32603,
                        message: "Peri execution failed".to_owned(),
                    }
                } else {
                    TurnOutcome::Completed(stop_reason)
                };
                self.finish_attempt(&request_id, outcome, pending_continuation)
                    .await;
            }
            Projected::ExecutionFailed { message } => {
                let mut state = self.state.lock();
                if state.owns_attempt_frames() || state.turn_id.is_none() {
                    state.failure = Some(message);
                }
            }
            Projected::Usage(sample) => self.observe_usage(&sample).await,
        }
    }

    /// 只有被采纳的 Attempt 更新累计用量；等待期或无归属帧不触碰 Turn。
    pub(super) async fn observe_usage(&self, sample: &crate::domain::UsageSample) {
        let (turn_id, created_at, started_at, usage) = {
            let mut state = self.state.lock();
            if !state.owns_attempt_frames() {
                return;
            }
            let Some(turn_id) = state.turn_id.clone() else {
                return;
            };
            state.turn_usage.observe(sample);
            (
                turn_id,
                state.turn_created_at.unwrap_or_else(unix_now),
                state.turn_started_at,
                state.turn_usage.to_json(),
            )
        };
        // 未报告 token 的调用回执仍有 model_calls；只有完全空的采样才跳过。
        let Some(usage) = usage else {
            return;
        };
        if let Err(error) = self
            .store
            .swarm_record_turn_usage(&self.logical_id, &turn_id, created_at, started_at, &usage)
            .await
        {
            tracing::warn!(
                logical_id = %self.logical_id,
                turn_id,
                error = %error,
                "swarm turn usage was not persisted"
            );
        }
    }
}
