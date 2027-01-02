use super::{context_pressure, pending, CompactReason};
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

fn resident_over_budget(ctx: &StageContext, config: &CompactConfig) -> bool {
    config.max_resident_history_bytes > 0
        && ctx.session.transcript.read().active_own_reserved_bytes() as u64
            > config.max_resident_history_bytes
}

/// 摘要失败被丢弃后复核当前是否仍超输入预算（用于决定继续请求还是暴露错误）。
pub(super) fn current_over_budget(ctx: &StageContext) -> bool {
    if ctx.compact.context_budget.is_some() {
        if let Err(error) = context_pressure::refresh(ctx) {
            tracing::warn!(%error, "pressure refresh failed after compact discard");
        }
    }
    let (tokens, available) = pressure(ctx);
    tokens > available
}

/// 比例阈值触发：估算达到阈值即触发，不因固定请求前缀（含小窗口冻结 system +
/// 工具定义）已越过阈值而推迟到硬顶。压缩后估算仍高于阈值不暂停比例触发，
/// 同一个压力样本由 settled/样本去重保证只调度一次；新的正增长会再次触发并
/// 在 65% 继续压缩，直到真实估算回落。
fn threshold_due(ctx: &StageContext, config: &CompactConfig, tokens: u64) -> bool {
    let Some(threshold) = threshold_tokens(ctx, config) else {
        return false;
    };
    if threshold == 0 {
        // 显式 0 阈值保留「有压力即触发」的强制语义。
        return tokens > 0;
    }
    tokens >= threshold
}

fn async_config(ctx: &StageContext) -> Option<&CompactConfig> {
    ctx.compact
        .compact_config
        .as_ref()
        .filter(|config| config.async_compact_enabled)
}

fn over_budget_error(ctx: &StageContext, tokens: u64, full_attempts: u32) -> AgentError {
    AgentError::CompactBudgetUnrecovered {
        input_tokens: u32::try_from(tokens).unwrap_or(u32::MAX),
        context_window: window_tokens(ctx)
            .and_then(|window| u32::try_from(window).ok())
            .unwrap_or(0),
        full_attempts,
    }
}

/// Recovery annotations are rebuilt after tool permissions are pinned. They
/// can make the final projection larger than the cached history. When that
/// request exceeds the input budget, the turn must wait for a reduction; it is
/// never forwarded to the provider over budget.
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
    let over = input_tokens > available;
    if !over {
        // A ready slot must be activated before sending a request rendered from
        // the old view; the Runtime publishes it and resumes this request.
        if ctx.compact.pending_compact.has_ready() {
            return Err(AgentError::CompactPending);
        }
        return Ok(());
    }
    if ctx.session.turn.is_cancelled() {
        return Err(AgentError::Interrupted);
    }
    if ctx.compact.pending_compact.has_job() {
        return Err(AgentError::CompactPending);
    }
    let Some(config) = async_config(ctx) else {
        return Err(over_budget_error(ctx, input_tokens, 0));
    };
    let settled = ctx
        .compact
        .token_tracker
        .read()
        .compaction_settled_for_current_sample();
    if !settled
        && ctx
            .compact
            .pending_compact
            .start(ctx, config, CompactReason::Over)?
    {
        return Err(AgentError::CompactPending);
    }
    tracing::warn!(
        input_tokens,
        available,
        "final request exceeds the input budget without a safe reduction"
    );
    Err(over_budget_error(ctx, input_tokens, 1))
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
    if let Some(job) = ctx.compact.pending_compact.take_ready() {
        let reason = job.reason();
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
                let needs_reduction =
                    reason == CompactReason::Over || over || current_over_budget(ctx);
                if needs_reduction {
                    // A changed replaced prefix may be re-summarized once from
                    // the current snapshot; another miss is an explicit error.
                    if crate::agent::compact_v2::handoff::is_stale_history(&error)
                        && ctx.compact.pending_compact.claim_over_retry()
                    {
                        if let Some(config) = async_config(ctx) {
                            if ctx.compact.pending_compact.start(
                                ctx,
                                config,
                                CompactReason::Over,
                            )? {
                                return Err(AgentError::CompactPending);
                            }
                        }
                    }
                    return Err(error);
                }
                Ok(CompactOutput { compacted: false })
            }
            Err(error) => Err(error),
        };
    }
    let Some(config) = async_config(ctx) else {
        if over {
            return Err(over_budget_error(ctx, tokens, 0));
        }
        return Ok(CompactOutput { compacted: false });
    };
    if over {
        if ctx.compact.pending_compact.has_job() {
            return Err(AgentError::CompactPending);
        }
        let settled = ctx
            .compact
            .token_tracker
            .read()
            .compaction_settled_for_current_sample();
        if !settled
            && ctx
                .compact
                .pending_compact
                .start(ctx, config, CompactReason::Over)?
        {
            return Err(AgentError::CompactPending);
        }
        tracing::warn!(
            tokens,
            available,
            "request exceeds the input budget without a compactable history"
        );
        return Err(over_budget_error(ctx, tokens, 1));
    }
    let due = threshold_due(ctx, config, tokens);
    let resident = !due && resident_over_budget(ctx, config);
    if !due && !resident {
        return Ok(CompactOutput { compacted: false });
    }
    if ctx.compact.pending_compact.has_job() {
        return Ok(CompactOutput { compacted: false });
    }
    let settled = ctx
        .compact
        .token_tracker
        .read()
        .compaction_settled_for_current_sample();
    if settled {
        return Ok(CompactOutput { compacted: false });
    }
    {
        let mut tracker = ctx.compact.token_tracker.write();
        if let Some(key) = tracker.pressure_sample_key() {
            if tracker.is_pressure_sample_consumed(key) {
                return Ok(CompactOutput { compacted: false });
            }
            tracker.consume_pressure_sample(key);
        }
    }
    let reason = if due {
        CompactReason::Proportional
    } else {
        CompactReason::Resident
    };
    ctx.compact.pending_compact.start(ctx, config, reason)?;
    Ok(CompactOutput { compacted: false })
}

pub(super) fn check_after_publish(ctx: &StageContext, previous: u64) -> AgentResult<()> {
    // Only an over-budget request may wait for another reduction; due/resident
    // compaction is background work and must never backpressure the loop.
    if ctx.session.turn.is_cancelled() {
        return Err(AgentError::Interrupted);
    }
    if ctx.compact.context_budget.is_some() {
        context_pressure::refresh(ctx)?;
    }
    let (tokens, available) = pressure(ctx);
    let over = tokens > available;
    if !over {
        ctx.compact.token_tracker.write().mark_compaction_settled();
        return Ok(());
    }
    let Some(config) = async_config(ctx) else {
        ctx.compact.token_tracker.write().mark_compaction_settled();
        tracing::warn!(
            tokens,
            available,
            "request still exceeds the input budget with automatic compaction disabled"
        );
        return Err(over_budget_error(ctx, tokens, 1));
    };
    if tokens < previous
        && ctx
            .compact
            .pending_compact
            .start(ctx, config, CompactReason::Over)?
    {
        return Err(AgentError::CompactPending);
    }
    tracing::warn!(
        tokens,
        available,
        "request still exceeds the input budget without a further safe reduction"
    );
    ctx.compact.token_tracker.write().mark_compaction_settled();
    Err(over_budget_error(ctx, tokens, 1))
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
        let (affected, before) = MessageTranscript::commit_async_compaction_lifecycle(
            &ctx.session.transcript,
            |current| {
                let prepared = job.snapshot.prepare(current, job.slot_id, &summary)?;
                ctx.compact.pending_compact.validate(&job)?;
                let before = current.visible_messages().len();
                Ok((prepared.change, (prepared.affected, before)))
            },
        )
        .await?;
        Ok::<_, AgentError>((summary, affected, before))
    }
    .await;
    let (summary, affected, before) = match result {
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
    ctx.compact.pending_compact.reset_over_retry();
    ctx.model_view.release();
    // The host refreshes its frozen prompt only after a confirmed history
    // publication. This port does not invoke any middleware lifecycle hooks.
    ctx.runtime.middleware_chain.refresh_frozen_snapshot().await;
    let (before_tokens, cache_hit_rate_before, previous) = {
        let mut tracker = ctx.compact.token_tracker.write();
        let before = (
            tracker.estimated_context_tokens().unwrap_or(0),
            tracker.cache_hit_rate(),
            tracker.local_request_estimate().unwrap_or(0),
        );
        tracker.reset();
        before
    };
    // 发布后刷新模型视图：事件与提示使用刷新后的真实压缩后估算（生成期新增内容
    // 也计入），不再用发布时 before 减去冻结前缀的本地节省量虚报回落。刷新失败时
    // 不伪造回落，保持 before 值并交由调用方 check_after_publish 再次刷新暴露错误。
    let refreshed = if ctx.compact.context_budget.is_some() {
        match context_pressure::refresh(ctx) {
            Ok(_) => true,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "post-compaction refresh failed before publishing compact event"
                );
                false
            }
        }
    } else {
        false
    };
    let after_tokens = if refreshed {
        ctx.compact
            .token_tracker
            .read()
            .estimated_context_tokens()
            .unwrap_or(before_tokens)
    } else {
        before_tokens
    };
    let saved_tokens = before_tokens.saturating_sub(after_tokens);
    ctx.compact.token_tracker.write().mark_compaction_settled();
    tracing::info!(
        step,
        before_tokens,
        after_tokens,
        saved_tokens,
        affected_count = affected,
        agent_id = %ctx.session.agent_id,
        session_id = ?ctx.project_session_id(),
        "published asynchronous compact"
    );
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
            estimated_tokens_saved: saved_tokens,
            estimated_tokens_before: before_tokens,
            estimated_tokens_after: after_tokens,
            changed_messages: affected,
            changed_fields: affected,
            no_op_candidates: 0,
            full_escalation_reason: None,
            cache_hit_rate_before,
            outcome: CompactOutcome::Applied,
        });
    Ok(previous)
}
