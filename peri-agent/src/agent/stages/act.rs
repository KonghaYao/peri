//! Act 阶段 — 工具执行或回答
//!
//! 根据 Reason 结果决定：
//! - 有 tool_calls → 通过 `crate::agent::stages::tool_dispatch::dispatch_tools` 并发执行 + 写入 transcript
//! - 无 tool_calls → 提交响应；截断响应不触发完成 hook，由 loop 决定有界续跑

use crate::agent::events_v2::{RenderEvent, StateEvent};
use crate::agent::stages::context::StageContext;

use crate::agent::stages::ActInput;
use crate::agent::stages::ActOutput;
use crate::error::AgentResult;

/// emit StepCommitted（迭代边界提交信号）：从 transcript 读快照，供成功/失败路径共用，
/// 保证 TUI committed 视图与 transcript 一致（S5.3：run_after_agent / dispatch_tools
/// 失败时最终回答或工具结果可能已写入 transcript，必须提交迭代边界再传播错误）。
async fn emit_turn_completed(ctx: &StageContext) {
    let finalized_messages = ctx.session.transcript.read().visible_snapshot();
    let outcome = ctx
        .runtime
        .event_bus
        .emit_render_reliable(RenderEvent::StepCommitted {
            attempt_id: ctx.attempt_id().clone(),
            agent_id: ctx.session.agent_id,
            steps: ctx.session.turn.current_step(),
            elapsed_secs: 0.0,
            finalized_messages,
        })
        .await;
    if outcome == peri_acp_types::event_v2::EmitOutcome::Closed {
        tracing::warn!(attempt_id = %ctx.attempt_id(), "StepCommitted 接收端关闭；总线已记录需重同步");
    }
}

fn emit_goal_snapshot(ctx: &StageContext) {
    let Some(controller) = &ctx.goal_controller else {
        return;
    };
    let goal = controller.snapshot();
    ctx.runtime.event_bus.emit_state(StateEvent::GoalSnapshot {
        attempt_id: ctx.attempt_id().clone(),
        agent_id: ctx.session.agent_id,
        objective: goal.objective,
        status: goal.status,
        token_budget: goal.token_budget,
        tokens_used: goal.tokens_used,
        time_used_seconds: goal.time_used_seconds,
        continuation_count: goal.continuation_count,
        blocked_reason: goal.blocked_reason,
    });
}

/// 有效响应提交后结清本次请求的后台结果。
///
/// 先等待持久化 barrier：只有正文确实落盘，主模型响应才算有效提交。barrier 失败
/// 时保留处理责任（Blocked）并把本次执行判失败，不得把未落盘内容当成已覆盖。
async fn settle_result_receipt(
    ctx: &StageContext,
    receipt: Option<&crate::session::async_result_mailbox::RequestReceipt>,
    response_id: Option<crate::messages::MessageId>,
    exposure: &crate::agent::compact_v2::exposure::RequestExposure,
) -> AgentResult<()> {
    let flush_tx = ctx.session.transcript.read().persist_tx_handle();
    if let Some(tx) = flush_tx {
        if let Err(error) = crate::session::MessageTranscript::flush_via_tx(&tx).await {
            if let Some(receipt) = receipt {
                ctx.session.async_result_mailbox.block_attempt(
                    receipt,
                    "act",
                    &format!("transcript persistence barrier failed: {error:#}"),
                );
            }
            return Err(crate::error::AgentError::Other(anyhow::anyhow!(
                "transcript persistence barrier failed after model response: {error:#}"
            )));
        }
    }
    ctx.compact.exposure.lock().confirm(exposure);
    let Some(receipt) = receipt else {
        return Ok(());
    };
    if let Err(error) = ctx
        .session
        .async_result_mailbox
        .cover_after_commit(receipt, response_id)
    {
        // Stop/挂起或另一个 attempt 已接管：责任不由本次响应结清，本轮也不因此失败。
        tracing::warn!(
            request_id = %receipt.request_id(),
            error = %error,
            "async result receipt is no longer current; coverage deferred"
        );
    }
    Ok(())
}

/// 运行 Act 阶段
pub async fn run_act(input: ActInput) -> AgentResult<ActOutput> {
    let ctx = &input.context;
    let has_tool_calls = input.reasoning.needs_tool_call();

    tracing::trace!(
        step = ctx.session.turn.current_step(),
        has_tool_calls,
        "Act 阶段"
    );

    // emit StateSnapshot：每次 Act 阶段都推送，无论有无工具调用。
    // 消费方（TUI 状态栏等）据此实时刷新上下文使用率。
    let message_count = ctx.session.transcript.read().len();
    let context_budget = ctx.compact.context_budget.clone();
    let context_total_tokens = context_budget.as_ref().map(|b| b.context_window as u64);
    let (total_tokens, budget_pct) = match context_budget.as_ref() {
        Some(budget) => {
            // P1-3: 直接读 StageContext.token_tracker，无需经过 AgentContext 适配层
            let tracker = ctx.compact.token_tracker.read();
            let used = tracker.estimated_context_tokens().unwrap_or(0);
            let pct = tracker.context_usage_percent(budget.context_window);
            (used, pct)
        }
        None => (0, None),
    };
    ctx.runtime.event_bus.emit_state(StateEvent::StateSnapshot {
        attempt_id: ctx.attempt_id().clone(),
        agent_id: ctx.session.agent_id,
        message_count,
        total_tokens,
        current_step: ctx.session.turn.current_step(),
        consecutive_failures: ctx
            .compact
            .consecutive_failures
            .load(std::sync::atomic::Ordering::Relaxed),
        budget_pct,
        context_total_tokens,
    });

    if has_tool_calls {
        // 工具调用路径：dispatch_tools 处理审批 + 并发执行 + 写入 transcript
        let cancel = ctx.session.turn.cancel_token.clone();
        let outcome = match crate::agent::stages::tool_dispatch::dispatch_tools(
            ctx,
            &input.reasoning,
            &input.catalog,
            &cancel,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                // 镜像修复（S5.3）：dispatch 失败（cancel / middleware 错误）时
                // transcript 可能已含本轮消息（阶段 B 提交后），先 emit StepCommitted
                // 再传播错误，保持 TUI committed 视图与 transcript 一致。
                emit_turn_completed(ctx).await;
                emit_goal_snapshot(ctx);
                return Err(e);
            }
        };

        tracing::debug!(tool_count = outcome.results.len(), "Act 阶段执行了工具调用");

        // 迭代边界提交信号：emit StepCommitted 携带 transcript 快照，让 TUI 同步规范状态
        // （避免下一次迭代文本渲染在本次工具调用之前）
        //
        // 必须用 emit_render_reliable（而非 state 通道）——StepCommitted 与同迭代的
        // TextChunk/ToolStarted/ToolEnded 共享 render_tx 通道，FIFO 保证顺序。
        // 若放到 state_tx 独立通道，TUI forwarder 的 biased select! 会优先消费
        // 下一迭代的 TextChunk，把本轮 StepCommitted 拖到后面，导致 partial 混合
        // 两轮内容，渲染出"新文本在旧工具之前"的顺序错乱（详见 RenderEvent::StepCommitted）。
        emit_turn_completed(ctx).await;
        emit_goal_snapshot(ctx);
        if input.reasoning.stream_interruption.is_none() {
            settle_result_receipt(ctx, input.receipt.as_ref(), None, &input.exposure).await?;
            ctx.compact
                .exposure
                .lock()
                .confirm_closed(closed_calls(&outcome.results));
        }

        Ok(ActOutput {
            has_tool_calls: true,
            final_answer: None,
        })
    } else {
        // 最终回答路径：写入 transcript + emit TextChunk + StateSnapshot
        let final_answer = input
            .reasoning
            .final_answer
            .clone()
            .unwrap_or_else(|| input.reasoning.thought.clone());

        // 写入 AI 消息（如果 source_message 存在则用它，否则用 final_answer 构造）
        let ai_msg = input.reasoning.source_message.clone().unwrap_or_else(|| {
            crate::messages::BaseMessage::ai(crate::messages::MessageContent::text(
                final_answer.clone(),
            ))
        });
        let ai_msg_id = ai_msg.id();
        // 空内容不写入规范历史：中断无正文时只保留续跑提醒，不制造空 assistant
        // 消息——空 text block 会被 provider 拒绝（Anthropic 400），使本可续跑的
        // 断流变成下一轮硬失败。判空沿用 `MessageContent::is_empty()`（不 trim）。
        let committed = !ai_msg.message_content().is_empty();
        if committed {
            ctx.session.transcript.write().append(ai_msg);
        } else if let Some(receipt) = input.receipt.as_ref() {
            // 空回复没有有效提交：保留责任并显式阻塞，不能让 InFlight 永久占用。
            ctx.session.async_result_mailbox.block_attempt(
                receipt,
                "act",
                "empty final response was not committed",
            );
        }

        // 非流式时 emit TextChunk（流式由 LLM 适配器直接 emit）
        if !input.reasoning.streamed && !final_answer.trim().is_empty() {
            ctx.runtime.event_bus.emit_render(RenderEvent::TextChunk {
                attempt_id: ctx.attempt_id().clone(),
                agent_id: ctx.session.agent_id,
                // 与写入 transcript 的消息 ID 对齐（ACP 标准 messageId 语义）
                message_id: ai_msg_id,
                chunk: final_answer.clone(),
            });
        }

        // 截断的正文/思考仍是事实，但不是最终回答；不能触发 Stop/Goal 完成 hook。
        if input.reasoning.stop_reason == peri_model::StopReason::MaxTokens
            || input.reasoning.stop_reason == peri_model::StopReason::Continue
            || input.reasoning.stream_interruption.is_some()
        {
            emit_turn_completed(ctx).await;
            emit_goal_snapshot(ctx);
            return Ok(ActOutput {
                has_tool_calls: false,
                final_answer: None,
            });
        }

        // 构造 AgentOutput 并触发 after_agent（允许 middleware 修改输出）
        let mut output = crate::agent::react::AgentOutput::new(
            final_answer.clone(),
            ctx.session.turn.current_step(),
        );
        output.tool_calls = input
            .reasoning
            .tool_calls
            .iter()
            .map(|tc| {
                (
                    tc.clone(),
                    crate::agent::react::ToolResult::success(&tc.id, &tc.name, ""),
                )
            })
            .collect();

        let output_after =
            match crate::agent::stages::middleware_runner::run_after_agent(ctx, output).await {
                Ok(output) => output,
                Err(e) => {
                    // S5.3：最终回答已 append 到 transcript（:97），先 emit StepCommitted
                    // （从 transcript 读快照，RwLock 无死锁风险——append 已释放锁），
                    // 再传播错误，避免 TUI committed 视图与 transcript/持久化不一致。
                    emit_turn_completed(ctx).await;
                    emit_goal_snapshot(ctx);
                    return Err(e);
                }
            };

        // 迭代边界提交信号：emit StepCommitted 携带 transcript 快照（含本轮最终回答）
        //
        // 必须走可靠 render FIFO（详见上方工具路径注释），不能迁到独立 state 通道。
        emit_turn_completed(ctx).await;
        emit_goal_snapshot(ctx);

        // 只有真正写入正文的最终回答才是有效提交；空响应、截断与中断都不结清。
        if committed {
            settle_result_receipt(
                ctx,
                input.receipt.as_ref(),
                Some(ai_msg_id),
                &input.exposure,
            )
            .await?;
        }

        Ok(ActOutput {
            has_tool_calls: false,
            final_answer: Some(output_after.text),
        })
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "act_test.rs"]
mod tests;

// Retention controls reuse, never completion. Only typed terminal evidence closes a call.
fn closed_calls(
    results: &[(
        crate::agent::react::ToolCall,
        crate::agent::react::ToolResult,
    )],
) -> Vec<String> {
    use crate::tools::ToolExecutionStatus;
    results
        .iter()
        .filter_map(|(call, result)| {
            if result.effective_error_code.is_some() || result.rejection_cause.is_some() {
                return None;
            }
            result
                .execution
                .as_ref()
                .filter(|evidence| {
                    evidence.task_id.is_none()
                        && matches!(
                            evidence.status,
                            ToolExecutionStatus::Completed
                                | ToolExecutionStatus::Failed
                                | ToolExecutionStatus::Cancelled
                        )
                })
                .map(|_| call.id.clone())
        })
        .collect()
}
