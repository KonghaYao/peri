use super::{context_pressure, pending};
use crate::agent::compact_v2::{extract_file_info, extract_skill_names, CompactOutcome};
use crate::agent::events::CompactStrategy;
use crate::agent::events_v2::ObserveEvent;
use crate::agent::stages::{CompactInput, CompactOutput, StageContext};
use crate::error::{AgentError, AgentResult};
use crate::session::MessageTranscript;

/// A proactive summary triggered by the token threshold must reclaim at least
/// a tenth of the window. Smaller rewrites would break the provider prompt
/// cache without buying real headroom.
const MIN_TOKEN_THRESHOLD_GAIN_DIVISOR: u64 = 10;

pub async fn run_compact(input: CompactInput) -> AgentResult<CompactOutput> {
    run_compact_core(input).await
}

fn pressure(ctx: &StageContext) -> (u64, u64) {
    let tokens = ctx
        .compact
        .token_tracker
        .read()
        .estimated_context_tokens()
        .unwrap_or(0);
    let available = ctx
        .compact
        .context_budget
        .as_ref()
        .filter(|budget| budget.context_window > 0)
        .map(|budget| u64::from(budget.context_window.saturating_sub(budget.output_reserve)))
        .unwrap_or(u64::MAX);
    (tokens, available)
}

fn blocked(ctx: &StageContext, reason: &'static str) -> AgentError {
    let (input_tokens, available) = pressure(ctx);
    AgentError::CompactBlocked {
        input_tokens,
        available,
        reason,
    }
}

/// Recovery annotations are rebuilt after tool permissions are pinned. They
/// can make the final projection larger than the cached history. Never let
/// that request cross provider admission before the same compact gate runs.
pub(crate) fn guard_final_request(ctx: &StageContext, estimate: u64) -> AgentResult<()> {
    let (_, available) = pressure(ctx);
    if available == u64::MAX {
        return Ok(());
    }
    let input_tokens = {
        let mut tracker = ctx.compact.token_tracker.write();
        tracker.refresh_input_estimate(estimate);
        tracker
            .estimated_context_tokens()
            .unwrap_or(estimate)
            .max(estimate)
    };
    if input_tokens <= available {
        return Ok(());
    }
    if ctx.session.turn.is_cancelled() {
        return Err(AgentError::Interrupted);
    }
    // Reuse the session job even if it completed during request preparation.
    // Only the Runtime may publish it and resume this request.
    if let Some(config) = ctx
        .compact
        .compact_config
        .as_ref()
        .filter(|c| c.auto_compact_enabled)
    {
        if ctx
            .compact
            .pending_compact
            .start(ctx, config, estimate.saturating_sub(available), 0)?
        {
            return Err(AgentError::CompactPending);
        }
    }
    Err(AgentError::CompactBlocked {
        input_tokens,
        available,
        reason: "The final request, including recovery instructions, exceeds the input budget. No safe reduction is available.",
    })
}

pub(crate) async fn run_compact_core(input: CompactInput) -> AgentResult<CompactOutput> {
    let ctx = &input.context;
    if ctx.session.turn.is_cancelled() {
        return Err(AgentError::Interrupted);
    }
    if ctx.compact.context_budget.is_some() {
        context_pressure::refresh(ctx)?;
    }
    let (tokens, available) = pressure(ctx);
    let over = tokens > available;
    let Some(config) = ctx
        .compact
        .compact_config
        .as_ref()
        .filter(|c| c.auto_compact_enabled)
    else {
        if over {
            return Err(blocked(ctx, "Automatic compaction is unavailable."));
        }
        return Ok(CompactOutput { compacted: false });
    };
    if let Some(job) = ctx.compact.pending_compact.take_ready() {
        return match publish(ctx, job).await {
            Ok(previous) => {
                check_after_publish(ctx, previous)?;
                Ok(CompactOutput { compacted: true })
            }
            Err(error)
                if !over
                    && !ctx
                        .session
                        .transcript
                        .read()
                        .compaction_commit_state()
                        .is_uncertain() =>
            {
                tracing::warn!(%error, "discarded asynchronous summary, continuing with original history");
                Ok(CompactOutput { compacted: false })
            }
            Err(error) => Err(error),
        };
    }
    let due = ctx.compact.context_budget.as_ref().is_some_and(|budget| {
        budget.context_window > 0
            && tokens as f64 >= f64::from(budget.context_window) * config.auto_compact_threshold
    });
    let resident = !due && !over && config.max_resident_history_bytes > 0 && {
        let metrics = ctx.session.transcript.read().memory_snapshot();
        (metrics
            .own_bytes
            .reserved
            .saturating_add(metrics.inherited_bytes.reserved) as u64)
            > config.max_resident_history_bytes
    };
    if over || due || resident {
        let required_saving = {
            let mut tracker = ctx.compact.token_tracker.write();
            if let Some(key) = tracker.pressure_sample_key() {
                if !over && tracker.is_pressure_sample_consumed(key) {
                    return Ok(CompactOutput { compacted: false });
                }
                tracker.consume_pressure_sample(key);
            }
            tracker
                .local_request_estimate()
                .unwrap_or(0)
                .saturating_sub(available)
        };
        // Resident history pressure is an independent trigger. It must compact
        // even when the reclaimed bytes are a small fraction of the token window.
        let min_window_gain = if due && !over {
            ctx.compact
                .context_budget
                .as_ref()
                .filter(|budget| budget.context_window > 0)
                .map(|budget| {
                    u64::from(budget.context_window).div_ceil(MIN_TOKEN_THRESHOLD_GAIN_DIVISOR)
                })
                .unwrap_or(0)
        } else {
            0
        };
        let scheduled =
            ctx.compact
                .pending_compact
                .start(ctx, config, required_saving, min_window_gain)?;
        if over {
            if ctx.session.turn.is_cancelled() {
                return Err(AgentError::Interrupted);
            }
            if scheduled {
                return Err(AgentError::CompactPending);
            }
            return Err(blocked(
                ctx,
                "No safe, smaller history segment is available. Pending inputs and protected evidence cannot be removed.",
            ));
        }
    }
    Ok(CompactOutput { compacted: false })
}

pub(super) fn check_after_publish(ctx: &StageContext, previous: u64) -> AgentResult<()> {
    if ctx.session.turn.is_cancelled() {
        return Err(AgentError::Interrupted);
    }
    if ctx.compact.context_budget.is_some() {
        context_pressure::refresh(ctx)?;
    }
    let (tokens, available) = pressure(ctx);
    if tokens > available {
        // Compare the two actual request projections using the same estimator.
        // A new summary is protected, so this can only select a distinct range.
        if tokens < previous {
            if let Some(config) = &ctx.compact.compact_config {
                if ctx
                    .compact
                    .pending_compact
                    .start(ctx, config, tokens - available, 0)?
                {
                    return Err(AgentError::CompactPending);
                }
            }
        }
        return Err(blocked(
            ctx,
            "The request still exceeds the budget and no further safe reduction is available.",
        ));
    }
    Ok(())
}

pub(super) async fn publish(ctx: &StageContext, mut job: pending::Job) -> AgentResult<u64> {
    let step = ctx.session.turn.current_step();
    let strategy = CompactStrategy::Async;
    ctx.runtime
        .event_bus
        .emit_observe(ObserveEvent::CompactStarted {
            attempt_id: ctx.attempt_id().clone(),
            agent_id: ctx.session.agent_id,
            step,
            strategy,
        });
    let result = async {
        let summary = job.result(ctx).await?;
        let tools = pending::retention(ctx);
        let config = ctx
            .compact
            .compact_config
            .as_ref()
            .ok_or(AgentError::CompactNoLlm)?;
        let (saved, affected, before) = MessageTranscript::commit_async_compaction_lifecycle(
            &ctx.session.transcript,
            |current| {
                let (change, saved) = job.selection.prepare(current, config, &tools, &summary)?;
                ctx.compact.pending_compact.validate(&job)?;
                let affected = change.flag_updates.len() - 1;
                Ok((change, (saved, affected, current.visible_messages().len())))
            },
        )
        .await?;
        Ok::<_, AgentError>((summary, saved, affected, before))
    }
    .await;
    let (summary, saved, affected, before) = match result {
        Ok(value) => value,
        Err(error) => {
            ctx.compact.pending_compact.reject(&job);
            ctx.runtime
                .event_bus
                .emit_observe(ObserveEvent::CompactEnded {
                    attempt_id: ctx.attempt_id().clone(),
                    agent_id: ctx.session.agent_id,
                    step,
                    strategy,
                    outcome: CompactOutcome::Failed,
                    deferral: None,
                });
            return Err(error);
        }
    };
    ctx.model_view.release();
    // The host refreshes its frozen prompt only after a confirmed history
    // publication. This port does not invoke any middleware lifecycle hooks.
    ctx.runtime.middleware_chain.refresh_frozen_snapshot().await;
    let (tokens, cache_hit_rate_before, previous) = {
        let mut tracker = ctx.compact.token_tracker.write();
        let before = (
            tracker.estimated_context_tokens().unwrap_or(0),
            tracker.cache_hit_rate(),
            tracker.local_request_estimate().unwrap_or(0),
        );
        tracker.reset();
        before
    };
    let messages: Vec<_> = ctx
        .session
        .transcript
        .read()
        .visible_messages()
        .into_iter()
        .cloned()
        .collect();
    ctx.runtime
        .event_bus
        .emit_observe(ObserveEvent::MessagesCompacted {
            attempt_id: ctx.attempt_id().clone(),
            agent_id: ctx.session.agent_id,
            before_count: before,
            after_count: messages.len(),
            summary,
            files: extract_file_info(&messages),
            skills: extract_skill_names(&messages),
            messages,
            re_inject_count: 0,
            strategy,
            affected_count: affected,
            estimated_tokens_saved: saved,
            estimated_tokens_before: tokens,
            estimated_tokens_after: tokens.saturating_sub(saved),
            changed_messages: affected,
            changed_fields: affected,
            no_op_candidates: 0,
            full_escalation_reason: None,
            cache_hit_rate_before,
            outcome: CompactOutcome::Applied,
        });
    Ok(previous)
}
