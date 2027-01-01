//! Receive 阶段 — 原子移交 MQ
//!
//! Receive 是循环入口和唯一消息消费点：存储在同一事务中把选中行写入
//! `messages` 并删除 MQ 行，成功后才 mirror Transcript、发布交付事件并进入
//! Compact/Reason/Act（`docs/design/14-thread-mq.md`「Receive 与关闭」）。

use crate::agent::events_v2::{ObserveEvent, RenderEvent, StateEvent};
use crate::agent::stages::StageContext;
use crate::session::{MessageKind, MessageSource, QueuedMessage, QueuedPayload};
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::session::{
    ExecutionBinding, MessageDisposition, MqEntry, MqFilter, MqReceivePurpose, MqReceiveStatus,
};
use peri_acp_types::store::PersistedPayload;
use std::collections::HashSet;

/// The warning has replaced the guard in history. An automatic Goal retry
/// would no longer encounter that guard before entering Reason.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct UnresolvedMcpDispatch(pub(crate) String);

// ─── Receive 阶段类型 ────────────────────────────────────────────────────────

/// Receive 阶段输入
#[derive(Debug)]
pub struct ReceiveInput {
    pub context: StageContext,
}

/// Receive 阶段输出
#[derive(Debug)]
pub struct ReceiveOutput {
    /// 本轮消费的消息数量（含不唤醒循环的 Info）
    pub consumed_count: usize,
    /// 本轮消费的可驱动语义续跑消息数量（Prompt / Defer）
    pub wake_up_count: usize,
    /// 预算不足而保留在队列中的后续新增 EnsureProcessing 输入数量。
    pub budget_deferred_count: usize,
    /// 本次消费的非空用户 Human 消息身份，供首次输入准备精准处理。
    pub input_message_ids: Vec<crate::messages::MessageId>,
    /// 本轮已 canonical 提交、且本应驱动语义迭代的消息身份；由 loop 在
    /// 判定收尾截止时统一登记为未推理义务，避免 Receive 内部 check-then-check 竞态。
    pub process_message_ids: Vec<crate::messages::MessageId>,
    /// 本轮消费到 hook 的显式停止意图（`continue:false`）：循环必须经 Receive
    /// 唯一退出口结束，不得再发起额外模型请求。
    pub stop_requested: bool,
}

fn synthetic_defer_text(message: &QueuedMessage) -> Option<String> {
    match (&message.kind, &message.payload) {
        (MessageKind::Defer, QueuedPayload::Message(message)) => {
            Some(message.content().to_string())
        }
        _ => None,
    }
}

/// 运行 Receive 阶段
pub async fn run_receive(input: ReceiveInput) -> crate::error::AgentResult<ReceiveOutput> {
    run_receive_with_budget(input, None).await
}

pub(super) async fn run_receive_with_budget(
    input: ReceiveInput,
    exhausted_after: Option<&HashSet<crate::messages::MessageId>>,
) -> crate::error::AgentResult<ReceiveOutput> {
    // 已在队尾的 Stop 或 MCP 未决记录必须先于下一次模型请求生效。
    // 仍按原顺序逐页提交，每次提交前重新检查取消和预算。
    let mut stalled_pages = 0usize;
    let (mut output, mut more_controls) = receive_page(&input, exhausted_after).await?;
    let mut last_progress = output.consumed_count > 0 || output.budget_deferred_count > 0;
    while more_controls
        && !output.stop_requested
        && output.budget_deferred_count == 0
        && !super::react_loop::settlement_due(&input.context)
    {
        if !last_progress {
            stalled_pages += 1;
            if stalled_pages >= MAX_STALLED_RECEIVE_PAGES {
                return Err(
                    anyhow::anyhow!("no progress toward pending Receive control message").into(),
                );
            }
        } else {
            stalled_pages = 0;
        }
        let (page, more) = receive_page(&input, exhausted_after).await?;
        let progressed = page.consumed_count > 0 || page.budget_deferred_count > 0;
        output.consumed_count += page.consumed_count;
        output.wake_up_count += page.wake_up_count;
        output.input_message_ids.extend(page.input_message_ids);
        output.process_message_ids.extend(page.process_message_ids);
        output.budget_deferred_count = page.budget_deferred_count;
        output.stop_requested = page.stop_requested;
        more_controls = more;
        last_progress = progressed;
    }
    Ok(output)
}

/// Missing rows may be consumed by another writer between selection and commit;
/// retry a bounded number of pages before failing an unresolved control scan.
const MAX_STALLED_RECEIVE_PAGES: usize = 4;

fn stops_execution(entry: &MqEntry, execution: &ExecutionBinding) -> bool {
    entry.source == MessageSource::HookStopIntent
        && entry.policy.disposition(execution) != MessageDisposition::Suppressed
}

async fn receive_page(
    input: &ReceiveInput,
    exhausted_after: Option<&HashSet<crate::messages::MessageId>>,
) -> crate::error::AgentResult<(ReceiveOutput, bool)> {
    let execution = input.context.session.turn.execution_binding();
    let queue = input.context.session.queue.clone();
    let cancel = &input.context.session.turn.cancel_token;
    // Receive 是消费能力：只有生命周期 owner 视图能取得许可并原子移交。
    let owner = queue.owner();
    let permit = owner.begin_receive(MqReceivePurpose::ModelLoop, execution.clone());
    // Stop 可中断只读选择，独立写入仍由 MQ 持有，不借旧执行摄取迟到的结果。
    let (selected, more_controls) = cancel
        .run_until_cancelled(async {
            queue.await_pending_enqueues().await;
            let unresolved_guard =
                super::tool_dispatch::mcp_guard::settle_pending(&queue, &execution).await?;
            let filter = MqFilter {
                selected_user_inputs: Some(queue.producer().selected_input_ids()),
                ..MqFilter::default()
            };
            let matches: fn(&MqEntry, &ExecutionBinding) -> bool = if unresolved_guard {
                |entry, execution| {
                    stops_execution(entry, execution)
                        || super::tool_dispatch::mcp_guard::is_guard(entry)
                }
            } else {
                stops_execution
            };
            owner
                .select_for_receive_with_lookahead(&permit, filter, matches)
                .await
        })
        .await
        .ok_or(crate::error::AgentError::Interrupted)??;
    // 停止意图只在产生它的执行中生效；resume 后新执行看到的旧 Stop 按
    // Suppressed 处理（存储只删行、不写历史，也不停新 run）。
    let stop_requested = selected
        .iter()
        .any(|item| stops_execution(&item.entry, &execution));
    // 旧草稿可以在本轮最后一次 Act 才获准发送。按入口时的资格保留后来选中的输入，
    // 入队时间只决定顺序。Stop 生效时不因预算推迟。
    let (mut consumed, deferred) = if stop_requested {
        (selected, Vec::new())
    } else if let Some(initial_ids) = exhausted_after {
        let cut = selected
            .iter()
            .position(|item| {
                item.entry.policy.ensures_processing() && !initial_ids.contains(&item.entry.id)
            })
            .unwrap_or(selected.len());
        let mut selected = selected;
        let deferred = selected.split_off(cut);
        (selected, deferred)
    } else {
        (selected, Vec::new())
    };
    let unknown_mcp = cancel
        .run_until_cancelled(super::tool_dispatch::mcp_guard::reconcile(
            &queue,
            &mut consumed,
        ))
        .await
        .ok_or(crate::error::AgentError::Interrupted)??;
    let budget_deferred_count = deferred
        .iter()
        .filter(|item| item.entry.policy.ensures_processing())
        .count();
    // MQ 原子移交直接写存储；先排空 writer 中更早排队的历史追加，否则
    // 先 append 后移交（如 spawn 的身份 System）会在持久历史里倒序。
    if !consumed.is_empty() {
        let writer = input.context.session.transcript.read().persist_tx_handle();
        if let Some(writer) = writer {
            match crate::session::MessageTranscript::flush_via_tx(&writer).await {
                Ok(()) => {}
                // writer 已结束：后续追加同样会失败，交给 handoff 结构化上报。
                Err(error)
                    if error
                        .downcast_ref::<crate::session::transcript::FlushError>()
                        .is_some_and(|error| {
                            matches!(error, crate::session::transcript::FlushError::WriterClosed)
                        }) => {}
                Err(error) => return Err(anyhow::anyhow!(error).into()),
            }
        }
    }
    // 一旦发起原子移交，就必须核对提交事实并完成交付确认，不能中途丢弃。
    if cancel.is_cancelled() {
        return Err(crate::error::AgentError::Interrupted);
    }
    let outcome = owner
        .receive(permit, consumed)
        .await
        .map_err(|error| anyhow::anyhow!(error))?;

    let mut user_inputs: Vec<(crate::messages::MessageId, crate::messages::MessageContent)> =
        Vec::new();
    let mut consumed_count = 0usize;
    let mut wake_up_count = 0usize;
    let mut conflict_count = 0usize;
    let mut prompt_count = 0usize;
    let mut defer_count = 0usize;
    let mut info_count = 0usize;
    let mut process_message_ids = Vec::new();
    for item in &outcome.items {
        let Some(entry) = &item.entry else {
            if item.status == MqReceiveStatus::Missing {
                tracing::warn!(
                    id = %item.id.as_uuid(),
                    "Receive: selected MQ row disappeared before handoff"
                );
            }
            continue;
        };
        match item.status {
            MqReceiveStatus::Suppressed => {
                consumed_count += 1;
                // 空 Prompt（keepgoing）只在存储里删行、不写历史，但仍须驱动本轮
                // 语义；旧执行绑定的 Stop 策略处置为 Suppressed，不得借此唤醒。
                if entry.policy.disposition(&execution) == MessageDisposition::Process {
                    wake_up_count += 1;
                }
                tracing::debug!(
                    id = %item.id.as_uuid(),
                    "Receive: suppressed stale MQ row without writing history"
                );
                continue;
            }
            MqReceiveStatus::Missing => continue,
            MqReceiveStatus::Conflict => {
                // 存储已删除冲突行，避免阻塞后续输入；历史保持不变。
                // 身份冲突必须显式失败（`docs/design/14-thread-mq.md`「Receive 与关闭」），
                // 不能当作正常移交继续跑一轮模型调用。
                conflict_count += 1;
                tracing::warn!(
                    id = %item.id.as_uuid(),
                    "Receive: MQ row conflicts with existing history; row removed without write"
                );
                continue;
            }
            MqReceiveStatus::Committed | MqReceiveStatus::AlreadyPresent => {}
        }
        consumed_count += 1;
        match entry.kind {
            MessageKind::Prompt => prompt_count += 1,
            MessageKind::Defer => defer_count += 1,
            MessageKind::Info => info_count += 1,
        }
        if item.status == MqReceiveStatus::Committed
            && entry.policy.disposition(&execution) == MessageDisposition::Process
        {
            wake_up_count += 1;
            if let Some(id) = payload_id(&entry.payload) {
                process_message_ids.push(id);
            }
        }
        if entry.source == MessageSource::UserInput {
            if let PersistedPayload::Message(crate::messages::BaseMessage::Human { id, content }) =
                &entry.payload
            {
                if !content.is_empty() {
                    user_inputs.push((*id, content.clone()));
                }
            }
        }
        process_entry(&input.context, entry, item.status).await;
    }

    // 排队等待只取真正从 MQ 拿到的行（Missing/Conflict 未移交，不参与）。
    // 解析失败的时间丢弃而非按字符串猜序；保留原始值交给消费侧换算，事件不预计算。
    let oldest_enqueued_at = outcome
        .items
        .iter()
        .filter(|item| {
            matches!(
                item.status,
                MqReceiveStatus::Committed
                    | MqReceiveStatus::AlreadyPresent
                    | MqReceiveStatus::Suppressed
            )
        })
        .filter_map(|item| item.entry.as_ref())
        .filter_map(|entry| {
            chrono::DateTime::parse_from_rfc3339(&entry.enqueued_at)
                .ok()
                .map(|at| (at.with_timezone(&chrono::Utc), entry.enqueued_at.clone()))
        })
        .min_by_key(|(at, _)| *at)
        .map(|(_, raw)| raw);

    if consumed_count > 0 || budget_deferred_count > 0 {
        input
            .context
            .runtime
            .event_bus
            .emit_observe(ObserveEvent::MessageQueueDrained {
                attempt_id: input.context.attempt_id().clone(),
                agent_id: input.context.session.agent_id,
                prompt: prompt_count,
                defer: defer_count,
                info: info_count,
                oldest_enqueued_at,
            });
    }

    let user_ids: Vec<_> = user_inputs.iter().map(|(id, _)| *id).collect();
    if let Some(mailbox) = &input.context.session.user_input_mailbox {
        mailbox.mark_claimed(&user_ids).await;
    }
    if !user_inputs.is_empty() {
        if let Some(mailbox) = &input.context.session.user_input_mailbox {
            let delivered = mailbox.mark_delivered(&user_inputs).await;
            for (id, content) in user_inputs {
                let input_id = id.as_uuid().to_string();
                if delivered.contains(&input_id) {
                    // 交付事件走同一条 render FIFO，但只等待容量、不降级丢弃：
                    // forwarder 按 FIFO 消费时补打 session_seq 并绑定交付日志，
                    // 事件在后续任意路径丢失时仍能按该序号在水位前补发。
                    input
                        .context
                        .runtime
                        .event_bus
                        .emit_render_reliable(RenderEvent::UserInputDelivered {
                            attempt_id: input.context.attempt_id().clone(),
                            agent_id: input.context.session.agent_id,
                            generation: mailbox.generation().to_owned(),
                            input_id,
                            content,
                        })
                        .await;
                }
            }
        }
    }

    tracing::debug!(
        attempt_id = %input.context.session.turn.attempt_id(),
        consumed_count,
        budget_deferred_count,
        "Receive 阶段原子移交 MQ"
    );

    let conflict = (conflict_count > 0).then(|| {
        format!(
            "thread MQ identity conflict: {conflict_count} row(s) removed without writing history"
        )
    });
    if let Some(warning) = unknown_mcp {
        // 同页的身份冲突也要上报，但不能把未决的外部写入降级为可自动恢复的错误。
        let warning = match conflict {
            Some(conflict) => format!("{conflict}\n{warning}"),
            None => warning,
        };
        return Err(anyhow::Error::new(UnresolvedMcpDispatch(warning)).into());
    }
    if let Some(conflict) = conflict {
        return Err(anyhow::anyhow!(conflict).into());
    }

    Ok((
        ReceiveOutput {
            consumed_count,
            wake_up_count,
            budget_deferred_count,
            input_message_ids: user_ids,
            process_message_ids,
            stop_requested,
        },
        more_controls,
    ))
}

fn payload_id(payload: &PersistedPayload) -> Option<crate::messages::MessageId> {
    match payload {
        PersistedPayload::Message(message) => Some(message.id()),
        PersistedPayload::SystemReminder { id, .. } => Some(*id),
    }
}

fn already_present_mirror(
    flags: &Result<
        std::collections::HashMap<crate::messages::MessageId, peri_acp_types::store::MessageFlags>,
        peri_acp_types::session_resources::SessionResourceError,
    >,
    id: crate::messages::MessageId,
) -> bool {
    !matches!(flags, Ok(flags) if flags.get(&id).is_some_and(|flags| flags.excluded))
}

/// 已提交行只 mirror 热态，不再触发同一条数据库写入。
async fn process_entry(
    context: &StageContext,
    entry: &peri_acp_types::session::MqEntry,
    status: MqReceiveStatus,
) {
    let message = QueuedMessage::from_mq_entry(entry.clone());
    let delivery_id = message.delivery_id;
    let payload_id = payload_id(&entry.payload);

    if status == MqReceiveStatus::Committed {
        // 存储事务已经提交；这里只安装热态，禁止再走异步持久化 writer。
        let newly_committed = context
            .session
            .transcript
            .write()
            .mirror_committed_payload(entry.payload.clone());
        if !newly_committed {
            return;
        }
        emit_entry(context, &message, &entry.payload).await;
        return;
    }

    // AlreadyPresent：历史已有同 ID 同内容，不再发射；热态缺失且未排除时补 mirror。
    let hot_missing =
        payload_id.is_some_and(|id| context.session.transcript.read().get(id).is_none());
    if !hot_missing {
        return;
    }
    if let PersistedPayload::SystemReminder { reminder, .. } = &entry.payload {
        let id = delivery_id.unwrap_or_default();
        if context.session.transcript.read().is_excluded(id) {
            tracing::debug!(delivery_id = %id.as_uuid(), "already archived");
            return;
        }
        let port = context.session.transcript.read().idempotent_reminder_port();
        let Some((resources, thread_id, _)) = port else {
            context
                .session
                .transcript
                .write()
                .mirror_committed_reminder(id, reminder.clone());
            return;
        };
        let flags = resources.load_message_flags(&thread_id, &[id]).await;
        if let Err(error) = &flags {
            // 存储抖动按未排除处理，避免已提交提醒从热态静默消失。
            tracing::warn!(
                delivery_id = %id.as_uuid(),
                %error,
                "already-present reminder flags unavailable; mirroring as active"
            );
        }
        if already_present_mirror(&flags, id) {
            context
                .session
                .transcript
                .write()
                .mirror_committed_reminder(id, reminder.clone());
        } else {
            // A duplicate delivery must never resurrect archived history.
            context.session.transcript.write().remember_excluded(id);
            tracing::debug!(delivery_id = %id.as_uuid(), "already archived");
        }
    } else {
        context
            .session
            .transcript
            .write()
            .mirror_committed_payload(entry.payload.clone());
    }
}

async fn emit_entry(context: &StageContext, message: &QueuedMessage, payload: &PersistedPayload) {
    if let PersistedPayload::SystemReminder { reminder, .. } = payload {
        let outcome = context
            .runtime
            .event_bus
            .emit_state_reliable(StateEvent::ProtocolEvent {
                attempt_id: context.attempt_id().clone(),
                agent_id: context.session.agent_id,
                event: Box::new(ExecutorEvent::SystemReminder {
                    reminder: reminder.as_reminder().clone(),
                    source_agent_id: None,
                }),
            })
            .await;
        if outcome == peri_acp_types::event_v2::EmitOutcome::Closed {
            tracing::warn!(
                attempt_id = %context.attempt_id(),
                "ProtocolEvent 接收端关闭；总线已记录需重同步"
            );
        }
    } else if let Some(text) = synthetic_defer_text(message) {
        context
            .runtime
            .event_bus
            .emit_state(StateEvent::SyntheticUserMessage {
                attempt_id: context.attempt_id().clone(),
                agent_id: context.session.agent_id,
                text,
            });
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "receive_test.rs"]
mod tests;

#[cfg(test)]
#[path = "receive_delivery_test.rs"]
mod delivery_tests;
