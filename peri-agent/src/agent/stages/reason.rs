//! Reason 阶段 — LLM 推理
//!
//! 流程：catalog → 目录准备 → 最终压力检查 → snapshot → LlmCallStart →
//!       LLM.generate_reasoning（与 cancel 竞争）→ LlmCallEnd

use crate::agent::events_v2::{AttemptErrorReason, ObserveEvent};
use crate::agent::react::{Reasoning, StreamingContext};

use crate::agent::stages::ReasonInput;
use crate::agent::stages::ReasonOutput;
use crate::error::{AgentError, AgentResult};

use crate::messages::MessageId;
use crate::session::user_input_mailbox::ModelRequestGuard;
use std::ops::ControlFlow;

pub async fn run_reason(input: ReasonInput) -> AgentResult<ReasonOutput> {
    // Standalone stage callers own their input snapshot. The RCRA runner can also
    // return to Receive before committing to a model request.
    match run_reason_with_admission(input, None).await? {
        ControlFlow::Continue((output, _)) => Ok(output),
        ControlFlow::Break(_) => unreachable!("standalone Reason does not defer to Receive"),
    }
}

pub(super) async fn run_reason_with_admission(
    input: ReasonInput,
    missing: Option<&[MessageId]>,
) -> AgentResult<ControlFlow<Vec<MessageId>, (ReasonOutput, Option<ModelRequestGuard>)>> {
    let ctx = &input.context;
    let step = ctx.session.turn.current_step();
    let attempt_id = ctx.attempt_id();
    let agent_id = ctx.session.agent_id;

    tracing::trace!(step, has_tool_calls = input.has_tool_calls, "Reason 阶段");

    // 准备阶段的全部退出路径（hook 错误、提前取消、取快照失败）都不得把整份正文留在
    // 缓存槽里：入口持有作用域守卫，函数退出时统一释放，不必在每个返回点手写 release。
    let _view_release = ctx.model_view.release_guard();

    // 固定准备阶段之前的视图，压缩引起的估算下降本身不触发第二次评估。
    crate::agent::stages::compact::context_pressure::refresh(ctx)?;

    // hooks 前的 canonical 修订：准备阶段新增历史是驻留预算补检的独立证据，
    // 不要求投影 token 增长（例如低 token 但大正文）。

    // Apply a new session capability generation only at the Reason boundary.
    let refreshed = match ctx.runtime.tool_catalog.refresh() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!(error = %error, "tool catalog refresh failed; retaining previous snapshot");
            ctx.runtime.tool_catalog.snapshot()
        }
    };
    *ctx.runtime.tools.write() = refreshed.tool_map();
    crate::agent::stages::middleware_runner::run_before_reason_catalog(ctx).await?;

    let catalog = {
        let working = ctx.runtime.tools.read();
        ctx.runtime
            .tool_catalog
            .pin_working_tools(&working)
            .map_err(|error| AgentError::Other(anyhow::Error::new(error)))?
    };

    // Validate restored recovery dependencies against the final permission-filtered catalog,
    // including previously archived exchanges. Do not bypass a removed tool.
    crate::agent::stages::archive_capability::validate(ctx, &catalog).await?;
    // The pinned catalog can change request size even when history is unchanged.
    crate::agent::stages::compact::run_compact_core(crate::agent::stages::CompactInput {
        context: ctx.clone(),
        has_tool_calls: input.has_tool_calls,
    })
    .await?;
    let (messages_snapshot, receipt) = {
        let guard = ctx.session.transcript.read();
        let capabilities = ctx.runtime.llm.provider_capabilities();
        let view = ctx.model_view.view(&guard, &capabilities)?;
        ctx.model_view.release();
        let view = refresh_request_recovery(view, ctx, &guard, &catalog);
        let receipt = guard.request_receipt(&view)?;
        (view, Some(receipt))
    };

    let tools_owned: Vec<std::sync::Arc<dyn crate::tools::BaseTool>> = catalog
        .tools
        .values()
        .map(|entry| std::sync::Arc::clone(&entry.tool))
        .collect();
    let tool_refs: Vec<&dyn crate::tools::BaseTool> = tools_owned
        .iter()
        .filter(|t| t.is_direct() && t.visible_to_model())
        .map(|t| t.as_ref())
        .collect();
    // 绑定最终发送视图，不能使用 Compact 前或 目录准备 前的估算来结清增长。
    let pinned = ctx.runtime.llm.pin_request_prompt()?;
    let llm = pinned.as_deref().unwrap_or(ctx.runtime.llm.as_ref());
    let request_estimate = llm.estimate_request_tokens(&messages_snapshot, &tool_refs);
    let suffix = if pinned.is_some() {
        llm.estimate_request_tokens(&[], &[])
            .saturating_sub(ctx.runtime.llm.estimate_request_tokens(&[], &[]))
    } else {
        0
    };
    ctx.compact.token_tracker.write().bind_prompt_suffix(suffix);
    super::compact::admit_final_request(ctx, request_estimate)?;
    ctx.compact
        .token_tracker
        .write()
        .begin_request(request_estimate);
    // 工具数量与名称追踪（调试用；默认 filter 下不写盘）
    tracing::debug!(
        step,
        tool_count = tool_refs.len(),
        tool_names = ?tool_refs.iter().map(|t| t.name()).collect::<Vec<_>>(),
        msg_count = messages_snapshot.len(),
        "Reason 阶段：准备调用 LLM"
    );

    // 构造 StreamingContext：LLM 适配器（AgentModelBridge）在流式解析过程中
    // 直接 emit v2 RenderEvent/ObserveEvent（v1 ExecutorEvent 流式中间态已退役，
    // v1 兼容映射仅保留在 ACP 协议序列化面）。身份（attempt_id/agent_id）随上下文注入。
    let streaming = Some(StreamingContext {
        event_bus: std::sync::Arc::clone(&ctx.runtime.event_bus),
        attempt_id: attempt_id.clone(),
        agent_id,
        cancel: tokio_util::sync::CancellationToken::clone(&ctx.session.turn.cancel_token),
        call_context: ctx.model_call_context("reason", format!("reason:{step}")),
    });

    let start_tools: Vec<crate::tools::ToolDefinition> =
        tool_refs.iter().map(|t| t.definition()).collect();
    // All asynchronous request preparation has finished. Admit the snapshot
    // before creating receipts or emitting a start event for an actual call.
    let mut steer_gate = if let Some(mailbox) = &ctx.session.user_input_mailbox {
        match mailbox.admit_model_request(missing.is_some(), missing.unwrap_or_default()) {
            Ok(guard) => Some(guard),
            Err(ids) => return Ok(ControlFlow::Break(ids)),
        }
    } else {
        None
    };
    ctx.runtime
        .event_bus
        .emit_observe(ObserveEvent::LlmCallStart {
            attempt_id: attempt_id.clone(),
            agent_id,
            step,
            messages: messages_snapshot.clone(),
            tools: start_tools,
        });

    let model_result = tokio::select! {
        biased;
        _ = ctx.session.turn.cancel_token.cancelled() => {
            return Err(AgentError::Interrupted);
        }
        result = llm.generate_reasoning_with_observed_body(&messages_snapshot, &tool_refs, streaming) => result,
    };
    let model_result = model_result.and_then(|output| match output.0.completion_error() {
        Some(error) => Err(AgentError::ModelError(error)),
        None => Ok(output),
    });
    // 独立调用和失败没有后续 Act。正常路径由循环在交接时关闭窗口。
    if missing.is_none() || model_result.is_err() {
        drop(steer_gate.take());
    }

    let model_result = if ctx.session.turn.is_cancelled() {
        Err(AgentError::Interrupted)
    } else {
        model_result
    };
    let (reasoning, observed_body): (Reasoning, Option<serde_json::Value>) = match model_result {
        Ok((r, body)) => (r, body),
        Err(e) => {
            tracing::error!(
                step,
                model = %ctx.runtime.llm.model_name(),
                error = %e,
                "LLM generate_reasoning 失败"
            );
            // LLM 报错时 emit LlmCallEnd，让消费者可见
            ctx.runtime
                .event_bus
                .emit_observe(ObserveEvent::LlmCallEnd {
                    attempt_id: attempt_id.clone(),
                    agent_id,
                    step,
                    model: ctx.runtime.llm.model_name(),
                    output: format!("ERROR: {}", e),
                    // 失败路径没有 provider usage：保持 None，不伪造 0。
                    usage: None,
                    request_id: None,
                });
            // AttemptError：通知 TUI 显示错误 SystemNote（v2_bridge → AgentExecutionFailed → 红色消息）
            // S1.3：LLM 内部自报 cancel（model_bridge.rs is_cancelled → Err(Interrupted)，
            // 外层 biased select 的 cancel 分支未必抢先，微竞态可达）必须映射为
            // Interrupted，不能吞成 LlmFailure（遥测分类错误）。
            let reason = match &e {
                AgentError::LlmHttpError { .. }
                | AgentError::LlmError(..)
                | AgentError::ModelError(..) => AttemptErrorReason::LlmFailure,
                AgentError::Interrupted => AttemptErrorReason::Interrupted,
                _ => AttemptErrorReason::LlmFailure,
            };
            ctx.runtime
                .event_bus
                .emit_observe(ObserveEvent::AttemptError {
                    attempt_id: attempt_id.clone(),
                    agent_id,
                    reason,
                    message: e.to_string(),
                });
            return Err(e);
        }
    };

    // emit LlmRequestPayload（仅发送 Model 的安全 observation body；复用本次
    // LLM 调用已构建的 request，见 generate_reasoning_with_observed_body）
    if let Some(body) = observed_body {
        ctx.runtime
            .event_bus
            .emit_observe(ObserveEvent::LlmRequestPayload {
                attempt_id: attempt_id.clone(),
                agent_id,
                step,
                body: std::sync::Arc::new(body),
            });
    }

    // emit LlmCallEnd：usage 原样透传 Option（provider 未返回时保持 None，
    // 不得用 0 占位；[TRAP] cache_read_input_tokens 缺失同样不得折叠成 0，
    // 否则 TUI 命中率与下游 coverage 都会把「未知」当成「零」）。
    // request_id 与 usage 来源独立（provider 可能不返回 usage 但返回 request_id），
    // 不得随 usage 一起丢弃。
    let usage = reasoning.usage.clone();
    let req_id = reasoning.request_id.clone();
    // output 改为结构化 JSON：包含 text、thinking、tool_calls、stop_reason
    // 与 v1 llm_step.rs:92-93 对齐：优先 final_answer，否则回退到 thought 作为 text
    let llm_output = {
        let text = reasoning
            .final_answer
            .clone()
            .unwrap_or_else(|| reasoning.thought.clone());
        // thinking 从 source_message 的 Reasoning block 提取，fallback 到 reasoning.thought
        let thinking = reasoning
            .source_message
            .as_ref()
            .and_then(|msg| {
                msg.content_blocks()
                    .iter()
                    .find_map(|b| b.as_reasoning().map(|s| s.to_string()))
            })
            .unwrap_or_else(|| reasoning.thought.clone());
        let output_value = serde_json::json!({
            "text": text,
            "thinking": thinking,
            "tool_calls": reasoning.tool_calls.iter().map(|tc| serde_json::json!({
                "id": tc.id,
                "name": tc.name,
                "input": tc.input,
            })).collect::<Vec<_>>(),
            "stop_reason": crate::agent::model_bridge::stop_reason_display(&reasoning.stop_reason),
        });
        serde_json::to_string(&output_value).unwrap_or_else(|_| {
            // fallback: 保留纯文本行为
            reasoning
                .final_answer
                .clone()
                .unwrap_or_else(|| reasoning.thought.clone())
        })
    };
    ctx.runtime
        .event_bus
        .emit_observe(ObserveEvent::LlmCallEnd {
            attempt_id: attempt_id.clone(),
            agent_id,
            step,
            model: reasoning.model.clone(),
            output: llm_output,
            usage,
            request_id: req_id,
        });

    // 累积 token_tracker（P0 #2 修复：v2 路径下 token tracker 从未累积）
    if let Some(ref usage) = reasoning.usage {
        ctx.compact.token_tracker.write().accumulate(usage);
    }

    if ctx.session.turn.cancel_token.is_cancelled() {
        return Err(AgentError::Interrupted);
    }

    let output = ReasonOutput {
        reasoning,
        catalog,
        messages_snapshot,
        receipt,
    };
    Ok(ControlFlow::Continue((output, steer_gate)))
}

/// 按当次最终工具目录重算硬记忆的可执行入口。
///
/// 只在请求里确实存在硬记忆时读取任务注册表 revision；目录未变时返回原 `Arc`，
/// 不复制正文，也不改写 canonical transcript。
fn refresh_request_recovery(
    view: std::sync::Arc<Vec<crate::messages::BaseMessage>>,
    ctx: &crate::agent::stages::StageContext,
    transcript: &crate::session::transcript::MessageTranscript,
    catalog: &crate::session::tool_catalog::SessionToolCatalogSnapshot,
) -> std::sync::Arc<Vec<crate::messages::BaseMessage>> {
    if !crate::agent::compact_v2::has_hard_memory(&view) {
        return view;
    }
    let tools = crate::agent::compact_v2::RecoveryTools::from_catalog(catalog);
    let scope = ctx.project_session_id();
    let live_revision = ctx
        .task_manager
        .as_ref()
        .map(|manager| manager.snapshot().revision);
    let (rebuilt, report) = crate::agent::compact_v2::refresh_recovery_memory(
        &view,
        transcript,
        &tools,
        scope.as_deref(),
        live_revision,
    );
    let Some(rebuilt) = rebuilt else {
        return view;
    };
    tracing::debug!(
        rendered = report.rendered,
        corrected = report.corrected,
        advanced = report.advanced,
        "Reason: 已按最终工具目录重算恢复入口"
    );
    std::sync::Arc::new(rebuilt)
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "reason_test.rs"]
mod tests;

#[cfg(test)]
#[path = "recovery_request_test.rs"]
mod recovery_request_tests;
