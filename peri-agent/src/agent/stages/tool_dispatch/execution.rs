//! Shared invocation pipeline for outer Act batches and nested effective calls.
//! Approval, cancellation, immediate completion events and result hooks settle here;
//! transcript commit and after_tools_batch remain with the outer batch owner.
//!
//! The pipeline reads only [`InvocationContext`] facts/ports: session snapshot, turn
//! facts, queue and render ports. Act-side projections (model transcript commit,
//! after_tools_batch, failure counter, metrics) stay with `tool_dispatch.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::agent::events_v2::RenderEvent;
use crate::agent::react::{ToolCall, ToolResult};
use crate::agent::stages::invocation_context::InvocationContext;
use crate::agent::stages::invocation_context::ModelTurnFacts;

use crate::agent::stages::tool_dispatch::effective_dispatcher::StageEffectiveToolDispatcher;
use crate::error::{AgentError, AgentResult};
use crate::messages::{BaseMessage, ContentBlock, MessageContent, MessageId};
use crate::session::subagent::SubagentFailure;
use crate::session::tool_catalog::SessionToolCatalogSnapshot;

use crate::tools::BaseTool;
use crate::tools::EffectiveToolError;
use crate::tools::EffectiveToolErrorCode;
use crate::tools::InvocationId;
use crate::tools::ToolCallId;
use crate::tools::ToolExecutionEvidence;
use crate::tools::ToolExecutionStatus;
use crate::tools::ToolOutcome;
use crate::tools::ToolOutput;

/// 拒绝原因 → 稳定错误分类（**单一权威**：模型面结算、协议错误面与
/// [`effective_tool_error`] 共用同一张表，不各自硬编码）。
///
/// 「无人可答」与「本端策略拒绝」都**不是**用户拒绝（裁决 R9）：前者是没有人可以
/// 决定，后者是策略 / 机制拒绝，两者一律映射为 [`EffectiveToolErrorCode::PermissionDenied`]
///（「未获批准的策略拒绝」），只有**已作出的用户决定**才映射为
/// [`EffectiveToolErrorCode::UserRejected`]。
pub(super) fn rejection_error_code(
    cause: peri_acp_types::error::ToolRejectionCause,
) -> EffectiveToolErrorCode {
    match cause {
        peri_acp_types::error::ToolRejectionCause::UserRejected => {
            EffectiveToolErrorCode::UserRejected
        }
        peri_acp_types::error::ToolRejectionCause::ApprovalUnavailable(_)
        | peri_acp_types::error::ToolRejectionCause::PolicyDenied => {
            EffectiveToolErrorCode::PermissionDenied
        }
    }
}

/// `AgentError` → 稳定错误分类（同一权威表的入口）。
pub(super) fn effective_error_code(error: &AgentError) -> EffectiveToolErrorCode {
    match error {
        AgentError::ToolNotFound(_) => EffectiveToolErrorCode::UnknownTool,
        AgentError::SerializationError(_) => EffectiveToolErrorCode::InvalidInput,
        AgentError::ToolRejected { cause, .. } => rejection_error_code(*cause),
        AgentError::Interrupted => EffectiveToolErrorCode::Cancelled,
        _ => EffectiveToolErrorCode::ToolFailed,
    }
}

pub(super) fn effective_tool_error(error: AgentError) -> EffectiveToolError {
    let mut effective =
        EffectiveToolError::new(effective_error_code(&error), error.user_facing_message());
    // typed 事实随错误一起过边界（裁决 R9）：消费方无需任何带外记录点即可区分
    // 「没有人可以决定」与「用户拒绝」。
    if let AgentError::ToolRejected {
        cause: peri_acp_types::error::ToolRejectionCause::ApprovalUnavailable(cause),
        ..
    } = error
    {
        effective = effective.with_unanswered_cause(cause);
    }
    effective
}

fn effective_tool_error_from_boxed(
    error: Box<dyn std::error::Error + Send + Sync>,
) -> EffectiveToolError {
    let error = match error.downcast::<EffectiveToolError>() {
        Ok(error) => return *error,
        Err(error) => error,
    };
    let error = match error.downcast::<AgentError>() {
        Ok(error) => return effective_tool_error(*error),
        Err(error) => error,
    };
    let mut effective =
        EffectiveToolError::new(EffectiveToolErrorCode::ToolFailed, error.to_string());
    if let Some(failure) = error.downcast_ref::<SubagentFailure>() {
        if failure.execution_finished() {
            effective.code = EffectiveToolErrorCode::ApplicationFailed;
        }
        if let Some(safe_failure) = failure.safe_failure() {
            effective = effective.with_subagent_failure(safe_failure);
        }
    }
    effective
}

fn execution_for_effective_error(code: EffectiveToolErrorCode) -> Option<ToolExecutionEvidence> {
    let status = match code {
        EffectiveToolErrorCode::Cancelled => ToolExecutionStatus::Cancelled,
        EffectiveToolErrorCode::Timeout => ToolExecutionStatus::TimedOut,
        _ => return None,
    };
    Some(execution_status(status))
}

fn execution_status(status: ToolExecutionStatus) -> ToolExecutionEvidence {
    ToolExecutionEvidence {
        status,
        exit_code: None,
        output_ref: None,
        output_truncated: false,
        task_id: None,
    }
}

/// A local deadline or Stop says nothing about the fate of an MCP
/// operation after dispatch. A server-provided result keeps its own evidence.
fn dispatch_error_evidence(
    code: EffectiveToolErrorCode,
    mcp_started: bool,
) -> Option<ToolExecutionEvidence> {
    // An MCP transport failure (including a boxed timeout) can arrive as
    // ToolFailed after a write. Only a reported result establishes its fate.
    if mcp_started
        && matches!(
            code,
            EffectiveToolErrorCode::ToolFailed
                | EffectiveToolErrorCode::Cancelled
                | EffectiveToolErrorCode::Timeout
        )
    {
        return Some(execution_status(ToolExecutionStatus::Unknown));
    }
    execution_for_effective_error(code)
}

#[derive(Debug)]
struct DispatchFailure {
    error: EffectiveToolError,
    execution: Option<ToolExecutionEvidence>,
}

/// 收集阶段产物（内部使用）
pub(super) struct CollectOutcome {
    pub(super) mcp_guard: Option<peri_acp_types::session::MqEntry>,
    pub(super) results: Vec<SettledInvocation>,
    pub(super) was_cancelled: bool,
    pub(super) deferred_error: Option<String>,
}

impl CollectOutcome {
    /// `(canonical 调用, 已结算结果)` 视图：`after_tools_batch` 等 Act 侧投影使用。
    pub(super) fn result_pairs(&self) -> Vec<(ToolCall, ToolResult)> {
        self.results
            .iter()
            .map(|settled| (settled.call.clone(), settled.result.clone()))
            .collect()
    }
}

/// 单条已结算的 canonical 执行。
///
/// `outcome` 是工具结果事实（raw + 真实 `isError`），与模型面文本投影分开保存：
/// Act 侧据此投影 transcript / 失败计数，Apps relay 据此投影原始结果载荷。
pub(super) struct SettledInvocation {
    pub(super) call: ToolCall,
    pub(super) result: ToolResult,
    pub(super) outcome: ToolOutcome,
}

impl SettledInvocation {
    /// 未报告结果事实的结算（审批前结算、解析失败等在工具执行之前完成的结果）。
    pub(super) fn unreported(call: ToolCall, result: ToolResult) -> Self {
        Self {
            call,
            result,
            outcome: ToolOutcome::Unreported,
        }
    }
}

/// 单条工具消息 base64 图片上限（字符）。transcript 单次持久化预留上限为
/// 16 MiB；15 MiB 为 JSON 元数据与文本投影留出余量。
const MAX_MODEL_IMAGE_DATA_CHARS: usize = 15 * 1024 * 1024;
/// 模型/transcript 接受的内联图片类型；其余类型只保留 `[image: mime]` 文本占位。
const MODEL_IMAGE_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// 把 `ToolOutcome.raw` 中 MCP 形状的图片块转成模型消息内容块。
///
/// 只提升图片；文本仍使用 `ToolOutput.text` 的既有投影，保证截断/摘要语义不变。
/// 畸形、未知 mime 或超预算的图片只记录警告并丢弃块，不阻塞工具结果。
fn model_media_blocks(outcome: &ToolOutcome) -> Vec<ContentBlock> {
    let Some(raw) = outcome.raw() else {
        return Vec::new();
    };
    let mut accepted_chars = 0usize;
    raw.content()
        .iter()
        .filter_map(|block| {
            if block.get("type").and_then(serde_json::Value::as_str) != Some("image") {
                return None;
            }
            let media_type = block.get("mimeType").and_then(serde_json::Value::as_str)?;
            if !MODEL_IMAGE_MIME_TYPES.contains(&media_type) {
                tracing::warn!(
                    mime_type = media_type,
                    "dropping unsupported tool image type"
                );
                return None;
            }
            let data = block.get("data").and_then(serde_json::Value::as_str)?;
            if data.is_empty() {
                tracing::warn!(mime_type = media_type, "dropping empty tool image payload");
                return None;
            }
            if data.len() > MAX_MODEL_IMAGE_DATA_CHARS - accepted_chars {
                tracing::warn!(
                    mime_type = media_type,
                    data_chars = data.len(),
                    accepted_chars,
                    "dropping tool image payload beyond the message budget"
                );
                return None;
            }
            accepted_chars += data.len();
            Some(ContentBlock::image_base64(media_type, data))
        })
        .collect()
}

/// 工具结果图片 → 展示面投影（ACP `ToolCallUpdateFields.content` / TUI 工具卡）。
///
/// 与模型面共用同一提取规则与预算（`model_media_blocks`）：模型看不到的图片
/// 也不进入展示面，避免两套上限漂移；模型可见文本不受影响。
fn display_images(output: &ToolOutput) -> Vec<peri_acp_types::tools::ToolImage> {
    model_media_blocks(&output.outcome)
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::Image {
                source: crate::messages::ImageSource::Base64 { media_type, data },
            } => Some(peri_acp_types::tools::ToolImage {
                mime_type: media_type,
                data,
            }),
            _ => None,
        })
        .collect()
}

/// 工具结果的 canonical 消息保留图片；具体 wire 位置由 provider adapter 决定。
pub(super) fn settled_tool_message(settled: &SettledInvocation) -> BaseMessage {
    let result = &settled.result;
    let media = model_media_blocks(&settled.outcome);
    let content = if media.is_empty() {
        MessageContent::text(result.output.clone())
    } else {
        let mut blocks = Vec::with_capacity(media.len() + 1);
        if !result.output.is_empty() {
            blocks.push(ContentBlock::text(result.output.clone()));
        }
        blocks.extend(media);
        MessageContent::Blocks(blocks)
    };
    BaseMessage::tool_result_with_execution_and_failure(
        &result.tool_call_id,
        content,
        result.is_error,
        result.execution.clone(),
        result.subagent_failure.clone(),
    )
}

/// 分配一次 canonical 执行的执行身份。
///
/// 当前由 Agent 侧本地生成（`InvocationId::generate`）；阶段 2 把分配点移到
/// session 服务（执行身份由服务端颁发、跨进程可重放）后，本函数与其调用点一并
/// 移除，Agent 侧不再自行生成执行身份。
fn next_invocation_id() -> InvocationId {
    InvocationId::generate()
}

/// before_tool 审批阶段的产出
struct ApprovalOutcome {
    /// 按调用 ID 暂存，仅活到本批结算。取消、失败或 future 被丢弃会同步释放。
    baselines: HashMap<String, String>,
    /// 通过审批、准备并发执行的调用
    ready_calls: Vec<ToolCall>,
    /// 已在审批阶段就结算完成的（例如 ToolRejected）结果
    settled_results: Vec<SettledInvocation>,
}

/// 执行 before_tool 审批 + 并发工具调用，收集所有结果（不写 transcript）
///
/// Orchestrator：按顺序调用三个子阶段函数。
#[allow(clippy::too_many_arguments)] // 阶段边界显式传递同一 Reason 固定的 catalog 与调用上下文
pub(super) async fn collect_tool_results(
    ctx: &InvocationContext,
    original_calls: Vec<ToolCall>,
    event_calls: &HashMap<String, ToolCall>,
    all_tools: &HashMap<String, Arc<dyn BaseTool>>,
    catalog: &Arc<SessionToolCatalogSnapshot>,
    cancel: &CancellationToken,
    // 所属 assistant 消息身份：模型批次由 `dispatch_tools` 给出真实消息 id；
    // 嵌套执行入口没有独立的 assistant 消息，保持 None，不用 attempt_id 冒充。
    origin_message_id: Option<MessageId>,
    // 与 `origin_message_id` 配套的 wire 三态可回读性：模型批次 Some(true)，
    // 嵌套入口 Some(false)（确认无持久 origin），无 render 端口的调用为 None。
    origin_readable: Option<bool>,
    ai_msg: &BaseMessage,
    model_tool_call_id: Option<&str>,
) -> AgentResult<CollectOutcome> {
    // turn 是**可选事实**：模型来源的执行（模型批次 / 显式模型调用）必须提供真实
    // turn（render 事件纽带、step、turn_generation 都绑定它），缺失即 typed 不可用；
    // App / Host / 嵌套来源按构造没有 turn 绑定义务，管线照常执行但：
    // ① 不产生任何 `RenderEvent`（无事件端口 + 无 attempt_id）；
    // ② 不写 `turn_generation`；
    // 需要 turn 的事后钩子在 `run_after_tool` 显式记录跳过。
    let turn = ctx.require_model_turn("tool dispatch")?;

    // 阶段一：批量 before_tool 审批
    let approval = run_before_tool_approvals(
        ctx,
        original_calls,
        event_calls,
        all_tools,
        cancel,
        origin_message_id,
        origin_readable,
    )
    .await?;

    // yield 使 EventBus forwarder task 排空 render_tx 中由阶段一 emit 的
    // ToolStarted 事件（转发到 event_tx），保证在 SubAgent 工具 invoke 内部
    // 通过 handler.on_event(SubagentStarted) 直发 event_tx 之前，ToolStart
    // 已就位。否则 forwarder 的两个 hops 延迟会让 SubagentStarted 抢先到达
    // event_tx，导致 TUI segment 顺序反转（SubAgent 段落在 ToolCard(Agent) 前），
    // SubAgent 工具调用跑到 Agent 卡片上方。
    tokio::task::yield_now().await;

    let mut mcp_guard = None;
    if let (Some(assistant), Some(true)) = (origin_message_id, origin_readable) {
        let calls = guard_calls(&approval.ready_calls, all_tools);
        if !calls.is_empty() && !cancel.is_cancelled() {
            mcp_guard =
                Some(super::mcp_guard::reserve(ctx.queue().queue(), assistant, calls).await?);
        }
    }

    // 阶段二：并发执行（snapshot messages + ai_msg 只读视图）
    let tool_results = dispatch_concurrent(
        ctx,
        turn,
        &approval.ready_calls,
        event_calls,
        all_tools,
        catalog,
        cancel,
        ai_msg,
        model_tool_call_id,
    )
    .await;

    // 阶段三：聚合 + 错误延迟
    let mut outcome = settle_results(
        ctx,
        approval,
        tool_results,
        cancel.is_cancelled(),
        all_tools,
    )
    .await;
    outcome.mcp_guard = mcp_guard;
    Ok(outcome)
}

/// Only MCP-backed calls that may mutate external state need a recovery guard.
fn guard_calls<'a>(
    ready_calls: &'a [ToolCall],
    all_tools: &'a HashMap<String, Arc<dyn BaseTool>>,
) -> Vec<(&'a str, &'a str, &'a str)> {
    ready_calls
        .iter()
        .filter_map(|call| {
            let tool = all_tools.get(&call.id)?;
            if !tool.may_have_side_effects() {
                return None;
            }
            let server = tool.mcp_server_name()?;
            Some((server, call.name.as_str(), call.id.as_str()))
        })
        .collect()
}

/// 阶段一：批量 before_tool 审批。
///
/// 遍历 `run_before_tools_batch` 结果，emit `ToolStarted`，分流：
/// - `Ok(call)` → 推入 ready_calls
/// - `Err(ToolRejected)` → emit ToolStart + ToolEnd，推入 settled_results
/// - `Err(e)` → 为已 emit ToolStart 的补发 ToolEnd，向上传播错误
///
/// 取消检查发生在 zip 迭代开头：若已取消，为 ready_calls 补发 ToolEnd 后返回 Interrupted。
async fn run_before_tool_approvals(
    ctx: &InvocationContext,
    original_calls: Vec<ToolCall>,
    event_calls: &HashMap<String, ToolCall>,
    targets: &HashMap<String, Arc<dyn BaseTool>>,
    cancel: &CancellationToken,
    origin_message_id: Option<MessageId>,
    origin_readable: Option<bool>,
) -> AgentResult<ApprovalOutcome> {
    // 审批输入全是 session 级事实（会话身份 + 归属 + 工具表）：无 turn 的 App /
    // Host 入口照常审批；模型来源缺 turn 时逐条 typed 不可用（由
    // `run_before_bound_tools_batch` 逐条重建同一错误）。
    let turn = ctx.require_model_turn("before_tools_batch")?;
    let agent_id = ctx.agent_id();

    let mut ready_calls: Vec<ToolCall> = Vec::with_capacity(original_calls.len());
    let mut settled_results: Vec<SettledInvocation> = Vec::new();

    let mut baselines = HashMap::new();
    let before_results = crate::agent::stages::middleware_runner::run_before_bound_tools_batch(
        ctx,
        &original_calls,
        targets,
        &mut baselines,
    )
    .await;

    // 事件纽带只在真实 turn 下存在：无 turn 的执行（idle App / Host）一条
    // `RenderEvent` 都不发（也不冒充模型工具调用）。
    let attempt_id = turn.map(|turn| turn.attempt_id());

    let paired_items = original_calls.iter().zip(before_results);
    for (tool_call, before_result) in paired_items {
        if cancel.is_cancelled() {
            // 为已 emit ToolStart 的 ready_calls 补发 ToolEnd（无 turn 的执行没有
            // 事件端口，也没有 turn 事件纽带：按构造零事件）。
            if let Some(attempt_id) = attempt_id {
                for tc in &ready_calls {
                    let raw_call = event_calls.get(&tc.id).unwrap_or(tc);
                    ctx.emit_render(RenderEvent::ToolEnded {
                        images: Vec::new(),
                        attempt_id: attempt_id.clone(),
                        agent_id,
                        tool_call_id: raw_call.id.clone(),
                        name: raw_call.name.clone(),
                        output: "interrupted by user".to_string(),
                        is_error: true,
                        subagent_failure: None,
                    });
                }
            }
            return Err(AgentError::Interrupted);
        }
        match before_result {
            Ok(modified_call) => {
                let raw_call = event_calls.get(&tool_call.id).unwrap_or(tool_call);
                if let Some(attempt_id) = attempt_id {
                    ctx.emit_render(RenderEvent::ToolStarted {
                        attempt_id: attempt_id.clone(),
                        agent_id,
                        tool_call_id: raw_call.id.clone(),
                        name: raw_call.name.clone(),
                        input: modified_call.input.clone(),
                        origin_message_id,
                        origin_readable,
                    });
                }
                ready_calls.push(modified_call);
            }
            Err(AgentError::ToolRejected {
                ref reason,
                ref cause,
                ..
            }) => {
                let raw_call = event_calls.get(&tool_call.id).unwrap_or(tool_call);
                let mut rejection_result =
                    ToolResult::error(&tool_call.id, &tool_call.name, reason.clone());
                // typed 原因同时落到结果事实（裁决 R9）：模型面只看到文本，协议错误面
                // （`EffectiveToolDispatcher::dispatch`）据此还原「无人可答 ⇒ 未执行」。
                rejection_result.effective_error_code = Some(rejection_error_code(*cause));
                rejection_result.rejection_cause = Some(*cause);
                if let Some(attempt_id) = attempt_id {
                    ctx.emit_render(RenderEvent::ToolStarted {
                        attempt_id: attempt_id.clone(),
                        agent_id,
                        tool_call_id: raw_call.id.clone(),
                        name: raw_call.name.clone(),
                        input: raw_call.input.clone(),
                        origin_message_id,
                        origin_readable,
                    });
                    ctx.emit_render(RenderEvent::ToolEnded {
                        images: Vec::new(),
                        attempt_id: attempt_id.clone(),
                        agent_id,
                        tool_call_id: raw_call.id.clone(),
                        name: raw_call.name.clone(),
                        output: rejection_result.output.clone(),
                        is_error: true,
                        subagent_failure: rejection_result.subagent_failure.clone(),
                    });
                }
                settled_results.push(SettledInvocation::unreported(
                    tool_call.clone(),
                    rejection_result,
                ));
            }
            Err(e) => {
                if let Some(attempt_id) = attempt_id {
                    for tc in &ready_calls {
                        ctx.emit_render(RenderEvent::ToolEnded {
                            images: Vec::new(),
                            attempt_id: attempt_id.clone(),
                            agent_id,
                            tool_call_id: tc.id.clone(),
                            name: tc.name.clone(),
                            output: e.to_string(),
                            is_error: true,
                            subagent_failure: None,
                        });
                    }
                }
                return Err(e);
            }
        }
    }

    Ok(ApprovalOutcome {
        baselines,
        ready_calls,
        settled_results,
    })
}

/// 阶段二：并发执行 ready_calls（snapshot messages + ai_msg 只读视图）。
///
/// 每个调用走 `biased` select：cancel.cancelled() 优先于 invoke_fut，
/// 命中时返回 `ToolExecutionFailed { reason: "interrupted by user" }`。
#[allow(clippy::too_many_arguments)] // 与 collect_tool_results 同一决策：阶段边界显式传递调用上下文，不分组
async fn dispatch_concurrent(
    ctx: &InvocationContext,
    turn: Option<&ModelTurnFacts>,
    ready_calls: &[ToolCall],
    event_calls: &HashMap<String, ToolCall>,
    all_tools: &HashMap<String, Arc<dyn BaseTool>>,
    catalog: &Arc<SessionToolCatalogSnapshot>,
    cancel: &CancellationToken,
    ai_msg: &BaseMessage,
    model_tool_call_id: Option<&str>,
) -> Vec<Result<ToolOutput, DispatchFailure>> {
    if ready_calls.is_empty() {
        return Vec::new();
    }

    let messages_snapshot = ctx.messages_for_dispatch(ai_msg);
    let cwd_snapshot = ctx.cwd().to_owned();
    // 会话上下文用量快照（dispatch 时刻的只读事实，与 StateSnapshot / 自动 Compact
    // 同口径）：工具在启动子执行前据此评估父会话上下文压力；无预算或无估算时为 None。
    let context_usage = ctx.context_usage();
    // turn 事件纽带（可选）：无 turn 的执行不写 turn_generation、不发 ToolEnded。
    let attempt_id = turn.map(|turn| turn.attempt_id());
    let agent_id = ctx.agent_id();
    // 会话身份是真实事实：缺失即 `None`（工具侧的交互归属据此 fail-closed），
    // 不从 agent_id / turn 身份反推。
    let session_id = ctx.session_id().map(str::to_owned);
    let session_resources = ctx.session_resources().cloned();
    let dispatch_context = ctx.clone();
    let dispatch_catalog = Arc::clone(catalog);

    let futures: Vec<_> = ready_calls
        .iter()
        .map(|call| {
            let tool_name = call.name.clone();
            let call_id = call.id.clone();
            let raw_call = event_calls
                .get(&call.id)
                .cloned()
                .unwrap_or_else(|| call.clone());
            let model_tool_call_id = model_tool_call_id.unwrap_or(&raw_call.id).to_owned();
            let tool = all_tools.get(&call.id).cloned();
            let may_have_side_effects = tool
                .as_ref()
                .is_none_or(|tool| tool.may_have_side_effects());
            let input = match &tool {
                Some(t) => crate::tools::normalize_params(call.input.clone(), Some(t.as_ref())),
                None => call.input.clone(),
            };
            let cancel = cancel.clone();
            let messages = Arc::clone(&messages_snapshot);
            let cwd = cwd_snapshot.clone();
            let dispatch_context = dispatch_context.clone();
            let dispatch_catalog = Arc::clone(&dispatch_catalog);
            // [Fix] span 在 async 块外创建、用 .instrument() 包裹整个 future：
            // span.enter() 的 guard 跨 await 持有在 tokio multi-thread 下会随 task
            // 线程迁移错误重置 thread-local current span，导致 tracing-subscriber
            // `lookup_current` panic（'the subscriber should have data for the current span'）。
            // instrument 在每次 poll 时重新 enter，跨线程安全。
            let span = tracing::info_span!(
                "agent.tool_call",
                tool.name = %tool_name,
                tool.call_id = %call_id,
            );
            let output_limit = tool.as_ref().and_then(|tool| tool.output_char_limit());
            let origin = ctx.origin_for(&ToolCallId::new(model_tool_call_id.clone()));
            let session_id = session_id.clone();
            let model_parent =
                session_id
                    .as_ref()
                    .zip(turn)
                    .map(|(owner, turn)| peri_model::ModelCallParent {
                        owner: owner.clone(),
                        execution: turn.execution_binding().attempt_id.to_string(),
                        call: format!("reason:{}", turn.step()),
                        tool_call: model_tool_call_id.clone(),
                        slot: None,
                    });
            // turn_generation 只有真实 turn 才有：无 turn 的执行不写（不伪造）。
            let turn_generation = attempt_id.map(|attempt_id| attempt_id.to_string());
            // 归属事实按**单条执行的来源**投影：App / Host 来源由来源自身派生，
            // 模型 / 嵌套来源沿用环境归属（真实 turn 事实）。
            let attribution = ctx.attribution_for(&origin);
            let session_resources = session_resources.clone();
            // 下一轮目录端口按单条执行复制：工具只做只读准备，不能替换本批快照。
            let session_tool_catalog = ctx.session_tool_catalog();
            async move {
                let mut mcp_started = false;
                let timeout_opt = tool.as_ref().and_then(|t| t.timeout());
                let invoke_fut = crate::agent::model_call::scope_tool_parent(model_parent, async {
                    let mut ctx_param = crate::tools::ToolContext::new(&messages, &cwd)
                        .with_invocation(
                            Arc::new(
                                StageEffectiveToolDispatcher::new(
                                    dispatch_context.clone(),
                                    dispatch_catalog,
                                )
                                .with_tool_call_id(ToolCallId::new(model_tool_call_id.clone())),
                            ),
                            next_invocation_id(),
                            origin,
                            cancel.clone(),
                        )
                        .with_tool_call_id(model_tool_call_id)
                        .with_context_usage(context_usage);
                    if let Some(port) = session_tool_catalog {
                        ctx_param = ctx_param.with_session_tool_catalog(port);
                    }
                    // 会话身份缺失即 `None`：不调用 `with_session_identity`（它会把
                    // 身份写成 `Some`），否则工具侧的交互归属会拿到伪造的会话事实。
                    // turn_generation 来自真实 turn（本管线前面已 `require_turn`），
                    // 与会话身份各自独立，不得互相替代。
                    ctx_param.session_id = session_id;
                    ctx_param.turn_generation = turn_generation;
                    ctx_param.attribution = attribution;
                    ctx_param.session_resources = session_resources;
                    // 投递归属 = 直接发起会话（本 session）；路由取自该会话的
                    // canonical 持久化句柄，不接受模型参数。
                    ctx_param = ctx_param.with_task_terminal_delivery(
                        crate::agent::async_tasks::delivery::SessionTerminalDelivery::for_queue(
                            dispatch_context.queue().queue().clone(),
                        ),
                    );
                    match tool {
                        Some(t) => {
                            // Keep the conservative default for opaque adapters.
                            // The MCP bridge can narrow it during local admission.
                            if t.mcp_server_name().is_some() {
                                mcp_started = true;
                                ctx_param.mcp_dispatch_started = Some(&mut mcp_started);
                            }
                            t.invoke_output(input, ctx_param)
                                .await
                                .map_err(effective_tool_error_from_boxed)
                        }
                        None => Err(effective_tool_error(AgentError::ToolNotFound(
                            tool_name.clone(),
                        ))),
                    }
                });
                let result = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        Err(EffectiveToolError::new(
                            EffectiveToolErrorCode::Cancelled,
                            "interrupted by user",
                        ))
                    }
                    result = async {
                        if let Some(d) = timeout_opt {
                            peri_time::timeout(d, invoke_fut).await
                        } else {
                            Ok(invoke_fut.await)
                        }
                    } => {
                        match result {
                            Ok(tool_result) => tool_result,
                            Err(_elapsed) => {
                                // 安全：Err 分支仅在 timeout_opt 为 Some 时可达
                                let secs = timeout_opt.expect("the timeout branch can fail only when a duration was configured").as_secs();
                                Err(EffectiveToolError::new(
                                    EffectiveToolErrorCode::Timeout,
                                    format!("tool call timed out after {}s", secs),
                                ))
                            }
                        }
                    }
                };
                let result = result.map_err(|error| DispatchFailure {
                    execution: dispatch_error_evidence(
                        error.code,
                        mcp_started && may_have_side_effects,
                    ),
                    error,
                });
                // 工具完成即刻 emit ToolEnded，不等 join_all 返回
                // 快速工具的 Langfuse observation endTime 不再被慢工具拖高
                let (output, is_error, images) = match &result {
                    Ok(o) => (
                        output_limit
                            .map(|limit| o.bounded_text(limit))
                            .unwrap_or_else(|| o.projected_text(None)),
                        o.is_error() == Some(true)
                            || o.execution.as_ref().is_some_and(|e| {
                                matches!(
                                    e.status,
                                    crate::tools::ToolExecutionStatus::Failed
                                        | crate::tools::ToolExecutionStatus::Cancelled
                                        | crate::tools::ToolExecutionStatus::TimedOut
                                        | crate::tools::ToolExecutionStatus::RunningAfterTimeout
                                )
                            }),
                        display_images(o),
                    ),
                    Err(failure) => {
                        let output = ToolOutput {
                            text: failure.error.to_string(),
                            execution: failure.execution.clone(),
                            outcome: ToolOutcome::Unreported,
                        };
                        (
                            output_limit
                                .map(|limit| output.bounded_text(limit))
                                .unwrap_or_else(|| output.projected_text(None)),
                            true,
                            Vec::new(),
                        )
                    }
                };
                let subagent_failure = result
                    .as_ref()
                    .err()
                    .and_then(|failure| failure.error.subagent_failure().cloned());
                // 无 turn 的执行没有事件纽带：一条 render 事件也不发。
                if let Some(attempt_id) = attempt_id {
                    dispatch_context.emit_render(RenderEvent::ToolEnded {
                        attempt_id: attempt_id.clone(),
                        agent_id,
                        tool_call_id: raw_call.id.clone(),
                        name: raw_call.name.clone(),
                        output,
                        is_error,
                        images,
                        subagent_failure,
                    });
                }
                result
            }
            .instrument(span)
        })
        .collect();
    futures::future::join_all(futures).await
}

/// 阶段三：串行处理结果（ToolEnd 已在 dispatch_concurrent 中 emit）
/// + after_tool + 截断 + 聚合。
///
/// 不变量：deferred_error 取首个 after_tool 错误，后续错误不覆盖。
async fn settle_results(
    ctx: &InvocationContext,
    approval: ApprovalOutcome,
    tool_results: Vec<Result<ToolOutput, DispatchFailure>>,
    was_cancelled: bool,
    all_tools: &HashMap<String, Arc<dyn BaseTool>>,
) -> CollectOutcome {
    let all_tools_ref = all_tools;

    let ApprovalOutcome {
        mut baselines,
        ready_calls,
        mut settled_results,
    } = approval;

    let mut deferred_error: Option<String> = None;
    let mut exec_results: Vec<SettledInvocation> = Vec::with_capacity(ready_calls.len());

    let paired_items_2 = ready_calls.into_iter().zip(tool_results);
    for (modified_call, tool_result) in paired_items_2 {
        let outcome = match &tool_result {
            Ok(output) => output.outcome.clone(),
            Err(_) => ToolOutcome::Unreported,
        };
        let mut result = match tool_result {
            Ok(output) => ToolResult::from_output(&modified_call.id, &modified_call.name, output),
            Err(DispatchFailure {
                error: e,
                execution,
            }) => {
                let mut result =
                    ToolResult::error(&modified_call.id, &modified_call.name, e.to_string());
                result.effective_error_code = Some(e.code);
                result.execution = execution;
                if result
                    .execution
                    .as_ref()
                    .is_some_and(|e| e.status == ToolExecutionStatus::Unknown)
                    && all_tools_ref
                        .get(&modified_call.id)
                        .is_none_or(|tool| tool.may_have_side_effects())
                {
                    result.output.push_str("\nExternal execution outcome unknown. Check the original operation before attempting another write.");
                }
                result.subagent_failure = e.subagent_failure.as_deref().cloned();
                if let Some(failure) = &result.subagent_failure {
                    result.output.push('\n');
                    result.output.push_str(&failure.render_model_summary());
                }
                result
            }
        };

        if result.is_error {
            tracing::warn!(
                tool.name = %result.tool_name,
                tool.is_error = true,
                error_len = result.output.len(),
                "tool call failed"
            );
            record_tool_failure(ctx, &modified_call, &result);
        }

        // ToolEnd 已在 dispatch_concurrent 中 emit（工具完成即刻发射）
        // 此处仅处理 after_tool + 截断等后处理逻辑

        if let Err(e) = crate::agent::stages::middleware_runner::run_after_tool(
            ctx,
            &modified_call,
            &result,
            &mut baselines,
        )
        .await
        {
            deferred_error = deferred_error.or(Some(e.to_string()));
        }

        // output_char_limit 截断
        post_process_result(&modified_call, &mut result, all_tools_ref);

        exec_results.push(SettledInvocation {
            call: modified_call,
            result,
            outcome,
        });
    }

    settled_results.extend(exec_results);

    CollectOutcome {
        mcp_guard: None,
        results: settled_results,
        was_cancelled,
        deferred_error,
    }
}

/// `input_summary` 的字符上限（按 `chars()` 计数，不切坏多字节字符）。
const INPUT_SUMMARY_LIMIT: usize = 200;

/// 工具入参摘要：字符串取原值，其余类型取 JSON 序列化，统一截断到
/// [`INPUT_SUMMARY_LIMIT`] 字符。
fn input_summary(input: &serde_json::Value) -> String {
    let raw = match input {
        serde_json::Value::String(raw) => raw.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    };
    raw.chars().take(INPUT_SUMMARY_LIMIT).collect()
}

/// 工具失败的可观测性投影（`tool.error` 指标）。
///
/// 事实取自执行上下文快照（会话身份、run 关联键、turn step），不读阶段上下文：
/// 无 turn 时不写 `step`，不用伪造的 `0` 占位。
fn record_tool_failure(ctx: &InvocationContext, call: &ToolCall, result: &ToolResult) {
    let input_summary = input_summary(&call.input);
    let mut data = serde_json::json!({
        "name": result.tool_name,
        "tool_call_id": call.id,
        "error": result.output,
        "input_summary": input_summary,
    });
    if let Some(turn) = ctx.turn() {
        data["step"] = serde_json::json!(turn.step());
    }
    crate::metrics::emit("tool.error", data, ctx.session_id(), ctx.run_id());
}

/// 单条结果的后处理：按工具声明的 `output_char_limit` 截断。
fn post_process_result(
    modified_call: &ToolCall,
    result: &mut ToolResult,
    all_tools: &HashMap<String, Arc<dyn BaseTool>>,
) {
    // output_char_limit 截断：已经解析完成的 target 工具声明输出上限时按字符截断
    if let Some(tool) = all_tools.get(&modified_call.id) {
        let limit = tool.output_char_limit();
        let original = result.output.clone();
        let projected = ToolOutput {
            text: original.clone(),
            execution: result.execution.clone(),
            outcome: ToolOutcome::Unreported,
        }
        .projected_text(limit);
        if projected != original {
            let body_truncated = ToolOutput {
                text: original.clone(),
                execution: result.execution.clone(),
                outcome: ToolOutcome::Unreported,
            }
            .body_was_truncated(limit);
            if let Some(evidence) = result.execution.as_mut() {
                evidence.output_truncated |= body_truncated;
            }
            result.output = projected;
        }
    }
}

#[cfg(test)]
#[path = "execution_test.rs"]
mod tests;
