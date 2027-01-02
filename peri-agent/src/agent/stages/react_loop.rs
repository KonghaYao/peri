//! Implementation leaf for `crate::agent::stages`.

use super::ReceiveInput;
use super::StageContext;
use super::{act, compact, middleware_runner, reason, receive};

pub(super) use std::collections::BTreeMap;
pub(super) use std::sync::atomic::Ordering;
pub(super) use std::sync::Arc;

pub(super) use parking_lot::RwLock;

pub(super) use crate::agent::events::{Stage, StageStatus};
pub(super) use crate::agent::events_v2::ObserveEvent;

pub(super) use crate::messages::BaseMessage;
#[cfg(test)]
pub(super) use crate::middleware::chain::MiddlewareChain;
pub(super) use crate::session::tool_catalog::SessionToolCatalogSnapshot;

pub(super) use crate::session::QueuedMessage;
pub(super) use crate::tools::BaseTool;

/// 共享工具注册表类型别名（避免 clippy::type_complexity）
pub type SharedToolMap = Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>>;

// ─── 循环控制 ───────────────────────────────────────────────────────────────

/// 循环最终结果
#[derive(Debug)]
pub enum LoopResult {
    /// 正常结束（无更多消息）
    Completed,
    /// 本次 child 收尾窗口到期，不再准入新语义迭代；由 runner 交接资源。
    /// `unprocessed_tool_calls` 是已准入 Act 产生、尚未被下一次 Reason 读取的
    /// tool call 身份；它们只存在于 transcript，不在 MQ。
    SettlementDue { unprocessed_tool_calls: Vec<String> },
    /// hook 显式停止（PostToolBatch `continue:false`）：不再发起模型请求。
    /// 已准入 Act 的 tool call 只存在于 transcript，必须随结果交给 runner。
    HookStopped { unprocessed_tool_calls: Vec<String> },
    /// 被中断
    Interrupted,
    /// 错误
    Error(crate::error::AgentError),
}

// ─── Compact 阶段类型 ────────────────────────────────────────────────────────

/// Compact 阶段输入
#[derive(Debug)]
pub struct CompactInput {
    pub context: StageContext,
    /// 上一步 Act 是否产出了 tool_calls（首次进入 turn 时为 false）
    pub has_tool_calls: bool,
}

/// Compact 阶段输出
#[derive(Debug)]
pub struct CompactOutput {
    /// 是否执行了 compact（用于事件追踪）
    pub compacted: bool,
}

// ─── Reason 阶段类型 ─────────────────────────────────────────────────────────

/// Reason 阶段输入
#[derive(Debug)]
pub struct ReasonInput {
    pub context: StageContext,
    /// 上一步 Act 是否产出了 tool_calls（用于构建 LLM 请求上下文）
    pub has_tool_calls: bool,
}

/// Reason 阶段输出
#[derive(Debug)]
pub struct ReasonOutput {
    /// LLM 推理结果（含 tool_calls 或 final_answer）
    pub reasoning: crate::agent::react::Reasoning,
    /// Immutable tool catalog used by this model request and its following Act.
    pub catalog: Arc<SessionToolCatalogSnapshot>,
    /// LLM 请求使用的消息快照（用于调试/追踪；Arc 共享，避免传递时再拷贝）
    pub messages_snapshot: std::sync::Arc<Vec<BaseMessage>>,
    /// 本次实际使用的输入版本；提交成功后由 Act 结清。
    pub receipt: Option<crate::session::transcript::RequestReceipt>,
}

// ─── Act 阶段类型 ────────────────────────────────────────────────────────────

/// Act 阶段输入
#[derive(Debug)]
pub struct ActInput {
    pub context: StageContext,
    /// Reason 阶段的推理结果
    pub reasoning: crate::agent::react::Reasoning,
    /// Exact catalog pinned by Reason.
    pub catalog: Arc<SessionToolCatalogSnapshot>,
    /// Reason 记录的请求覆盖范围；只有有效提交后才能结清。
    pub receipt: Option<crate::session::transcript::RequestReceipt>,
}

/// Act 阶段输出
#[derive(Debug)]
pub struct ActOutput {
    /// 是否有工具调用
    pub has_tool_calls: bool,
    /// 最终回答文本（无 tool_calls 时）
    pub final_answer: Option<String>,
}

// ─── 控制流编排 ──────────────────────────────────────────────────────────────

/// 循环运行时状态（P1-2: 显式封装 has_tool_calls，替代游离的局部变量）。
#[derive(Debug, Default)]
pub(super) struct LoopState {
    pub(super) semantic_iterations: usize,
    pub(super) initial_input_ids: std::collections::HashSet<crate::messages::MessageId>,
    /// 上一轮 Act 是否产出了 tool_calls
    pub(super) has_tool_calls: bool,
    /// 本次 Loop 是否已经准备过输入并通过系统 MCP 准入。
    pub(super) input_prepared: bool,
    /// 仅无完整工具调用的截断消耗恢复预算；完整工具结果可继续正常循环。
    pub(super) consecutive_truncations: usize,
    /// 本轮累计中断次数，不因工具进展重置。
    pub(super) stream_recoveries: usize,
}

pub(super) async fn enqueue_stream_interruption_continuation(
    context: &StageContext,
) -> crate::error::AgentResult<()> {
    use crate::session::queue::{MessageKind, MessageSource};
    use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};

    let reminder = crate::session::producer_reminders::trusted_reminder(
        ReminderCategory::Guidance,
        "model_runtime",
        "stream_interrupted",
        ReminderSeverity::Warning,
        ReminderDelivery::Required,
        "上一条回复在流式传输中被上游切断，并非你主动结束。从保存的断点继续，不要重复已输出内容或已完成的工具调用；参数被截断的工具调用需要重新发起。".into(),
        Some("模型流中断，正在继续。".into()),
        serde_json::json!({"reason": "stream_interrupted"}),
    );
    let message =
        QueuedMessage::system_reminder(MessageKind::Defer, MessageSource::SystemInjected, reminder)
            .with_policy(
                peri_acp_types::session::MessagePolicy::continue_current_run(
                    context.session.turn.execution_binding(),
                ),
            );
    context.session.queue.enqueue(message).await?;
    Ok(())
}

pub(super) async fn enqueue_truncation_continuation(
    context: &StageContext,
) -> crate::error::AgentResult<()> {
    use crate::session::queue::{MessageKind, MessageSource};
    use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};

    let reminder = crate::session::producer_reminders::trusted_reminder(
        ReminderCategory::Guidance,
        "model_runtime",
        "output_truncated",
        ReminderSeverity::Warning,
        ReminderDelivery::Required,
        "Your previous response reached the output token limit before completing the task. Continue from the saved state with a shorter response. Break large changes into smaller tool calls. Do not repeat tool calls that already completed.".into(),
        Some("Model response was truncated; continuing.".into()),
        serde_json::json!({"stop_reason": "max_tokens"}),
    );
    let message =
        QueuedMessage::system_reminder(MessageKind::Defer, MessageSource::SystemInjected, reminder)
            .with_policy(
                peri_acp_types::session::MessagePolicy::continue_current_run(
                    context.session.turn.execution_binding(),
                ),
            );
    context.session.queue.enqueue(message).await?;
    Ok(())
}

pub(super) async fn enqueue_model_continuation(
    context: &StageContext,
) -> crate::error::AgentResult<()> {
    use crate::session::queue::{MessageKind, MessageSource};
    use peri_acp_types::system_reminder::{ReminderCategory, ReminderDelivery, ReminderSeverity};

    let reminder = crate::session::producer_reminders::trusted_reminder(
        ReminderCategory::Guidance,
        "model_runtime",
        "response_continuation",
        ReminderSeverity::Warning,
        ReminderDelivery::Required,
        "The model marked its previous response as not the end of the turn. Continue from the saved state without repeating output or completed tool calls.".into(),
        Some("Model turn is incomplete; continuing.".into()),
        serde_json::json!({"stop_reason": "continue"}),
    );
    let message =
        QueuedMessage::system_reminder(MessageKind::Defer, MessageSource::SystemInjected, reminder)
            .with_policy(
                peri_acp_types::session::MessagePolicy::continue_current_run(
                    context.session.turn.execution_binding(),
                ),
            );
    context.session.queue.enqueue(message).await?;
    Ok(())
}

/// 执行单个 ReAct 阶段：emit StageStarted → 调用阶段函数 → emit StageEnded → Ok/Err 分发。
///
/// Receive/Compact/Reason/Act 四阶段共享同一「事件观测 + 错误传播」样板，
/// 阶段函数通过闭包传入（需捕获 `context.clone()` 或上游输出）。
/// 返回 `Err(LoopResult)` 时调用方直接 `return e` 即可退出循环。
pub(super) async fn run_stage<F, Fut, T>(
    context: &StageContext,
    stage: Stage,
    run: F,
) -> Result<T, LoopResult>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = crate::error::AgentResult<T>>,
{
    let start = peri_time::monotonic_now();
    context
        .runtime
        .event_bus
        .emit_observe(ObserveEvent::StageStarted {
            attempt_id: context.attempt_id().clone(),
            agent_id: context.session.agent_id,
            stage,
        });
    let out = match run().await {
        Ok(out) => {
            context
                .runtime
                .event_bus
                .emit_observe(ObserveEvent::StageEnded {
                    attempt_id: context.attempt_id().clone(),
                    agent_id: context.session.agent_id,
                    stage,
                    status: StageStatus::Done,
                    duration_ms: start.elapsed().as_millis() as u64,
                });
            out
        }
        Err(e) => {
            // S1.4：Err 路径也必须 emit StageEnded（status=Error），否则
            // StageStarted 无条件 emit 而 StageEnded 只在 Ok 分支 emit，
            // LLM 失败/cancel/工具错误等退出路径留下悬挂 Langfuse span。
            context
                .runtime
                .event_bus
                .emit_observe(ObserveEvent::StageEnded {
                    attempt_id: context.attempt_id().clone(),
                    agent_id: context.session.agent_id,
                    stage,
                    status: if matches!(&e, crate::error::AgentError::CompactPending) {
                        StageStatus::Done
                    } else {
                        StageStatus::Error
                    },
                    duration_ms: start.elapsed().as_millis() as u64,
                });
            return Err(if matches!(&e, crate::error::AgentError::Interrupted) {
                LoopResult::Interrupted
            } else {
                LoopResult::Error(e)
            });
        }
    };
    Ok(out)
}

/// child 收尾截止：到期后不再消费新输入或准入新语义迭代。
pub(crate) fn settlement_due(context: &StageContext) -> bool {
    context
        .async_ctx
        .child_settlement
        .as_ref()
        .is_some_and(|window| window.expired())
}

pub(super) async fn run_until_yield(
    context: StageContext,
    max_iterations: usize,
    mut resumed: bool,
    loop_state: &mut LoopState,
) -> LoopResult {
    let mut semantic_iterations = loop_state.semantic_iterations;
    // A deferred request keeps its iteration and tool results while Receive
    // consumes more FIFO pages or picks up a steer accepted during preparation.
    let mut deferred_steer = Vec::new();
    let execution = context.session.turn.execution_binding();
    let initial_input_ids = &loop_state.initial_input_ids;
    const MAX_TRUNCATION_CONTINUATIONS: usize = 2;

    'rcra: loop {
        // 检查 cancel
        if context.session.turn.is_cancelled() {
            return LoopResult::Interrupted;
        }
        if settlement_due(&context) {
            return LoopResult::SettlementDue {
                unprocessed_tool_calls: context.async_ctx.unprocessed_tool_calls.lock().clone(),
            };
        }

        // ── Receive（循环入口，也是退出判断点）──
        let receive_out = match run_stage(&context, Stage::Receive, || async {
            if (loop_state.has_tool_calls || resumed || !deferred_steer.is_empty())
                && (resumed || semantic_iterations < max_iterations || !deferred_steer.is_empty())
            {
                if let Some(mailbox) = &context.session.user_input_mailbox {
                    mailbox
                        .select_tool_boundary_inputs()
                        .await
                        .map_err(anyhow::Error::from)?;
                }
            }
            receive::run_receive_with_budget(
                ReceiveInput {
                    context: context.clone(),
                },
                (!resumed && deferred_steer.is_empty() && semantic_iterations >= max_iterations)
                    .then_some(initial_input_ids),
            )
            .await
        })
        .await
        {
            Ok(out) => out,
            Err(e) => return e,
        };

        if context.session.turn.is_cancelled() {
            return LoopResult::Interrupted;
        }

        // Hook 显式停止意图（PostToolBatch `continue:false`）：Receive 是循环的
        // 唯一退出口；消费到停止意图返回 `HookStopped`，不再发起模型请求。
        // 子 Agent 由 runner 按未推理义务交接；主会话由 executor 映射为正常
        // Done。停止意图已绑定执行身份，旧 run 的 Stop 不会终止新执行。
        if receive_out.stop_requested {
            // 同批已提交但不会推理的消息保留为交接义务。
            context
                .async_ctx
                .received_after_deadline
                .lock()
                .extend(receive_out.process_message_ids.clone());
            if let Some(flag) = &context.async_ctx.hook_stop_requested {
                flag.store(true, Ordering::Release);
            }
            tracing::info!(
                consumed = receive_out.consumed_count,
                "Receive: hook stop intent consumed; exiting run without further model request"
            );
            return LoopResult::HookStopped {
                unprocessed_tool_calls: context.async_ctx.unprocessed_tool_calls.lock().clone(),
            };
        }

        // Receive 的持久化等待可能跨过 D：已落库结果保留，但不再准入新语义迭代。
        if settlement_due(&context) {
            context
                .async_ctx
                .received_after_deadline
                .lock()
                .extend(receive_out.process_message_ids.clone());
            return LoopResult::SettlementDue {
                unprocessed_tool_calls: context.async_ctx.unprocessed_tool_calls.lock().clone(),
            };
        }

        // 退出判断：本轮没有可唤醒消息且上一轮无工具调用 → 检查是否该退出。
        // Info 只做状态维护，虽被 Receive 消费，但不能单独驱动 Compact → Reason → Act。
        // 工具调用结果写入 transcript 而非队列：has_tool_calls=true 时
        // wake_up_count=0 是正常状态——继续循环让 LLM 处理工具结果。
        if receive_out.wake_up_count == 0
            && receive_out.budget_deferred_count == 0
            && !loop_state.has_tool_calls
            && !resumed
            && deferred_steer.is_empty()
        {
            // Enqueue acknowledgement and the final probe close the exit race.
            // A new delivery after this boundary belongs to the runtime.
            let required = tokio::select! {
                biased;
                _ = context.session.turn.cancel_token.cancelled() => return LoopResult::Interrupted,
                required = async {
                    context.session.queue.await_pending_enqueues().await;
                    context.session.queue.has_required_for_run(&execution).await
                } => required,
            };
            match required {
                Ok(true) => continue,
                Ok(false) => return LoopResult::Completed,
                Err(error) => return LoopResult::Error(anyhow::anyhow!(error).into()),
            }
        }

        // Receive 与退出复查 都不消耗语义迭代预算。只有确实需要
        // 进入 Compact → Reason → Act 时才检查并推进预算；因此最后一轮 Act 提交
        // final answer 后，下一次 Receive 仍可作为唯一正常退出入口。
        if !resumed && deferred_steer.is_empty() && semantic_iterations >= max_iterations {
            tracing::warn!(
                max_iterations,
                semantic_iterations,
                budget_deferred_count = receive_out.budget_deferred_count,
                initial_input_count = initial_input_ids.len(),
                "ReAct v2 循环达到最大语义迭代次数"
            );
            let failure = LoopResult::Error(crate::error::AgentError::MaxIterationsExceeded(
                max_iterations,
            ));
            return failure;
        }
        if !resumed && deferred_steer.is_empty() {
            semantic_iterations += 1;
            loop_state.semantic_iterations = semantic_iterations;
            context.session.turn.advance_step();
        }

        resumed = false;
        let first = !loop_state.input_prepared;
        if let Err(error) =
            middleware_runner::run_before_input(&context, &receive_out.input_message_ids, first)
                .await
        {
            if matches!(error, crate::error::AgentError::Interrupted) {
                return LoopResult::Interrupted;
            }
            if first {
                tracing::warn!(%error, "initial input preparation failed");
            } else {
                let failure = LoopResult::Error(error);
                return failure;
            }
        }
        if first {
            match middleware_runner::ensure_system_mcp(&context).await {
                Ok(()) => loop_state.input_prepared = true,
                Err(crate::error::AgentError::Interrupted) => return LoopResult::Interrupted,
                Err(error) => {
                    let failure = LoopResult::Error(error);
                    return failure;
                }
            }
        }

        // A withdrawn or missing row cannot keep this step spinning. If
        // Receive made progress, a selected row may still be on a later page.
        let missing = if receive_out.consumed_count == 0 {
            deferred_steer.as_slice()
        } else {
            &[]
        };
        // A selected input can lie on another page of the MQ.
        if let Some(mailbox) = &context.session.user_input_mailbox {
            let pending = mailbox.pending_steer_ids(missing);
            if !pending.is_empty() {
                deferred_steer = pending;
                continue 'rcra;
            }
        }

        // ── Compact ──
        // Compact 输出（compacted 标志）当前无调用方：compact 的副作用已直接
        // 写入 transcript/flags 与事件流，此处仅保留阶段观测与错误传播。
        //
        // 模型视图复用槽从本轮 Compact 检查起算（本轮 Compact 判断前的 refresh
        // 与随后 Reason 的准备检查、请求快照共用同一份同版本视图）；每轮迭代
        // 入口清空，缓存不跨迭代常驻。
        context.model_view.reset();
        if let Err(e) = run_stage(&context, Stage::Compact, || async {
            compact::run_compact(CompactInput {
                context: context.clone(),
                has_tool_calls: loop_state.has_tool_calls,
            })
            .await
        })
        .await
        {
            return e;
        }

        // ── Reason ──
        let (reason_out, steer_gate) = match run_stage(&context, Stage::Reason, || async {
            reason::run_reason_with_admission(
                ReasonInput {
                    context: context.clone(),
                    has_tool_calls: loop_state.has_tool_calls,
                },
                Some(missing),
            )
            .await
        })
        .await
        {
            Ok(std::ops::ControlFlow::Continue(out)) => {
                deferred_steer.clear();
                out
            }
            Ok(std::ops::ControlFlow::Break(ids)) => {
                deferred_steer = ids;
                continue 'rcra;
            }
            Err(e) => {
                return e;
            }
        };

        // 完整工具仍照常执行；无工具截断必须与自然完成区分，不能靠空队列判成功。
        let truncated_without_tools = !reason_out.reasoning.needs_tool_call()
            && (reason_out.reasoning.stop_reason == peri_model::StopReason::MaxTokens
                || reason_out.reasoning.stop_reason == peri_model::StopReason::Continue);
        let model_wants_continuation = !reason_out.reasoning.needs_tool_call()
            && reason_out.reasoning.stop_reason == peri_model::StopReason::Continue;

        let stream_interruption = reason_out
            .reasoning
            .stream_interruption
            .clone()
            .filter(|_| !reason_out.reasoning.needs_tool_call());

        // ── Act ──
        let unprocessed_tool_calls: Vec<String> = reason_out
            .reasoning
            .tool_calls
            .iter()
            .map(|call| call.id.clone())
            .collect();
        // 关闭窗口会在邮箱锁内复查已选中但确认尚未返回的 Force Steer。
        drop(steer_gate);
        if context.session.turn.is_cancelled() {
            return LoopResult::Interrupted;
        }
        context.async_ctx.unprocessed_tool_calls.lock().clear();
        let act_out = match run_stage(&context, Stage::Act, || async {
            act::run_act(ActInput {
                context: context.clone(),
                reasoning: reason_out.reasoning,
                catalog: reason_out.catalog,
                receipt: reason_out.receipt,
            })
            .await
        })
        .await
        {
            Ok(out) => out,
            Err(e) => {
                return e;
            }
        };

        loop_state.has_tool_calls = act_out.has_tool_calls;
        *context.async_ctx.unprocessed_tool_calls.lock() = if act_out.has_tool_calls {
            unprocessed_tool_calls
        } else {
            Vec::new()
        };
        if let Some(interruption) = stream_interruption {
            if context.session.turn.is_cancelled() {
                return LoopResult::Interrupted;
            }
            if interruption.error.is_terminal_provider_failure() {
                let failure =
                    LoopResult::Error(crate::error::AgentError::ModelError(interruption.error));
                return failure;
            }
            loop_state.stream_recoveries += 1;
            if loop_state.stream_recoveries >= interruption.max_attempts as usize {
                let failure =
                    LoopResult::Error(crate::error::AgentError::StreamRecoveryExhausted {
                        attempts: loop_state.stream_recoveries,
                        source: interruption.error,
                    });
                return failure;
            }
            if let Err(error) = enqueue_stream_interruption_continuation(&context).await {
                return LoopResult::Error(error);
            }
        }
        if truncated_without_tools {
            loop_state.consecutive_truncations += 1;
            if loop_state.consecutive_truncations > MAX_TRUNCATION_CONTINUATIONS {
                // 终态在 v2_execute 被分类为 failure=None（stop_reason=MaxTokens、
                // turn_status=Error），该路径没有 fatal error!；此处是缺口唯一的可见记录点。
                tracing::warn!(
                    attempts = loop_state.consecutive_truncations,
                    max_continuations = MAX_TRUNCATION_CONTINUATIONS,
                    model = %context.runtime.llm.model_name(),
                    "连续无工具截断耗尽续跑预算，终止本轮"
                );
                let failure = LoopResult::Error(crate::error::AgentError::OutputTruncated {
                    attempts: loop_state.consecutive_truncations,
                });
                return failure;
            }
            if model_wants_continuation {
                if let Err(error) = enqueue_model_continuation(&context).await {
                    return LoopResult::Error(error);
                }
            } else {
                if let Err(error) = enqueue_truncation_continuation(&context).await {
                    return LoopResult::Error(error);
                }
            }
        } else {
            loop_state.consecutive_truncations = 0;
        }
        // RCRA：无论 has_tool_calls 是 true 或 false，统一回 Receive 开始新一轮迭代
        continue;
    }
}
