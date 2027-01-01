use super::{context_pressure, pending};
use crate::agent::compact_v2::{
    extract_file_info, extract_skill_names, CompactConfig, CompactOutcome,
};
use crate::agent::events::CompactStrategy;
use crate::agent::events_v2::ObserveEvent;
use crate::agent::stages::{CompactInput, CompactOutput, StageContext};
use crate::error::{AgentError, AgentResult};
use crate::session::MessageTranscript;

/// A proactive summary triggered by the token threshold must reclaim at least
/// a tenth of the window across its selectable history. Smaller rewrites would
/// break the provider prompt cache without buying real headroom.
const MIN_TOKEN_THRESHOLD_GAIN_DIVISOR: u64 = 10;

/// Each continuation segment of a triggered compaction work must reclaim at
/// least a twentieth of the window, or close the remaining gap to target.
/// This bounds chaining on heavily fragmented history while still letting a
/// few segments reach the target watermark.
const CONTINUATION_GAIN_DIVISOR: u64 = 20;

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

fn window_tokens(ctx: &StageContext) -> Option<u64> {
    ctx.compact
        .context_budget
        .as_ref()
        .filter(|budget| budget.context_window > 0)
        .map(|budget| u64::from(budget.context_window))
}

fn target_tokens(ctx: &StageContext, config: &CompactConfig) -> Option<u64> {
    let window = window_tokens(ctx)?;
    let target = if config.auto_compact_target.is_finite() {
        config.auto_compact_target
    } else {
        1.0
    };
    let threshold = if config.auto_compact_threshold.is_finite() {
        config.auto_compact_threshold
    } else {
        1.0
    };
    // Never leave a compacted view above its trigger threshold, even when a
    // caller configures a target looser than the threshold.
    let ratio = target.min(threshold).clamp(0.0, 1.0);
    Some((window as f64 * ratio).floor() as u64)
}

/// Recovery annotations are rebuilt after tool permissions are pinned. They
/// can make the final projection larger than the cached history. When that
/// request exceeds the input budget, schedule an asynchronous reduction and
/// yield to it; otherwise admit the request so the provider reports the error.
pub(crate) fn admit_final_request(ctx: &StageContext, estimate: u64) -> AgentResult<()> {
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
    tracing::warn!(
        input_tokens,
        available,
        "final request exceeds the input budget without a safe reduction; forwarding to the provider"
    );
    Ok(())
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
            tracing::warn!(
                tokens,
                available,
                "request exceeds the input budget with automatic compaction disabled; forwarding to the provider"
            );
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
        // The proactive threshold gate applies to the whole reclaimable
        // history, not one segment: a target-reaching work may chain several
        // smaller safe runs separated by protected boundaries.
        let min_work_gain = if due && !over {
            window_tokens(ctx)
                .map(|window| window.div_ceil(MIN_TOKEN_THRESHOLD_GAIN_DIVISOR))
                .unwrap_or(0)
        } else {
            0
        };
        let required_saving = required_saving.max(min_work_gain);
        let scheduled = ctx
            .compact
            .pending_compact
            .start(ctx, config, required_saving, 0)?;
        if over {
            if ctx.session.turn.is_cancelled() {
                return Err(AgentError::Interrupted);
            }
            if scheduled {
                return Err(AgentError::CompactPending);
            }
            tracing::warn!(
                tokens,
                available,
                "request exceeds the input budget without a safe, smaller history segment; forwarding to the provider"
            );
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
    let over = tokens > available;
    let Some(config) = ctx
        .compact
        .compact_config
        .as_ref()
        .filter(|c| c.auto_compact_enabled)
    else {
        if over {
            tracing::warn!(
                tokens,
                available,
                "request still exceeds the input budget with automatic compaction disabled; forwarding to the provider"
            );
        }
        return Ok(());
    };
    let target = target_tokens(ctx, config);
    // A triggered compaction work iterates distinct safe segments until the
    // request fits and estimated usage reaches the target watermark. Once the
    // request already fits, stopping short of target is allowed when no safe
    // segment can make the required progress.
    let above_target = target.is_some_and(|target| tokens > target);
    if !over && !above_target {
        return Ok(());
    }
    // Compare the two actual request projections using the same estimator.
    // A new summary is protected, so this can only select a distinct range.
    if tokens < previous {
        let (required_saving, min_window_gain) = if over {
            (tokens.saturating_sub(available), 0)
        } else {
            let gap = tokens.saturating_sub(target.unwrap_or(tokens));
            let floor = window_tokens(ctx)
                .map(|window| window.div_ceil(CONTINUATION_GAIN_DIVISOR))
                .unwrap_or(0);
            (gap, gap.min(floor))
        };
        if ctx
            .compact
            .pending_compact
            .start(ctx, config, required_saving, min_window_gain)?
        {
            return Err(AgentError::CompactPending);
        }
    }
    if over {
        tracing::warn!(
            tokens,
            available,
            "request still exceeds the input budget without a further safe reduction; forwarding to the provider"
        );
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
