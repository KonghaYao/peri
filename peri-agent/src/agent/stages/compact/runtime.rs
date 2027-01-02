//! Runtime bridge: a blocked request retains its execution identity outside
//! the Loop. Ordinary background summaries grant no right to enter Reason.
use super::compact_stage::{check_after_publish, current_over_budget, publish};
use super::CompactReason;
use crate::agent::stages::{react_loop, LoopResult, StageContext};
use crate::error::AgentError;

pub async fn run_react_loop(context: StageContext, max_iterations: usize) -> LoopResult {
    let binding = context.session.turn.execution_binding();
    // Yielding for a blocked request does not replenish the iteration
    // budget, repeat initial preparation, or move the original admission fence.
    let initial = tokio::select! {
        biased;
        _ = context.session.turn.cancel_token.cancelled() => return LoopResult::Interrupted,
        initial = context.session.queue.activation_ids() => initial,
    };
    let initial_input_ids = match initial {
        Ok(ids) => ids.into_iter().collect(),
        Err(error) => return LoopResult::Error(anyhow::anyhow!(error).into()),
    };
    let mut state = react_loop::LoopState {
        initial_input_ids,
        ..Default::default()
    };
    let mut resumed = false;
    loop {
        let outcome =
            react_loop::run_until_yield(context.clone(), max_iterations, resumed, &mut state).await;
        if !matches!(outcome, LoopResult::Error(AgentError::CompactPending)) {
            // Do not wait for unrelated work. The next live session entry can
            // publish a still-running job against its restored active history.
            if matches!(outcome, LoopResult::Completed) {
                if let Some(job) = context.compact.pending_compact.take_ready() {
                    match publish(&context, job).await {
                        Ok(previous) => {
                            if let Err(error) = check_after_publish(&context, previous) {
                                if context
                                    .session
                                    .transcript
                                    .read()
                                    .compaction_commit_state()
                                    .is_uncertain()
                                {
                                    return LoopResult::Error(error);
                                }
                                if !matches!(error, AgentError::CompactPending) {
                                    tracing::warn!(
                                        %error,
                                        "compaction could not continue after settlement"
                                    );
                                }
                            }
                        }
                        Err(error) => {
                            if context
                                .session
                                .transcript
                                .read()
                                .compaction_commit_state()
                                .is_uncertain()
                            {
                                return LoopResult::Error(error);
                            }
                            tracing::warn!(%error, "discarded completed summary during settlement");
                        }
                    }
                }
            }
            return outcome;
        }
        // A request that still cannot fit may need more than one safe
        // interval. Stay outside the Loop until it fits or reduction stops
        // making progress.
        loop {
            context.model_view.release();
            let Some(mut ready) = context.compact.pending_compact.completion() else {
                return LoopResult::Interrupted;
            };
            tokio::select! {
                biased;
                _ = context.session.turn.cancel_token.cancelled() => return LoopResult::Interrupted,
                _ = ready.changed() => {}
            }
            if context.session.turn.is_cancelled()
                || context.session.turn.execution_binding() != binding
            {
                return LoopResult::Interrupted;
            }
            let Some(job) = context.compact.pending_compact.take_ready() else {
                return LoopResult::Interrupted;
            };
            let reason = job.reason();
            match publish(&context, job).await {
                Ok(previous) => match check_after_publish(&context, previous) {
                    Ok(()) => break,
                    Err(AgentError::CompactPending) => continue,
                    Err(AgentError::Interrupted) => return LoopResult::Interrupted,
                    Err(error) => return LoopResult::Error(error),
                },
                Err(error) => {
                    if context
                        .session
                        .transcript
                        .read()
                        .compaction_commit_state()
                        .is_uncertain()
                    {
                        return LoopResult::Error(error);
                    }
                    if matches!(error, AgentError::Interrupted) {
                        return LoopResult::Interrupted;
                    }
                    tracing::warn!(
                        %error,
                        "discarded completed summary while waiting for over-window reduction"
                    );
                    // 超窗下摘要失败或前缀失效必须显式报错；前缀变化允许从
                    // 当前快照重试一次，仍无进展则由下一次激活/准入报错。
                    if reason == CompactReason::Over || current_over_budget(&context) {
                        if crate::agent::compact_v2::handoff::is_stale_history(&error)
                            && context.compact.pending_compact.claim_over_retry()
                        {
                            if let Some(config) = context
                                .compact
                                .compact_config
                                .as_ref()
                                .filter(|config| config.async_compact_enabled)
                            {
                                match context.compact.pending_compact.start(
                                    &context,
                                    config,
                                    CompactReason::Over,
                                ) {
                                    Ok(true) => continue,
                                    Ok(false) => {}
                                    Err(start_error) => {
                                        return LoopResult::Error(start_error);
                                    }
                                }
                            }
                        }
                        return LoopResult::Error(error);
                    }
                    break;
                }
            }
        }
        resumed = true;
    }
}
