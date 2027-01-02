use super::{context_pressure, pending};
use crate::agent::compact_v2::{
    extract_file_info, extract_skill_names, CompactConfig, CompactOutcome,
};
use crate::agent::events::CompactStrategy;
use crate::agent::events_v2::ObserveEvent;
use crate::agent::stages::{CompactInput, CompactOutput, StageContext};
use crate::error::{AgentError, AgentResult};
use crate::session::MessageTranscript;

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

fn threshold_tokens(ctx: &StageContext, config: &CompactConfig) -> Option<u64> {
    let window = window_tokens(ctx)?;
    Some((window as f64 * config.effective_async_compact_threshold()).ceil() as u64)
}

/// 比例阈值只在可能被压缩达成时生效：固定请求前缀本身已过阈值（常见于小窗口
/// 冻结 system + 工具定义）时压不回阈值以下，交由硬顶预算触发；上次压缩后
/// 估算仍停在阈值上方时同样暂停比例触发，直到观察到估算回落到阈值以下。
fn threshold_due(ctx: &StageContext, config: &CompactConfig, tokens: u64) -> bool {
    let Some(threshold) = threshold_tokens(ctx, config) else {
        return false;
    };
    if threshold == 0 {
        // 显式 0 阈值保留「有压力即触发」的强制语义。
        return tokens > 0;
    }
    if tokens < threshold {
        ctx.compact
            .token_tracker
            .write()
            .clear_post_compaction_estimate_below(tokens, threshold);
        return false;
    }
    if context_pressure::fixed_prefix_tokens(ctx) >= threshold {
        return false;
    }
    ctx.compact
        .token_tracker
        .read()
        .threshold_trigger_armed(threshold)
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
        .filter(|c| c.async_compact_enabled)
    {
        let settled = ctx
            .compact
            .token_tracker
            .read()
            .compaction_settled_for_current_sample();
        if (!settled || ctx.compact.pending_compact.has_job())
            && ctx.compact.pending_compact.start(ctx, config)?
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
        .filter(|c| c.async_compact_enabled)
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
                if !ctx
                    .session
                    .transcript
                    .read()
                    .compaction_commit_state()
                    .is_uncertain() =>
            {
                if matches!(error, AgentError::Interrupted) {
                    return Err(error);
                }
                tracing::warn!(
                    %error,
                    "discarded asynchronous summary; the original history was retained"
                );
                if over {
                    tracing::warn!(
                        tokens,
                        available,
                        "summary was discarded and the request still exceeds the input budget; forwarding to the provider"
                    );
                }
                Ok(CompactOutput { compacted: false })
            }
            Err(error) => Err(error),
        };
    }
    let due = threshold_due(ctx, config, tokens);
    let resident = !due && !over && config.max_resident_history_bytes > 0 && {
        let active_own_bytes = ctx.session.transcript.read().active_own_reserved_bytes() as u64;
        ctx.compact
            .token_tracker
            .write()
            .should_trigger_resident_budget(active_own_bytes, config.max_resident_history_bytes)
    };
    let settled = ctx
        .compact
        .token_tracker
        .read()
        .compaction_settled_for_current_sample();
    if (over || due || resident) && settled && !ctx.compact.pending_compact.has_job() {
        if over {
            tracing::warn!(
                tokens,
                available,
                "request still exceeds the input budget without a further safe reduction; forwarding to the provider"
            );
        }
        return Ok(CompactOutput { compacted: false });
    }
    if over || due || resident {
        {
            let mut tracker = ctx.compact.token_tracker.write();
            if let Some(key) = tracker.pressure_sample_key() {
                if !over && tracker.is_pressure_sample_consumed(key) {
                    return Ok(CompactOutput { compacted: false });
                }
                tracker.consume_pressure_sample(key);
            }
        }
        let scheduled = ctx.compact.pending_compact.start(ctx, config)?;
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
                "request exceeds the input budget without a compactable history; forwarding to the provider"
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
    ctx.compact
        .token_tracker
        .write()
        .record_post_compaction_estimate(tokens);
    let Some(config) = ctx
        .compact
        .compact_config
        .as_ref()
        .filter(|c| c.async_compact_enabled)
    else {
        if over {
            tracing::warn!(
                tokens,
                available,
                "request still exceeds the input budget with automatic compaction disabled; forwarding to the provider"
            );
        }
        ctx.compact.token_tracker.write().mark_compaction_settled();
        return Ok(());
    };
    if !over {
        ctx.compact.token_tracker.write().mark_compaction_settled();
        return Ok(());
    }
    if tokens < previous && ctx.compact.pending_compact.start(ctx, config)? {
        return Err(AgentError::CompactPending);
    }
    tracing::warn!(
        tokens,
        available,
        "request still exceeds the input budget without a further safe reduction; forwarding to the provider"
    );
    ctx.compact.token_tracker.write().mark_compaction_settled();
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
        let (saved, affected, before) = MessageTranscript::commit_async_compaction_lifecycle(
            &ctx.session.transcript,
            |current| {
                let prepared = job.snapshot.prepare(current, &summary)?;
                ctx.compact.pending_compact.validate(&job)?;
                let before = current.visible_messages().len();
                Ok((prepared.change, (prepared.saved, prepared.affected, before)))
            },
        )
        .await?;
        Ok::<_, AgentError>((summary, saved, affected, before))
    }
    .await;
    let (summary, saved, affected, before) = match result {
        Ok(value) => value,
        Err(error) => {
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
        tracker.mark_compaction_settled();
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
