//! Tool dispatcher.

use super::{
    effective_dispatcher, AgentError, AgentResult, Arc, BaseMessage, BaseTool, CancellationToken,
    CanonicalToolInvocation, ExecutionEntryOrigin, HashMap, InvocationContext, Reasoning,
    RenderEvent, SessionToolCatalogSnapshot, SettledInvocation, StageContext, ToolCall,
    ToolCallRequest, ToolResult,
};

/// 连续失败检测阈值
pub(super) const CONSECUTIVE_FAILURE_THRESHOLD: u32 = 5;

/// session-owned canonical 执行入口：把一次执行（会话事实 + pinned catalog）投影为
/// [`EffectiveToolDispatcher`](peri_acp_types::tools::EffectiveToolDispatcher)。
///
/// 与 Act 批次走**同一条**管线（before-tool 规则 → 批准 → 执行 → after_tool），
/// 但调用方自带 `InvocationContext`（App / Host idle 入口由
/// [`InvocationContext::from_source`] 构造）。具体实现类型保持 crate 私有。
#[must_use]
pub fn invocation_dispatcher(
    ctx: InvocationContext,
    catalog: Arc<SessionToolCatalogSnapshot>,
) -> Arc<dyn crate::tools::EffectiveToolDispatcher> {
    Arc::new(effective_dispatcher::StageEffectiveToolDispatcher::new(
        ctx, catalog,
    ))
}

/// 分发结果
#[derive(Debug)]
#[must_use]
pub struct DispatchOutcome {
    /// 所有工具调用结果（顺序与 reasoning.tool_calls 一致）
    pub results: Vec<(ToolCall, ToolResult)>,
}

/// ToolInvoke 在 target 解析失败时尚未投影 canonical tool；与 policy/invoke 一致，
/// 不产生 render 副作用（避免 UI 仅展示误导性的 wrapper 行）。仅当目录把该名字
/// 解析为宿主代理时抑制；外部 MCP 同名工具与无法解析的名字保持成对 emit。
pub(super) fn should_emit_settled_tool_render(ctx: &StageContext, call: &ToolCall) -> bool {
    if !peri_acp_types::tool_proxy::is_invoke_proxy_name(&call.name) {
        return true;
    }
    let snapshot = ctx.runtime.tool_catalog.snapshot();
    let canonical = snapshot
        .aliases
        .get(&call.name.to_ascii_lowercase())
        .map_or(call.name.as_str(), String::as_str);
    match snapshot.tools.get(canonical) {
        Some(entry) => !peri_acp_types::tool_proxy::is_host_invoke_proxy(entry.tool.as_ref()),
        None => true,
    }
}

/// 为 middleware 前已结算的工具调用（解析失败、畸形 id 等）补全 render 事件。
///
/// 流式 Reason 可能已提前 emit `ToolStarted`；此处仍成对发送 Started/Ended，
/// TUI 侧对同 id 的 Started 做 upsert，Ended 负责结束 loading。
pub(super) fn emit_settled_tool_render(
    ctx: &StageContext,
    call: &ToolCall,
    result: &ToolResult,
    origin_message_id: crate::messages::MessageId,
) {
    let attempt_id = ctx.attempt_id();
    let agent_id = ctx.session.agent_id;
    ctx.runtime.event_bus.emit_render(RenderEvent::ToolStarted {
        attempt_id: attempt_id.clone(),
        agent_id,
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        input: call.input.clone(),
        origin_message_id: Some(origin_message_id),
        // 模型批次的工具调用归属于本次 LLM 调用的持久 assistant 消息。
        origin_readable: Some(true),
    });
    ctx.runtime.event_bus.emit_render(RenderEvent::ToolEnded {
        images: Vec::new(),
        attempt_id: attempt_id.clone(),
        agent_id,
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        output: result.output.clone(),
        is_error: result.is_error,
        subagent_failure: result.subagent_failure.clone(),
    });
}

const INVALID_CALL_IDS: &str =
    "malformed tool call id: ids must be non-empty and unique in the active history";

/// A batch the next model request could not pair must never reach a tool.
/// Only the active history participates, just as in model-view pairing.
fn call_positions<'a>(
    ctx: &StageContext,
    reasoning: &'a Reasoning,
) -> Result<HashMap<&'a str, usize>, DispatchOutcome> {
    let positions: HashMap<_, _> = reasoning
        .tool_calls
        .iter()
        .enumerate()
        .map(|(index, call)| (call.id.as_str(), index))
        .collect();
    let valid = positions.len() == reasoning.tool_calls.len()
        && !positions.keys().any(|id| id.trim().is_empty())
        && {
            let history = ctx.session.transcript.read();
            !history
                .entries()
                .iter()
                .filter(|entry| !history.is_excluded(entry.id()))
                .filter_map(|entry| entry.as_message())
                .any(|message| {
                    let BaseMessage::Ai {
                        content,
                        tool_calls,
                        ..
                    } = message
                    else {
                        return false;
                    };
                    tool_calls
                        .iter()
                        .any(|prior| positions.contains_key(prior.id.as_str()))
                        || crate::messages::tool_pairing::inline_tool_calls(content).any(|block| {
                            match block {
                                Ok((id, _, _)) => positions.contains_key(id),
                                // Historical malformed blocks cannot collide with a new call ID.
                                Err(_) => false,
                            }
                        })
                })
        };
    if valid {
        return Ok(positions);
    }
    // Keep one diagnostic per original position, including repeated IDs.
    let results = reasoning.tool_calls.iter().map(|call| {
        let result = ToolResult::error(&call.id, &call.name, INVALID_CALL_IDS);
        tracing::warn!(tool_call_id = %call.id, tool = %call.name, reason = %INVALID_CALL_IDS, "tool call resolution failed");
        if let Some(ai) = &reasoning.source_message {
            if should_emit_settled_tool_render(ctx, call) {
                emit_settled_tool_render(ctx, call, &result, ai.id());
            }
        }
        (call.clone(), result)
    }).collect();
    Err(DispatchOutcome { results })
}

/// 分发工具调用：审批 → 并发执行 → 收集结果 → 统一写入 transcript
pub async fn dispatch_tools(
    ctx: &StageContext,
    reasoning: &Reasoning,
    catalog: &Arc<SessionToolCatalogSnapshot>,
    cancel: &CancellationToken,
) -> AgentResult<DispatchOutcome> {
    let positions = match call_positions(ctx, reasoning) {
        Ok(positions) => positions,
        Err(diagnostics) => return Ok(diagnostics),
    };
    dispatch_indexed(ctx, reasoning, catalog, cancel, None, positions).await
}

pub(crate) async fn dispatch_with_receipt(
    ctx: &StageContext,
    reasoning: &Reasoning,
    catalog: &Arc<SessionToolCatalogSnapshot>,
    cancel: &CancellationToken,
    receipt: Option<crate::session::transcript::RequestReceipt>,
) -> AgentResult<DispatchOutcome> {
    let positions = match call_positions(ctx, reasoning) {
        Ok(positions) => positions,
        Err(diagnostics) => {
            return settle_invalid_batch(ctx, reasoning, cancel, receipt, diagnostics).await;
        }
    };
    dispatch_indexed(ctx, reasoning, catalog, cancel, receipt, positions).await
}

fn active_history_tool_ids(ctx: &StageContext) -> std::collections::HashSet<String> {
    let history = ctx.session.transcript.read();
    let mut ids = std::collections::HashSet::new();
    for message in history
        .entries()
        .iter()
        .filter(|entry| !history.is_excluded(entry.id()))
        .filter_map(|entry| entry.as_message())
    {
        let BaseMessage::Ai {
            content,
            tool_calls,
            ..
        } = message
        else {
            continue;
        };
        ids.extend(tool_calls.iter().map(|call| call.id.clone()));
        for block in crate::messages::tool_pairing::inline_tool_calls(content).flatten() {
            ids.insert(block.0.to_string());
        }
    }
    ids
}

/// Give every malformed or colliding call a replay-safe ID for the committed
/// error exchange; the model still receives one readable failure per call.
fn sanitize_tool_call_ids(
    reasoning: &Reasoning,
    history_ids: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut used = history_ids.clone();
    let mut ids = Vec::with_capacity(reasoning.tool_calls.len());
    for (index, call) in reasoning.tool_calls.iter().enumerate() {
        let original = call.id.as_str();
        if !original.trim().is_empty() && used.insert(original.to_string()) {
            ids.push(original.to_string());
            continue;
        }
        let mut candidate = format!("invalid_call_{index}");
        let mut suffix = 0usize;
        while !used.insert(candidate.clone()) {
            suffix += 1;
            candidate = format!("invalid_call_{index}_{suffix}");
        }
        ids.push(candidate);
    }
    ids
}

fn apply_step_tool_budget(ctx: &StageContext, results: &mut [SettledInvocation]) {
    if results.is_empty() {
        return;
    }
    let window = ctx
        .compact
        .context_budget
        .as_ref()
        .filter(|budget| budget.context_window > 0)
        .map(|budget| budget.context_window);
    let calls: Vec<(String, serde_json::Value)> = results
        .iter()
        .map(|settled| (settled.call.name.clone(), settled.call.input.clone()))
        .collect();
    let mut outputs: Vec<String> = results
        .iter_mut()
        .map(|settled| std::mem::take(&mut settled.result.output))
        .collect();
    let report =
        super::tool_output_budget::apply_single_step_tool_budget(&calls, &mut outputs, window);
    for (settled, output) in results.iter_mut().zip(outputs) {
        settled.result.output = output;
    }
    if report.truncated_results > 0 {
        tracing::debug!(
            budget_tokens = report.budget_tokens,
            original_tokens = report.original_tokens,
            final_tokens = report.final_tokens,
            truncated_results = report.truncated_results,
            "tool results truncated to the single-step budget"
        );
    }
}

async fn settle_invalid_batch(
    ctx: &StageContext,
    reasoning: &Reasoning,
    cancel: &CancellationToken,
    receipt: Option<crate::session::transcript::RequestReceipt>,
    diagnostics: DispatchOutcome,
) -> AgentResult<DispatchOutcome> {
    let history_ids = active_history_tool_ids(ctx);
    let sanitized_ids = sanitize_tool_call_ids(reasoning, &history_ids);
    let mut settled: Vec<_> = reasoning
        .tool_calls
        .iter()
        .zip(sanitized_ids)
        .map(|(call, id)| {
            let input = if call.input.is_object() {
                call.input.clone()
            } else {
                serde_json::json!({})
            };
            let call = ToolCall::new(id.clone(), call.name.clone(), input);
            let result = ToolResult::error(&id, &call.name, INVALID_CALL_IDS);
            SettledInvocation::unreported(call, result)
        })
        .collect();
    let requests: Vec<ToolCallRequest> = settled
        .iter()
        .map(|entry| {
            ToolCallRequest::new(
                entry.call.id.clone(),
                entry.call.name.clone(),
                entry.call.input.clone(),
            )
        })
        .collect();
    let mut ai_msg = BaseMessage::ai_with_tool_calls(
        reasoning.final_answer.clone().unwrap_or_default(),
        requests,
    );
    if let Some(source) = &reasoning.source_message {
        if ctx.session.transcript.read().get(source.id()).is_none() {
            ai_msg = ai_msg.with_message_id(source.id());
        }
    }
    let settled_flag = !cancel.is_cancelled() && reasoning.stream_interruption.is_none();
    receipt
        .filter(|_| settled_flag)
        .unwrap_or_default()
        .bind(&mut ai_msg);
    apply_step_tool_budget(ctx, &mut settled);
    let mut exchange = Vec::with_capacity(1 + settled.len());
    exchange.push(ai_msg);
    for entry in &settled {
        exchange.push(crate::agent::stages::tool_dispatch::execution::settled_tool_message(entry));
    }
    crate::session::MessageTranscript::commit_tool_exchange(&ctx.session.transcript, exchange)
        .await?;
    {
        let mut tracker = ctx.compact.token_tracker.write();
        for entry in &settled {
            tracker.add_estimated_tool_tokens(&entry.result.output);
        }
    }
    handle_consecutive_failures(ctx, &settled).await;
    if cancel.is_cancelled() {
        return Err(AgentError::Interrupted);
    }
    let results = diagnostics
        .results
        .into_iter()
        .zip(settled)
        .map(|((original_call, _), settled)| (original_call, settled.result))
        .collect();
    Ok(DispatchOutcome { results })
}

// The ID index is already unique. Verify that the assistant exchange we
// commit can actually replay the same calls before any sibling is approved.
fn validate_exchange(
    ctx: &StageContext,
    assistant: &BaseMessage,
    calls: &[ToolCall],
) -> AgentResult<()> {
    use crate::agent::model_bridge::AgentModelBridge;
    use crate::messages::{ContentBlock, MessageContent};

    if ctx.session.transcript.read().get(assistant.id()).is_some() {
        return Err(AgentError::LlmError(
            "assistant message was already committed".into(),
        ));
    }
    if matches!(assistant.message_content(), MessageContent::Raw(_))
        || calls.iter().any(|call| !call.input.is_object())
        || !assistant
            .tool_calls()
            .iter()
            .map(|c| (&c.id, &c.name, &c.arguments))
            .eq(calls.iter().map(|c| (&c.id, &c.name, &c.input)))
    {
        return Err(AgentError::LlmError(
            "assistant tool calls cannot be replayed as requested".into(),
        ));
    }
    if let MessageContent::Blocks(blocks) = assistant.message_content() {
        // Responses accepts a separate call list, but an inline projection, if
        // present, must cover the whole batch in the same order on replay.
        let mut embedded = blocks
            .iter()
            .filter_map(ContentBlock::as_tool_use)
            .peekable();
        if embedded.peek().is_some()
            && !embedded.eq(calls
                .iter()
                .map(|call| (call.id.as_str(), call.name.as_str(), &call.input)))
        {
            return Err(AgentError::LlmError(
                "assistant tool_use blocks do not match the requested batch".into(),
            ));
        }
        if blocks.iter().any(|block| {
            matches!(
                block,
                ContentBlock::Unknown(_) | ContentBlock::ToolResult { .. }
            )
        }) {
            // Reuse the bridge's rules for opaque and nested blocks, including
            // redacted reasoning. Ordinary calls need no extra request copy.
            AgentModelBridge::convert_messages(std::slice::from_ref(assistant))?;
        }
    }
    Ok(())
}

async fn dispatch_indexed(
    ctx: &StageContext,
    reasoning: &Reasoning,
    catalog: &Arc<SessionToolCatalogSnapshot>,
    cancel: &CancellationToken,
    receipt: Option<crate::session::transcript::RequestReceipt>,
    positions: HashMap<&str, usize>,
) -> AgentResult<DispatchOutcome> {
    let attempt_id = ctx.attempt_id();
    let agent_id = ctx.session.agent_id;

    let tc_reqs: Vec<ToolCallRequest> = reasoning
        .tool_calls
        .iter()
        .map(|tc| ToolCallRequest::new(tc.id.clone(), tc.name.clone(), tc.input.clone()))
        .collect();
    let mut ai_msg = reasoning
        .source_message
        .clone()
        .unwrap_or_else(|| BaseMessage::ai_with_tool_calls(reasoning.thought.clone(), tc_reqs));
    validate_exchange(ctx, &ai_msg, &reasoning.tool_calls)?;
    let ai_msg_id = ai_msg.id();

    // emit AI 工具前文本（非流式；流式由 LLM 适配器通过 StreamingContext emit）
    if !reasoning.streamed && !reasoning.thought.trim().is_empty() {
        ctx.runtime.event_bus.emit_render(RenderEvent::TextChunk {
            attempt_id: attempt_id.clone(),
            agent_id,
            // 与 ai_msg（随后写入 transcript）的 ID 对齐（ACP 标准 messageId 语义）
            message_id: ai_msg_id,
            chunk: reasoning.thought.clone(),
        });
    }

    let all_tools = catalog.tool_map();
    let mut invocations = Vec::<CanonicalToolInvocation>::new();
    let mut resolution_errors = Vec::<(ToolCall, ToolResult)>::new();
    for call in &reasoning.tool_calls {
        let resolved = ctx
            .runtime
            .tool_invocation_resolver
            .resolve_model(call, &all_tools);
        match resolved {
            Ok(invocation) => invocations.push(invocation),
            Err(error) => resolution_errors.push((
                call.clone(),
                ToolResult::error(&call.id, &call.name, error.to_string()),
            )),
        }
    }
    for (call, result) in &resolution_errors {
        // 结算路径的逐条记录点：解析失败的工具不进入 policy/invoke，执行路径的
        // `tool call failed`（tool_dispatch/execution.rs）覆盖不到它们，只能在
        // 这里补齐，否则错误只以事件（ToolEnded{is_error:true}）离开进程。
        //
        tracing::warn!(
            tool_call_id = %call.id,
            tool = %call.name,
            reason = %result.output,
            "tool call resolution failed"
        );
        if should_emit_settled_tool_render(ctx, call) {
            emit_settled_tool_render(ctx, call, result, ai_msg_id);
        }
    }
    // Invocation events/tool cards project the effective canonical target. The LLM's
    // wrapper call remains only in the source assistant message for protocol pairing.
    let event_calls: HashMap<String, ToolCall> = invocations
        .iter()
        .map(|invocation| {
            (
                invocation.policy_call.id.clone(),
                invocation.policy_call.clone(),
            )
        })
        .collect();
    let policy_calls: Vec<ToolCall> = invocations
        .iter()
        .map(|invocation| invocation.policy_call.clone())
        .collect();
    let target_tools: HashMap<String, Arc<dyn BaseTool>> = invocations
        .iter()
        .map(|invocation| {
            (
                invocation.policy_call.id.clone(),
                Arc::clone(&invocation.target),
            )
        })
        .collect();

    // 阶段 A：收集所有工具调用结果（不写 transcript）
    //
    // canonical 执行上下文只投影会话事实与端口：transcript 提交、after_tools_batch、
    // 失败计数与事件投影留在本函数（Act 侧）。
    let invocation_context = InvocationContext::from_stage(
        ctx,
        ExecutionEntryOrigin::ModelBatch,
        cancel.clone(),
        Some(&ai_msg),
    );
    let mut collect_outcome = crate::agent::stages::tool_dispatch::execution::collect_tool_results(
        &invocation_context,
        policy_calls,
        &event_calls,
        &target_tools,
        catalog,
        cancel,
        Some(ai_msg_id),
        // 模型批次：归属本次 LLM 调用的真实持久 assistant 消息。
        Some(true),
        &ai_msg,
        None,
    )
    .await?;

    // 阶段 B：完整交换由 writer 原子落库，确认后才发布 canonical；大图片批次
    // 不再先深拷贝到 16 MiB 普通 Append 积压，也不把半个交换暴露给恢复路径。
    // Render events follow completion time. Only the final exchange, hooks
    // and failure accounting use the original model order.
    collect_outcome.results.extend(
        resolution_errors
            .into_iter()
            .map(|(call, result)| SettledInvocation::unreported(call, result)),
    );
    collect_outcome
        .results
        .sort_unstable_by_key(|entry| positions.get(entry.call.id.as_str()).copied());
    if collect_outcome.results.len() != positions.len()
        || collect_outcome
            .results
            .iter()
            .zip(&reasoning.tool_calls)
            .any(|(entry, call)| entry.call.id != call.id || entry.result.tool_call_id != call.id)
    {
        debug_assert!(false, "tool results do not match the requested batch");
        tracing::error!(
            results = collect_outcome.results.len(),
            requested = positions.len(),
            "tool results do not match the requested batch"
        );
    }
    apply_step_tool_budget(ctx, &mut collect_outcome.results);
    let mut exchange = Vec::with_capacity(1 + collect_outcome.results.len());
    let settled = !cancel.is_cancelled()
        && !collect_outcome.was_cancelled
        && collect_outcome.deferred_error.is_none()
        && reasoning.stream_interruption.is_none();
    receipt
        .filter(|_| settled)
        .unwrap_or_default()
        .bind(&mut ai_msg);
    exchange.push(ai_msg);
    for settled in &mut collect_outcome.results {
        exchange
            .push(crate::agent::stages::tool_dispatch::execution::settled_tool_message(settled));
        // canonical 已取得所需媒体；Act 后续只用文本结果，不跨落库等待保留 raw 副本。
        settled.outcome = crate::tools::ToolOutcome::Unreported;
    }
    crate::session::MessageTranscript::commit_tool_exchange(&ctx.session.transcript, exchange)
        .await?;

    if let Some(entry) = collect_outcome.mcp_guard.take() {
        if let Err(error) = ctx
            .session
            .queue
            .discard_system_injected_for_attempt(&[entry], &ctx.session.turn.execution_binding())
            .await
        {
            tracing::warn!(%error, "MCP guard cleanup deferred to Receive");
        }
    }

    // 只计入已提交的工具结果，包括错误结果。
    // 提交，不在这里重复计量。先记账再运行后置 hook，确保 hook 失败也不丢增长。
    {
        let mut tracker = ctx.compact.token_tracker.write();
        for settled in &collect_outcome.results {
            tracker.add_estimated_tool_tokens(&settled.result.output);
        }
    }

    // 阶段 C：仅已进入 policy 的调用触发 after_tools_batch。
    // Resolution 错误在 middleware 前结算，不能产生任何 hook 副作用。
    let mut policy_results = collect_outcome.result_pairs();
    policy_results.retain(|(call, _)| event_calls.contains_key(&call.id));
    crate::agent::stages::middleware_runner::run_after_tools_batch(ctx, &policy_results).await?;

    // 连续失败追踪 + ToolFailureWarning 注入
    handle_consecutive_failures(ctx, &collect_outcome.results).await;

    if collect_outcome.was_cancelled {
        tracing::warn!("dispatch_tools: returning Interrupted (was_cancelled)");
        return Err(AgentError::Interrupted);
    }
    if let Some(msg) = collect_outcome.deferred_error {
        tracing::warn!("dispatch_tools: returning MiddlewareError: {}", msg);
        return Err(AgentError::MiddlewareError {
            middleware: "chain".to_string(),
            reason: msg,
        });
    }

    Ok(DispatchOutcome {
        results: collect_outcome
            .results
            .into_iter()
            .map(|entry| (entry.call, entry.result))
            .collect(),
    })
}

/// 处理连续失败追踪 + ToolFailureWarning 注入
///
/// v2 简化为总计数（AtomicU32）。失败累计达阈值时推送 Info 消息到 v2 queue，
/// 下轮 Receive 阶段消费（带 `<system-reminder>` 包裹）。
pub(super) async fn handle_consecutive_failures(ctx: &StageContext, results: &[SettledInvocation]) {
    for settled in results {
        let result = &settled.result;
        if result.is_error {
            let current = ctx
                .compact
                .consecutive_failures
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            if current == CONSECUTIVE_FAILURE_THRESHOLD {
                tracing::warn!(
                    tool = %result.tool_name,
                    count = current,
                    "连续 {} 次工具失败，注入纠正消息",
                    current
                );
                let warning = format!(
                    "Warning: Tool '{}' has failed {} consecutive times. Consider a different approach.",
                    result.tool_name, current
                );
                let reminder = crate::session::producer_reminders::trusted_reminder(
                    peri_acp_types::system_reminder::ReminderCategory::Guidance,
                    "tool_runtime",
                    "consecutive_failures",
                    peri_acp_types::system_reminder::ReminderSeverity::Warning,
                    peri_acp_types::system_reminder::ReminderDelivery::Required,
                    warning,
                    Some(format!("Tool '{}' repeatedly failed", result.tool_name)),
                    serde_json::json!({
                        "tool_name": result.tool_name,
                        "failure_count": current,
                    }),
                );
                let message = crate::session::queue::QueuedMessage::system_reminder(
                    crate::session::queue::MessageKind::Info,
                    crate::session::queue::MessageSource::ToolFailureWarning,
                    reminder,
                );
                if let Err(error) = ctx.session.queue.enqueue(message).await {
                    tracing::warn!(%error, "tool failure warning enqueue failed");
                }
            }
        } else {
            // 任一成功 → 重置计数
            ctx.compact
                .consecutive_failures
                .store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }
}
