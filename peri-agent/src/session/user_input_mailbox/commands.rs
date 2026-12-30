//! 入队、立即发送与取回命令，以及命令回执与发送选择。

use std::collections::HashSet;

use peri_acp_types::messages::MessageId;
use peri_acp_types::session::DispatchUserInputsRequest;
use peri_acp_types::session::EnqueueUserInputRequest;
use peri_acp_types::session::MqCancelOutcome;
use peri_acp_types::session::MqEnqueueDisposition;
use peri_acp_types::session::MqEntry;
use peri_acp_types::session::MqSendStatus;
use peri_acp_types::session::PluginSelection;
use peri_acp_types::session::QueuedMessage;
use peri_acp_types::session::TakeBackUserInputRequest;
use peri_acp_types::session::UserInput;
use peri_acp_types::session::UserInputItemResult;
use peri_acp_types::session::UserInputQueueReceipt;
use peri_acp_types::session::UserInputState;

use crate::session::user_input_mailbox::mailbox::InputAdmission;
use crate::session::user_input_mailbox::window::DELIVERY_JOURNAL_CAPACITY;
use crate::session::user_input_mailbox::MailboxState;
use crate::session::user_input_mailbox::UserInputMailbox;
use crate::session::user_input_mailbox::UserInputQueueError;

pub(super) const PENDING_CAPACITY: usize = 32;

/// dispatch 等待空闲会话确认移交的上限；只用于同一次调用内消除显而易见的
/// 「已接纳 vs 已移交」歧义，必须远小于用户可感知的停顿。
pub(super) const DISPATCH_HANDOFF_WINDOW: std::time::Duration =
    std::time::Duration::from_millis(50);

/// 入队 future 可先于 MQ 写入被取消。释放本次预留，让后续快照能恢复已提交的行。
struct Admission<'a> {
    mailbox: &'a UserInputMailbox,
    input: Option<uuid::Uuid>,
}

impl Admission<'_> {
    fn release(&mut self, state: &mut MailboxState) {
        if let Some(id) = self.input.take() {
            let pending = &mut state.admissions_in_flight;
            let index = pending
                .iter()
                .position(|other| *other == id)
                .expect("reserved input");
            pending.swap_remove(index);
        }
    }
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        if self.input.is_some() {
            self.release(&mut self.mailbox.state.lock());
        }
    }
}

/// 并发 enqueue 的既有行裁决。
///
/// 前置指纹检查与 MQ 提交之间存在窗口；存储对 `Existing` 只比较正文/原稿，
/// 选择不同的请求不能借用先到者的成功回执。
pub(super) fn existing_selection_match(
    disposition: MqEnqueueDisposition,
    entry: &MqEntry,
    requested: &[PluginSelection],
) -> Result<(), UserInputQueueError> {
    if disposition == MqEnqueueDisposition::Existing && entry.plugin_selections != requested {
        return Err(UserInputQueueError::IdentityConflict);
    }
    Ok(())
}

/// 用邮箱内已持久化的身份指纹复核等待期间出现的并发事实。
///
/// `AlreadyHandedOff` 的 `entry` 是本次请求的投影，无法据此比较选择；第一请求的
/// 记录或终态身份可能在 MQ await 期间写入邮箱，指纹包含选择与正文，可作为权威来源。
pub(super) fn ensure_stored_fingerprint(
    stored: Option<u64>,
    requested: u64,
) -> Result<(), UserInputQueueError> {
    if stored.is_some_and(|stored| stored != requested) {
        return Err(UserInputQueueError::IdentityConflict);
    }
    Ok(())
}

/// 撤回回执的插件选择来源。
///
/// 被删除的 MQ 行与名称同批写入，是并发对账下仍可读取的事实；运行期记录可能
/// 已在取消提交后、取回恢复前被剪除。旧行没有选择时才回退记录缓存。
pub(super) fn taken_back_selections(
    entry: &MqEntry,
    record_selections: Option<Vec<PluginSelection>>,
) -> Vec<PluginSelection> {
    if entry.plugin_selections.is_empty() {
        record_selections.unwrap_or_default()
    } else {
        entry.plugin_selections.clone()
    }
}

impl UserInputMailbox {
    pub async fn enqueue(
        &self,
        request: &EnqueueUserInputRequest,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        self.enqueue_with_policy(request, false).await
    }

    /// 工具边界模式下，只有空闲且队列为空的首条 Enter 可以主动启动执行。
    pub async fn enqueue_at_tool_boundary(
        &self,
        request: &EnqueueUserInputRequest,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        self.enqueue_with_policy(request, true).await
    }

    async fn enqueue_with_policy(
        &self,
        request: &EnqueueUserInputRequest,
        tool_boundary: bool,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        let fingerprint = crate::session::user_input_mailbox::state::compute_fingerprint((
            "enqueue",
            request,
            tool_boundary,
        ));
        // 已接受的命令在关闭后仍回放既有回执（含指纹冲突检查）：幂等重试
        // 只返回此前结果，不重新准入输入；关闭闸门放行的重试依赖这一点。
        self.validate_session(&request.session_id, &request.generation)?;
        if let Some(receipt) = self.replay(&request.command_id, fingerprint).await? {
            return Ok(receipt);
        }
        self.validate_current(
            &request.session_id,
            &request.generation,
            &request.command_id,
        )?;
        crate::session::user_input_mailbox::state::validate_input_id(&request.input_id)?;
        let input_uuid =
            uuid::Uuid::parse_str(&request.input_id).expect("input id was validated above");
        if request.content.is_empty() {
            return Err(UserInputQueueError::EmptyContent);
        }
        let input_fingerprint = crate::session::user_input_mailbox::state::fingerprint_for(
            &request.input_id,
            &request.content,
            &request.original_draft,
            &request.plugin_selections,
        );
        let mut boundary_attempt = None;
        let mut admission = InputAdmission::Prompt;
        let early = {
            let mut state = self.state.lock();
            self.validate(
                &state,
                &request.session_id,
                &request.generation,
                &request.command_id,
            )?;
            if let Some(record) = state
                .records
                .iter()
                .find(|record| record.input_id == request.input_id)
            {
                if record.fingerprint != input_fingerprint {
                    return Err(UserInputQueueError::IdentityConflict);
                }
                // 已经在待发或执行中：重复 enqueue 不改写既有事实。
                let results = crate::session::user_input_mailbox::state::results_for(
                    &state,
                    std::slice::from_ref(&request.input_id),
                );
                crate::session::user_input_mailbox::state::remember_command(
                    &mut state,
                    &request.command_id,
                    fingerprint,
                    results.clone(),
                    None,
                );
                Some(results)
            } else if let Some(identity) = state.terminal_identities.get(&input_uuid) {
                if identity.fingerprint != input_fingerprint {
                    return Err(UserInputQueueError::IdentityConflict);
                }
                let results = crate::session::user_input_mailbox::state::results_for(
                    &state,
                    std::slice::from_ref(&request.input_id),
                );
                crate::session::user_input_mailbox::state::remember_command(
                    &mut state,
                    &request.command_id,
                    fingerprint,
                    results.clone(),
                    None,
                );
                Some(results)
            } else {
                let pending = state
                    .records
                    .iter()
                    .filter(|record| {
                        crate::session::user_input_mailbox::state::is_pending(record.state)
                    })
                    .count()
                    + state.admissions_in_flight.len();
                if pending >= PENDING_CAPACITY
                    || state.delivery_journal.len()
                        + crate::session::user_input_mailbox::window::reserved_delivery_slots(
                            &state,
                        )
                        + state.admissions_in_flight.len()
                        >= DELIVERY_JOURNAL_CAPACITY
                {
                    return Err(UserInputQueueError::Capacity);
                }
                state.admissions_in_flight.push(input_uuid);
                // 在准入锁内固定 Enter 所属 attempt：MQ await 期间可能换 attempt，
                // 不能在记录创建时改绑到后来者。
                if tool_boundary {
                    boundary_attempt = state.running_ticket().cloned();
                    if state.active.is_some() {
                        admission = InputAdmission::Steer;
                    } else if pending != 0 {
                        admission = InputAdmission::Draft;
                    }
                }
                None
            }
        };
        if let Some(results) = early {
            return Ok(self.receipt(results, None).await);
        }

        let mut reservation = Admission {
            mailbox: self,
            input: Some(input_uuid),
        };
        let message = QueuedMessage::prompt(
            peri_acp_types::session::MessageSource::UserInput,
            peri_acp_types::messages::BaseMessage::Human {
                id: MessageId::from(input_uuid),
                content: request.content.clone(),
            },
        )
        .with_original_draft(request.original_draft.clone())
        .with_plugin_selections(request.plugin_selections.clone())
        // 用户输入是必须处理的消息；「未 dispatch 不激活」由 MQ 的发送选择
        // （`send_inputs`）保证，而不是把策略降级为 passive。
        .with_policy(peri_acp_types::session::MessagePolicy::ensure_processing());
        let outcome = self
            .inbox
            .queue()
            .enqueue(message)
            .await
            .map_err(|error| UserInputQueueError::Store(error.to_string()))?;

        let (results, cancel_inserted, conflict) = {
            let mut state = self.state.lock();
            reservation.release(&mut state);
            // 并发 enqueue 都可能通过前置指纹检查：MQ 的 Existing 只比较正文/原稿，
            // 选择不同时存储行属于先到者，本次请求必须按身份冲突拒绝。
            let conflict = existing_selection_match(
                outcome.disposition,
                &outcome.entry,
                &request.plugin_selections,
            )
            .and_then(|()| {
                // AlreadyHandedOff 的 entry 是请求投影，选择比较必须回读邮箱权威身份。
                let stored_fingerprint = state
                    .records
                    .iter()
                    .find(|record| record.input_id == request.input_id)
                    .map(|record| record.fingerprint)
                    .or_else(|| {
                        state
                            .terminal_identities
                            .get(&input_uuid)
                            .map(|identity| identity.fingerprint)
                    });
                ensure_stored_fingerprint(stored_fingerprint, input_fingerprint)
            })
            .err();
            if let Some(error) = conflict {
                // 身份冲突发生在 MQ 提交之后：本次 Inserted 的行必须撤回，否则调用方
                // 收到失败后下一次 Receive 仍会消费它。Existing 行属于先到者，不能替
                // 对方删除。
                let cancel_inserted = outcome.disposition == MqEnqueueDisposition::Inserted;
                (Vec::new(), cancel_inserted, Some(error))
            } else {
                // 撤回与 enqueue 的 MQ await 可以交错：take_back 在等待期间清理了
                // Queued 记录并写入 `Withdrawn` 身份，而本调用仍持有已提交的 MQ 行。
                // 终态身份优先，既不复活待发记录，也要取消本次插入的行。
                let terminal = state
                    .terminal_identities
                    .get(&input_uuid)
                    .map(|identity| identity.state);
                let mut cancel_inserted = false;
                match outcome.disposition {
                    MqEnqueueDisposition::Inserted | MqEnqueueDisposition::Existing => {
                        if terminal.is_some() {
                            cancel_inserted = true;
                        } else {
                            if !state
                                .records
                                .iter()
                                .any(|record| record.input_id == request.input_id)
                            {
                                let seq = state.next_record_seq();
                                let mut record =
                                    crate::session::user_input_mailbox::InputRecord::new(
                                        request.input_id.clone(),
                                        input_fingerprint,
                                        seq,
                                        request.content.clone(),
                                        request.original_draft.clone(),
                                        request.plugin_selections.clone(),
                                    );
                                record.admission = admission;
                                record.boundary_attempt = boundary_attempt;
                                state.records.push(record);
                                state.revision += 1;
                                if admission == InputAdmission::Prompt
                                    && (state.active.is_none() || state.paused)
                                {
                                    state.paused = false;
                                    crate::session::user_input_mailbox::state::promote_next(
                                        &mut state,
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                }
                let results = crate::session::user_input_mailbox::state::handed_off_results(
                    outcome.disposition,
                    crate::session::user_input_mailbox::state::results_for(
                        &state,
                        std::slice::from_ref(&request.input_id),
                    ),
                    &request.input_id,
                );
                crate::session::user_input_mailbox::state::remember_command(
                    &mut state,
                    &request.command_id,
                    fingerprint,
                    results.clone(),
                    None,
                );
                (results, cancel_inserted, None)
            }
        };
        if cancel_inserted {
            let id = MessageId::from(input_uuid);
            match self.inbox.queue().cancel_user_input(&id).await {
                Ok(MqCancelOutcome::Cancelled(_) | MqCancelOutcome::NotFound) => {}
                Ok(MqCancelOutcome::AlreadyHandedOff) => {
                    // 已移交的行无法回删；dispatch 结算会按同一 identity 收敛为终态。
                    tracing::warn!(
                        input_id = %request.input_id,
                        "withdrawn input was already handed off during enqueue"
                    );
                }
                Err(error) => {
                    return Err(UserInputQueueError::Store(error.to_string()));
                }
            }
        }
        if let Some(error) = conflict {
            return Err(error);
        }
        Ok(self.receipt(results, None).await)
    }

    pub async fn dispatch(
        &self,
        request: &DispatchUserInputsRequest,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        self.dispatch_with_policy(request, true).await
    }

    /// Admit a prompt without interrupting a model request already in flight.
    pub async fn dispatch_non_interrupting(
        &self,
        request: &DispatchUserInputsRequest,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        self.dispatch_with_policy(request, false).await
    }

    async fn dispatch_with_policy(
        &self,
        request: &DispatchUserInputsRequest,
        may_interrupt: bool,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        let fingerprint = crate::session::user_input_mailbox::state::compute_fingerprint((
            "dispatch",
            request,
            may_interrupt,
        ));
        self.validate_session(&request.session_id, &request.generation)?;
        if let Some(receipt) = self.replay(&request.command_id, fingerprint).await? {
            return Ok(receipt);
        }
        self.validate_current(
            &request.session_id,
            &request.generation,
            &request.command_id,
        )?;
        let mut distinct = std::collections::HashSet::new();
        if request.input_ids.iter().any(|id| {
            crate::session::user_input_mailbox::state::validate_input_id(id).is_err()
                || !distinct.insert(id)
        }) {
            return Err(UserInputQueueError::InvalidIdentity);
        }
        let direct_selection = if may_interrupt {
            None
        } else {
            Some(self.direct_selection.lock().await)
        };
        let promoted = {
            let mut state = self.state.lock();
            self.validate(
                &state,
                &request.session_id,
                &request.generation,
                &request.command_id,
            )?;
            let mut promoted = crate::session::user_input_mailbox::state::promote_ids(
                &mut state,
                &request.input_ids,
            );
            for record in &state.records {
                if record.state == UserInputState::Dispatching
                    && request.input_ids.contains(&record.input_id)
                    && !promoted.contains(&record.input_id)
                {
                    promoted.push(record.input_id.clone());
                }
            }
            if !promoted.is_empty() {
                // 同一个 ID 的新命令也可以在 Stop 对账期间重新取得发送资格。
                let seq = state.next_record_seq();
                // 只有标准 ACP prompt 使用 non-interrupting 派发。不能按连接推断，
                // 同一 stdio 连接也可以派发普通队列输入。
                for record in &mut state.records {
                    if promoted.contains(&record.input_id) {
                        record.seq = seq;
                        record.direct_prompt = !may_interrupt;
                    } else if may_interrupt && record.state == UserInputState::Queued {
                        // 单发和全发都只选择点击时的 ID。当前工具批次结束后，
                        // 未选中的旧 Steer 不能借这次派发一起进入 Receive。
                        record.boundary_attempt = None;
                    }
                }
                for id in &promoted {
                    if !state.ready.contains(id) {
                        state.ready.push(id.clone());
                    }
                }
                state.paused = false;
            }
            promoted
        };
        let ids: Vec<MessageId> = promoted
            .iter()
            .map(|id| MessageId::from(uuid::Uuid::parse_str(id).expect("准入已校验 UUID")))
            .collect();
        let send = if ids.is_empty() {
            None
        } else {
            let queue = self.inbox.queue();
            let selection = queue
                .send_inputs(ids)
                .await
                .map_err(|error| UserInputQueueError::Store(error.to_string()))?;
            drop(direct_selection);
            // Keep the managed attempt alive until its dispatch can return.
            // ModelRequestGuard rejects a stale decision if Reason finishes first.
            Some(
                queue
                    .confirm_send_within(selection, DISPATCH_HANDOFF_WINDOW)
                    .await,
            )
        };
        let statuses: Vec<(String, MqSendStatus)> = promoted
            .iter()
            .map(|id| {
                let status = send.as_ref().and_then(|outcome| {
                    uuid::Uuid::parse_str(id)
                        .ok()
                        .and_then(|uuid| outcome.status_of(&MessageId::from(uuid)))
                });
                // 没有结论时按未知处理：不能把它当作「不存在」而删掉待发记录。
                (id.clone(), status.unwrap_or(MqSendStatus::Unknown))
            })
            .collect();
        let accepted: HashSet<MessageId> = statuses
            .iter()
            .filter(|(_, status)| {
                matches!(status, MqSendStatus::Accepted | MqSendStatus::HandedOff)
            })
            .filter_map(|(id, _)| uuid::Uuid::parse_str(id).ok().map(MessageId::from))
            .collect();
        let mut unknown = Vec::new();
        let results = {
            let mut state = self.state.lock();
            // 已摄取（Claimed/Delivered）的输入已进入当次请求的上下文，不能再触发
            // 打断；仍在 Dispatching 的接纳才需要中断。Stop/失败收尾把记录放回
            // Queued 时，本次接纳已不属于当前执行：不记录移交，并在同一临界区
            // 撤回选择，避免留下「Queued 且已挑选」的不可领取记录。
            let mut unconsumed_handoff = false;
            let mut stale = Vec::new();
            if !accepted.is_empty() {
                for record in &mut state.records {
                    if !promoted.contains(&record.input_id)
                        || !accepted
                            .iter()
                            .any(|id| id.as_uuid().to_string() == record.input_id)
                    {
                        continue;
                    }
                    match record.state {
                        UserInputState::Dispatching => {
                            record.handed_off = true;
                            unconsumed_handoff = true;
                        }
                        UserInputState::Claimed | UserInputState::Delivered => {
                            record.handed_off = true;
                        }
                        UserInputState::Queued => stale.push(record.input_id.clone()),
                        _ => {}
                    }
                }
                if !stale.is_empty() {
                    let stale_ids: Vec<MessageId> = stale
                        .iter()
                        .filter_map(|id| uuid::Uuid::parse_str(id).ok().map(MessageId::from))
                        .collect();
                    self.inbox.queue().withdraw_send_inputs(&stale_ids);
                }
                if unconsumed_handoff {
                    state.interrupt_for_steer(may_interrupt);
                }
            }
            // 只有存储给出确定结论的 ID 才能离开待发投影；Unknown 保留记录等待重试。
            for (id, status) in &statuses {
                match status {
                    MqSendStatus::Accepted | MqSendStatus::HandedOff => {}
                    MqSendStatus::AlreadyInHistory | MqSendStatus::NotFound => {
                        let Some(index) = state
                            .records
                            .iter()
                            .position(|record| record.input_id == *id)
                        else {
                            continue;
                        };
                        let terminal = uuid::Uuid::parse_str(id)
                            .ok()
                            .and_then(|uuid| state.terminal_identities.get(&uuid))
                            .map(|identity| identity.state);
                        match terminal {
                            Some(terminal) => {
                                state.records[index].state = terminal;
                                state.records[index].handed_off = true;
                            }
                            // 同 ID 重试可能先于已提交的 Receive 回来，保留记录供发布交付。
                            None if *status == MqSendStatus::AlreadyInHistory
                                && state.unfinished_attempt_token().is_some() =>
                            {
                                state.records[index].state = UserInputState::Claimed;
                                state.records[index].handed_off = true;
                            }
                            None => {
                                state.records.remove(index);
                            }
                        }
                        state.revision += 1;
                    }
                    MqSendStatus::Unknown => unknown.push(id.clone()),
                }
            }
            state.retain_dispatching();
            if unknown.is_empty() {
                let results = crate::session::user_input_mailbox::state::results_for(
                    &state,
                    &request.input_ids,
                );
                crate::session::user_input_mailbox::state::remember_command(
                    &mut state,
                    &request.command_id,
                    fingerprint,
                    results.clone(),
                    None,
                );
                results
            } else {
                Vec::new()
            }
        };
        if !unknown.is_empty() {
            // 超时/未知不证明未发送；保留 Dispatching，由相同 ID 的显式重试求证。
            return Err(UserInputQueueError::Store(format!(
                "cannot confirm whether {} input(s) were handed off; they remain dispatching",
                unknown.len()
            )));
        }
        Ok(self.receipt(results, None).await)
    }

    pub async fn take_back(
        &self,
        request: &TakeBackUserInputRequest,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        self.withdraw(request, false).await
    }

    /// Withdraw an input even after dispatch, provided Receive has not moved it
    /// into canonical history. The store decides the race, not the observer.
    pub async fn withdraw_uncommitted(
        &self,
        request: &TakeBackUserInputRequest,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        self.withdraw(request, true).await
    }

    async fn withdraw(
        &self,
        request: &TakeBackUserInputRequest,
        include_dispatching: bool,
    ) -> Result<UserInputQueueReceipt, UserInputQueueError> {
        let fingerprint = crate::session::user_input_mailbox::state::compute_fingerprint((
            "takeback",
            request,
            include_dispatching,
        ));
        self.validate_session(&request.session_id, &request.generation)?;
        if let Some(receipt) = self.replay(&request.command_id, fingerprint).await? {
            return Ok(receipt);
        }
        self.validate_current(
            &request.session_id,
            &request.generation,
            &request.command_id,
        )?;
        crate::session::user_input_mailbox::state::validate_input_id(&request.input_id)?;
        // 先固定记录身份：等待 MQ 取消期间对账可能清掉 Queued 记录，终态仍须
        // 由这个指纹写入，否则同一 ID 会重新获得执行资格。
        let queued_fingerprint = {
            let state = self.state.lock();
            self.validate(
                &state,
                &request.session_id,
                &request.generation,
                &request.command_id,
            )?;
            state
                .records
                .iter()
                .find(|record| {
                    record.input_id == request.input_id
                        && (record.state == UserInputState::Queued
                            || include_dispatching && record.state == UserInputState::Dispatching)
                })
                .map(|record| record.fingerprint)
        };
        let Some(input_fingerprint) = queued_fingerprint else {
            let results = {
                let mut state = self.state.lock();
                let results = crate::session::user_input_mailbox::state::results_for(
                    &state,
                    std::slice::from_ref(&request.input_id),
                );
                crate::session::user_input_mailbox::state::remember_command(
                    &mut state,
                    &request.command_id,
                    fingerprint,
                    results.clone(),
                    None,
                );
                results
            };
            return Ok(self.receipt(results, None).await);
        };
        let id = MessageId::from(
            uuid::Uuid::parse_str(&request.input_id).expect("input id was validated above"),
        );
        let cancel_outcome = self
            .inbox
            .queue()
            .cancel_user_input(&id)
            .await
            .map_err(|error| UserInputQueueError::Store(error.to_string()))?;
        let (results, taken_back) = {
            let mut state = self.state.lock();
            let mut taken_back = None;
            match cancel_outcome {
                MqCancelOutcome::Cancelled(entry) => {
                    // 撤回回执必须带上原输入的选择：选择随 input_id 走。
                    // 对账可能在取消提交后、这里恢复前剪掉运行期记录，因此以
                    // 被删除的 MQ 行为准；旧行无选择时才回退记录缓存。
                    let record_selections = state
                        .records
                        .iter()
                        .find(|record| record.input_id == request.input_id)
                        .map(|record| record.plugin_selections.clone());
                    let selections = taken_back_selections(&entry, record_selections);
                    if let Some(record) = state
                        .records
                        .iter_mut()
                        .find(|record| record.input_id == request.input_id)
                    {
                        record.state = UserInputState::Withdrawn;
                        // 未交付即撤回：释放 enqueue 时预留的日志槽位。
                        record.delivery_reserved = false;
                    }
                    state.ready.retain(|id| id != &request.input_id);
                    state.revision += 1;
                    crate::session::user_input_mailbox::window::retain_terminal(
                        &mut state,
                        &request.input_id,
                        Some((input_fingerprint, UserInputState::Withdrawn)),
                    );
                    crate::session::user_input_mailbox::window::prune_terminal_records(&mut state);
                    taken_back = crate::session::user_input_mailbox::state::user_input_from_entry(
                        &entry, selections,
                    );
                }
                MqCancelOutcome::AlreadyHandedOff => {
                    // 已移交历史：不能回删冒充取消；保留运行期记录等待 Receive
                    // 的 Claimed/Delivered 收尾，结果如实反映已移交。
                    if let Some(record) = state
                        .records
                        .iter_mut()
                        .find(|record| record.input_id == request.input_id)
                    {
                        record.handed_off = true;
                        if record.state == UserInputState::Queued {
                            record.state = UserInputState::Claimed;
                            state.revision += 1;
                        }
                    }
                }
                MqCancelOutcome::NotFound => {
                    // 幂等：当前 MQ 与历史都没有这个 ID，不能伪造撤回回执。
                    state.records.retain(|record| {
                        !(record.input_id == request.input_id
                            && matches!(
                                record.state,
                                UserInputState::Queued | UserInputState::Dispatching
                            ))
                    });
                    state.revision += 1;
                }
            }
            state.retain_dispatching();
            let results = crate::session::user_input_mailbox::state::results_for(
                &state,
                std::slice::from_ref(&request.input_id),
            );
            crate::session::user_input_mailbox::state::remember_command(
                &mut state,
                &request.command_id,
                fingerprint,
                results.clone(),
                taken_back.clone(),
            );
            (results, taken_back)
        };
        Ok(self.receipt(results, taken_back).await)
    }

    /// Only Enter submissions belonging to this attempt cross this boundary.
    ///
    /// 每次边界只抽取最旧的一条：多条排队输入若同时放行，会被同一个 Receive
    /// 合并进一次模型请求。其余同批输入解除与本 attempt 的边界绑定，按 FIFO
    /// 保留到后续有推理机会的执行；这样既不影响当前请求，也不会被
    /// `pending_steer_ids` 再次拉回本次请求。
    pub(crate) async fn select_tool_boundary_inputs(&self) -> Result<(), UserInputQueueError> {
        let ids = {
            let mut state = self.state.lock();
            let ticket = state.running_ticket().cloned();
            let Some(oldest) = ticket.as_ref().and_then(|ticket| {
                state
                    .records
                    .iter()
                    .find(|record| record.awaiting_tool_boundary(Some(ticket)))
                    .map(|record| record.input_id.clone())
            }) else {
                return Ok(());
            };
            for record in &mut state.records {
                if record.input_id != oldest && record.awaiting_tool_boundary(ticket.as_ref()) {
                    record.boundary_attempt = None;
                }
            }
            super::state::promote_ids(&mut state, std::slice::from_ref(&oldest))
        };
        // 发送选择已确认，立即消费 ready；否则残留的 ready 会挡住
        // `promote_next`，让后续主动输入无法被调度。
        self.try_send_ready_ids(&ids, true).await
    }

    /// 发送一组 ready 记录；`clear_ready` 为 true 时同时消费运行期 ready 队列。
    pub(super) async fn send_ready_ids(&self, ids: Vec<String>, clear_ready: bool) {
        if let Err(error) = self.try_send_ready_ids(&ids, clear_ready).await {
            tracing::warn!(%error, "user input send selection failed; input stays pending");
        }
    }

    async fn try_send_ready_ids(
        &self,
        ids: &[String],
        clear_ready: bool,
    ) -> Result<(), UserInputQueueError> {
        let message_ids: Vec<MessageId> = ids
            .iter()
            .filter_map(|id| uuid::Uuid::parse_str(id).ok().map(MessageId::from))
            .collect();
        if message_ids.is_empty() {
            return Ok(());
        }
        let outcome = self
            .inbox
            .queue()
            .send_inputs(message_ids)
            .await
            .map_err(|error| UserInputQueueError::Store(error.to_string()))?;

        let mut state = self.state.lock();
        let mut unknown = Vec::new();
        let mut stale = Vec::new();
        let mut removed = Vec::new();
        for index in 0..state.records.len() {
            let input_id = state.records[index].input_id.clone();
            if !ids.contains(&input_id) {
                continue;
            }
            let status = uuid::Uuid::parse_str(&input_id)
                .ok()
                .and_then(|uuid| outcome.status_of(&MessageId::from(uuid)));
            match status {
                // Unknown 不是结论：不宣称已移交，留在 ready 里等下一次重试。
                Some(MqSendStatus::Unknown) | None => {
                    // 复位期间回到 Queued 的记录与确定状态同样撤回选择；
                    // Unknown 仍保留重试资格。
                    if state.records[index].state == UserInputState::Queued {
                        stale.push(input_id.clone());
                    }
                    unknown.push(input_id);
                }
                // NotFound：MQ 与历史都没有该 ID，按 dispatch 的对账口径收敛。
                Some(MqSendStatus::NotFound) => {
                    let terminal = uuid::Uuid::parse_str(&input_id)
                        .ok()
                        .and_then(|uuid| state.terminal_identities.get(&uuid))
                        .map(|identity| identity.state);
                    match terminal {
                        Some(terminal) => {
                            state.records[index].state = terminal;
                            state.records[index].handed_off = true;
                        }
                        None => removed.push(input_id),
                    }
                }
                // Stop/失败收尾已把记录放回 Queued：本次接纳不再属于当前
                // 执行，与 reset 同一临界区撤回选择。
                Some(_) if state.records[index].state == UserInputState::Queued => {
                    stale.push(input_id);
                }
                Some(_) => state.records[index].handed_off = true,
            }
        }
        if !removed.is_empty() {
            state
                .records
                .retain(|record| !removed.contains(&record.input_id));
            state.ready.retain(|id| !removed.contains(id));
            state.revision += 1;
        }
        if !stale.is_empty() {
            let stale_ids: Vec<MessageId> = stale
                .iter()
                .filter_map(|id| uuid::Uuid::parse_str(id).ok().map(MessageId::from))
                .collect();
            self.inbox.queue().withdraw_send_inputs(&stale_ids);
        }
        if clear_ready {
            state
                .ready
                .retain(|id| !ids.contains(id) || unknown.contains(id));
        }
        if !unknown.is_empty() {
            return Err(UserInputQueueError::Store(
                "could not confirm MQ send selection".into(),
            ));
        }
        Ok(())
    }

    fn validate_session(&self, session: &str, generation: &str) -> Result<(), UserInputQueueError> {
        if session != self.session_id || generation != self.generation {
            return Err(UserInputQueueError::StaleSession);
        }
        Ok(())
    }

    fn validate(
        &self,
        state: &MailboxState,
        session: &str,
        generation: &str,
        command: &str,
    ) -> Result<(), UserInputQueueError> {
        self.validate_session(session, generation)?;
        if !state.valid {
            return Err(UserInputQueueError::Closed);
        }
        if command.is_empty() {
            return Err(UserInputQueueError::InvalidIdentity);
        }
        Ok(())
    }

    fn validate_current(
        &self,
        session: &str,
        generation: &str,
        command: &str,
    ) -> Result<(), UserInputQueueError> {
        let state = self.state.lock();
        self.validate(&state, session, generation, command)
    }

    async fn replay(
        &self,
        command: &str,
        fingerprint: u64,
    ) -> Result<Option<UserInputQueueReceipt>, UserInputQueueError> {
        let replayed = {
            let state = self.state.lock();
            let Some(receipt) = state.commands.get(command) else {
                return Ok(None);
            };
            if receipt.fingerprint != fingerprint {
                return Err(UserInputQueueError::IdentityConflict);
            }
            Some((receipt.results.clone(), receipt.taken_back.clone()))
        };
        match replayed {
            Some((results, taken_back)) => Ok(Some(self.receipt(results, taken_back).await)),
            None => Ok(None),
        }
    }

    pub(super) async fn receipt(
        &self,
        results: Vec<UserInputItemResult>,
        taken_back: Option<UserInput>,
    ) -> UserInputQueueReceipt {
        let snapshot = self.snapshot().await;
        self.publish(snapshot.clone());
        UserInputQueueReceipt {
            snapshot,
            results,
            taken_back,
        }
    }
}
