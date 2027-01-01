//! Implementation leaf for `crate::session::user_input_mailbox`.

use peri_acp_types::messages::MessageId;
pub(super) use std::collections::HashMap;
pub(super) use std::collections::HashSet;
pub(super) use std::collections::VecDeque;
pub(super) use std::fmt::{self, Debug, Formatter};
pub(super) use std::sync::Arc;

pub(super) use super::window::{PendingDeliveryNotification, TerminalDisplay, TerminalIdentity};

pub(super) use parking_lot::Mutex;
pub(super) use peri_acp_types::event_v2::StateEvent;
pub(super) use peri_acp_types::identity::AgentId;

pub(super) use peri_acp_types::messages::MessageContent;

pub(super) use peri_acp_types::session::PluginSelection;
pub(super) use peri_acp_types::session::SessionInbox;

pub(super) use peri_acp_types::session::UserInput;
pub(super) use peri_acp_types::session::UserInputItemResult;
pub(super) use peri_acp_types::session::UserInputQueueTerminalItem;
pub(super) use peri_acp_types::session::UserInputState;

pub(super) use tokio_util::sync::CancellationToken;

/// 预留的单次执行身份；失效 ticket 不能启动或结算后来的一次执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInputRunTicket {
    pub id: String,
    pub(super) direct_prompt: bool,
}

impl UserInputRunTicket {
    /// 只影响宿主的运行信号；直接 ACP prompt 仍走队列的准入和取消路径。
    pub fn is_direct_prompt(&self) -> bool {
        self.direct_prompt
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserInputAttemptOutcome {
    Completed,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum UserInputQueueError {
    #[error("User input queue belongs to a different session generation")]
    StaleSession,
    #[error("User input queue is closed; reload the session")]
    Closed,
    #[error("Input and command identities must be valid and non-empty")]
    InvalidIdentity,
    #[error("Input content must not be empty")]
    EmptyContent,
    #[error("User input queue is full")]
    Capacity,
    #[error("Identity was already used for a different operation")]
    IdentityConflict,
    #[error("Thread MQ storage failed: {0}")]
    Store(String),
    #[error("Thread MQ mutation could not be confirmed: {0}")]
    Unconfirmed(String),
}

impl UserInputQueueError {
    pub(super) fn mutation(error: anyhow::Error) -> Self {
        use peri_acp_types::session_resources::{MutationOutcome, SessionResourceError};

        // 调用方只有在确定未写入时才能按拒绝恢复原稿。任务中断也可能丢失提交回执。
        if error.is::<peri_acp_types::session::QueueClosed>()
            || error
                .downcast_ref::<SessionResourceError>()
                .is_some_and(|cause| cause.effect() == MutationOutcome::NotApplied)
        {
            Self::Store(error.to_string())
        } else {
            Self::Unconfirmed(error.to_string())
        }
    }

    /// 入队写入失败：存储层的身份冲突是确定未受理的同一输入冲突。
    pub(super) fn enqueue(error: anyhow::Error) -> Self {
        use peri_acp_types::session_resources::{SessionResourceError, SessionResourceErrorKind};

        if error
            .downcast_ref::<SessionResourceError>()
            .is_some_and(|cause| matches!(cause.kind(), SessionResourceErrorKind::Conflict { .. }))
        {
            return Self::IdentityConflict;
        }
        Self::mutation(error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InterruptReason {
    None,
    Steer,
    Stop,
    /// 旧执行已 Stop，随后又接受了新的发送选择。
    ResumedAfterStop,
}

impl InterruptReason {
    pub(super) fn was_stopped(self) -> bool {
        matches!(self, Self::Stop | Self::ResumedAfterStop)
    }
}

pub(super) struct ActiveRun {
    pub(super) ticket: UserInputRunTicket,
    pub(super) cancel: Option<CancellationToken>,
    pub(super) reason: InterruptReason,
    pub(super) outcome: Option<UserInputAttemptOutcome>,
    pub(super) managed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InputAdmission {
    Prompt,
    /// 可搭乘已有推理机会，不能自行激活。
    Steer,
    /// 仅有待发事实，须等用户重新选择。
    Draft,
    /// 无编辑器原稿的直传指令。只有宿主确认本轮接管冷子任务后才可随该轮交付。
    Direct,
    /// 对账先见到本代次的在途入队。原命令确认前不能随独立任务执行。
    Unconfirmed,
    /// 已收回发送许可。只有原 Prompt 可以在用户显式“继续”时恢复。
    Revoked {
        resume_prompt: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InputDispatch {
    Automatic,
    Explicit,
    DirectPrompt,
}

/// 运行期调度记录；正文与原稿是投影缓存，对账仍以 MQ 查询结果为准。
pub(super) struct InputRecord {
    /// 本次选择可能与最初的准入不同，例如手动重发被 Stop 的 Prompt。
    pub(super) dispatch: InputDispatch,
    pub(super) admission: InputAdmission,
    /// Eligibility is bound at admission. A racing enqueue cannot jump attempts.
    pub(super) boundary_attempt: Option<UserInputRunTicket>,
    pub(super) input_id: String,
    /// 最近一次准入或发送选择的序号。旧查询与 Stop 不能撤回后来的选择。
    pub(super) seq: u64,
    pub(super) fingerprint: u64,
    pub(super) content: MessageContent,
    pub(super) original_draft: String,
    /// 与该 input_id 绑定的插件选择；快照与撤回回执都从这里投影。
    pub(super) plugin_selections: Vec<PluginSelection>,
    pub(super) state: UserInputState,
    pub(super) handed_off: bool,
    /// 交付日志槽位在 enqueue 时预留；交付时转为日志条目，撤回时释放。
    /// 这样 `mark_delivered` 永远不会在消息已写入 transcript 后才因容量失败。
    pub(super) delivery_reserved: bool,
}

impl InputRecord {
    pub(super) fn live_dispatch(&self) -> bool {
        self.state == UserInputState::Dispatching
            && !matches!(self.admission, InputAdmission::Revoked { .. })
    }

    /// Whether this record would be promoted or dispatched into a run and
    /// therefore should block a new tool-boundary Enter from auto-starting.
    pub(super) fn competes_for_execution(&self) -> bool {
        match self.state {
            UserInputState::Queued => matches!(
                self.admission,
                InputAdmission::Prompt | InputAdmission::Unconfirmed
            ),
            UserInputState::Dispatching => self.live_dispatch(),
            _ => false,
        }
    }

    pub(super) fn confirm_pending(&mut self) -> bool {
        if self.state != UserInputState::Dispatching
            || !matches!(self.admission, InputAdmission::Revoked { .. })
        {
            return false;
        }
        self.state = UserInputState::Queued;
        true
    }

    pub(super) fn reselect(&mut self) {
        if let InputAdmission::Revoked { resume_prompt } = self.admission {
            self.admission = if resume_prompt {
                InputAdmission::Prompt
            } else {
                InputAdmission::Draft
            };
        }
    }

    pub(super) fn awaiting_tool_boundary(&self, ticket: Option<&UserInputRunTicket>) -> bool {
        self.state == UserInputState::Queued
            && ticket.is_some()
            && self.boundary_attempt.as_ref() == ticket
    }
}

pub(super) enum PendingCommand {
    Enqueue {
        input_fingerprint: u64,
        admission: InputAdmission,
        boundary_attempt: Option<UserInputRunTicket>,
        selection_epoch: u64,
        stop_epoch: u64,
    },
    Withdraw,
    Dispatch(u64),
}

pub(super) struct CommandReceipt {
    pub(super) pending: Option<PendingCommand>,
    pub(super) fingerprint: u64,
    pub(super) results: Vec<UserInputItemResult>,
    pub(super) taken_back: Option<UserInput>,
}

pub(super) struct PendingWithdrawal {
    command_id: String,
    fingerprint: u64,
    pub(super) draft: UserInput,
}

#[derive(PartialEq, Eq, Hash)]
pub(super) enum OperationKey {
    Command(String),
    Withdrawal(uuid::Uuid),
}

pub(super) struct MailboxState {
    pub(super) revision: u64,
    /// 记录序号的下一个值；用于判断一条记录是否早于某次 MQ 查询。
    pub(super) next_seq: u64,
    pub(super) records: Vec<InputRecord>,
    // 终态身份有界窗口：淘汰最旧且不再被记录引用的身份，旧 ID 重投仍由存储/历史
    // 的同 ID 内容规则兜底。生命周期随 generation 结束，另有容量上限防止长会话无界增长。
    //
    // 空间：input_id 已是规范 UUID，这里用 16B UUID 作为紧凑身份键（而不是
    // 36B 字符串 + 堆分配）。每条记录约 16B key + 8B fingerprint + 1B state，
    // 加 HashMap 开销约 40-56B。
    pub(super) terminal_identities: HashMap<uuid::Uuid, TerminalIdentity>,
    pub(super) terminal_identity_order: VecDeque<uuid::Uuid>,
    pub(super) terminal_display: Vec<TerminalDisplay>,
    pub(super) ready: Vec<String>,
    pub(super) commands: HashMap<String, CommandReceipt>,
    pub(super) command_order: VecDeque<String>,
    pub(super) taken_back_order: VecDeque<String>,
    pub(super) withdrawals: HashMap<uuid::Uuid, PendingWithdrawal>,
    command_locks: HashMap<OperationKey, std::sync::Weak<futures::lock::Mutex<()>>>,
    pub(super) active: Option<ActiveRun>,
    /// 等待 MQ 提交的接纳。按请求计容量，对账按 ID 避免抢先恢复其调度策略。
    pub(super) admissions_in_flight: Vec<uuid::Uuid>,
    /// 立即发送也要隔离尚未回执的旧 Steer，不能只清理 records 中已可见的输入。
    pub(super) selection_epoch: u64,
    /// 已发生的 Stop 会撤销尚在等 MQ 回执的 Prompt，即使之后已有新的发送。
    pub(super) stop_epoch: u64,
    pub(super) paused: bool,
    /// 实际 LLM 调用/流式窗口；只有此窗口内的立即发送才中断当前执行。
    ///
    /// 请求准备与响应后处理不属于该窗口：立即发送此时只放行 MQ，由下一次
    /// Receive 在同一 attempt 内摄取。
    pub(super) model_request_in_flight: bool,
    pub(super) valid: bool,
    pub(super) delivered_notifications: HashSet<String>,
    pub(super) delivery_journal: VecDeque<PendingDeliveryNotification>,
}

/// 由宿主持有跨 turn 实例，Agent 独占队列状态、取消原因和执行准入判定。
pub struct UserInputMailbox {
    pub(super) session_id: String,
    pub(super) generation: String,
    pub(super) inbox: Arc<SessionInbox>,
    pub(super) state: Mutex<MailboxState>,
    /// stdio Prompt 从加入 ready 到 MQ 发布选择期间，旧 attempt 不能提前结算它。
    /// 只保护选择发布，不覆盖移交确认；Stop 无须等待此锁。
    pub(super) direct_selection: tokio::sync::Mutex<()>,
    pub(super) emit: Arc<dyn Fn(StateEvent) + Send + Sync>,
    pub(super) control_agent: AgentId,
}

/// 组装快照所需的运行期切片；与 items 在同一把锁内取得。
pub(super) struct SnapshotSeed {
    pub(super) revision: u64,
    pub(super) active_request_id: Option<String>,
    pub(super) terminal_items: Vec<UserInputQueueTerminalItem>,
}

impl MailboxState {
    /// 入队重试可能跨过执行边界或 Stop。发送资格只取首次接纳时的事实。
    pub(super) fn begin_enqueue(
        &mut self,
        command: &str,
        fingerprint: u64,
        input_fingerprint: u64,
        tool_boundary: bool,
    ) {
        if self.commands.contains_key(command) {
            return;
        }
        let competing = self
            .records
            .iter()
            .filter(|record| record.competes_for_execution())
            .count()
            + self.admissions_in_flight.len();
        let admission = if tool_boundary && self.active.is_some() {
            InputAdmission::Steer
        } else if tool_boundary && competing != 0 {
            InputAdmission::Draft
        } else {
            InputAdmission::Prompt
        };
        self.begin_command(
            command,
            fingerprint,
            PendingCommand::Enqueue {
                input_fingerprint,
                admission,
                boundary_attempt: self.running_ticket().filter(|_| tool_boundary).cloned(),
                selection_epoch: self.selection_epoch,
                stop_epoch: self.stop_epoch,
            },
        );
    }

    pub(super) fn unconfirmed_input(&self, fingerprint: u64) -> bool {
        self.commands.values().any(|receipt| {
            matches!(receipt.pending.as_ref(), Some(PendingCommand::Enqueue {
                input_fingerprint, ..
            }) if *input_fingerprint == fingerprint)
        })
    }

    /// 正常写入和快照先到时的重试共用同一确认路径。只处理原命令的未确认行，
    /// 不修改其他命令已选中、已撤销或冷恢复的输入。
    pub(super) fn confirm_enqueue(&mut self, command: &str, index: usize) {
        let Some(PendingCommand::Enqueue {
            input_fingerprint,
            admission,
            boundary_attempt,
            selection_epoch,
            stop_epoch,
        }) = self
            .commands
            .get(command)
            .and_then(|cmd| cmd.pending.as_ref())
        else {
            return;
        };
        let record = &mut self.records[index];
        if record.admission != InputAdmission::Unconfirmed
            || record.state != UserInputState::Queued
            || record.fingerprint != *input_fingerprint
        {
            return;
        }
        if *stop_epoch != self.stop_epoch && *admission == InputAdmission::Prompt {
            record.admission = InputAdmission::Revoked {
                resume_prompt: true,
            };
            return;
        }
        record.admission = *admission;
        if *selection_epoch == self.selection_epoch {
            record.boundary_attempt.clone_from(boundary_attempt);
        }
        if *admission == InputAdmission::Prompt && (self.active.is_none() || self.paused) {
            self.paused = false;
            super::state::promote_next(self, false);
        }
    }

    /// 同一输入最多冻结一份原稿。重查时即使对账已移除记录，仍以首次命令为准。
    pub(super) fn begin_withdrawal(
        &mut self,
        request: &peri_acp_types::session::TakeBackUserInputRequest,
        fingerprint: u64,
        include_dispatching: bool,
        uuid: uuid::Uuid,
    ) -> Option<(u64, bool)> {
        if self.terminal_identities.contains_key(&uuid) {
            self.withdrawals.remove(&uuid);
            return None;
        }
        let record = self
            .records
            .iter()
            .find(|record| record.input_id == request.input_id);
        let retry = self
            .withdrawals
            .get(&uuid)
            .is_some_and(|w| w.command_id == request.command_id);
        if let Some(record) = record {
            // 只在首次准入时要求 Queued。之后的发送选择并不证明 Receive 已移交，
            // 原命令仍须由 MQ 和历史裁决，否则查询失败的 Dispatching 会丢掉原稿。
            if !(record.state == UserInputState::Queued
                || (include_dispatching || retry) && record.state == UserInputState::Dispatching)
            {
                if retry {
                    self.withdrawals.remove(&uuid);
                }
                return None;
            }
            self.withdrawals
                .entry(uuid)
                .or_insert_with(|| PendingWithdrawal {
                    command_id: request.command_id.clone(),
                    fingerprint: record.fingerprint,
                    draft: UserInput {
                        input_id: record.input_id.clone(),
                        content: record.content.clone(),
                        original_draft: record.original_draft.clone(),
                        plugin_selections: record.plugin_selections.clone(),
                    },
                });
        } else if !retry {
            return None;
        }
        let input_fingerprint = self.withdrawals.get(&uuid)?.fingerprint;
        self.begin_command(&request.command_id, fingerprint, PendingCommand::Withdraw);
        Some((input_fingerprint, retry))
    }

    pub(super) fn clear_withdrawal(&mut self, uuid: uuid::Uuid, command_id: &str) {
        if self
            .withdrawals
            .get(&uuid)
            .is_some_and(|w| w.command_id == command_id)
        {
            self.withdrawals.remove(&uuid);
        }
    }

    /// MQ 写入可在调用方取消后完成。发起前固定命令身份，迟到重试只能使用原请求。
    pub(super) fn begin_command(
        &mut self,
        command: &str,
        fingerprint: u64,
        pending: PendingCommand,
    ) {
        let is_new = self
            .commands
            .insert(
                command.to_owned(),
                CommandReceipt {
                    pending: Some(pending),
                    fingerprint,
                    results: Vec::new(),
                    taken_back: None,
                },
            )
            .is_none();
        if is_new {
            self.command_order.push_back(command.to_owned());
        }
        crate::session::user_input_mailbox::state::prune_commands(self);
    }

    pub(super) fn interrupt_for_steer(&mut self, force: bool) {
        if self.paused {
            return;
        }
        if let Some(active) = self.active.as_mut() {
            if force && self.model_request_in_flight {
                // 与模型窗口同锁裁决。Act 接手后不能再由 Steer 取消。
                active.reason = InterruptReason::Steer;
                if let Some(cancel) = &active.cancel {
                    cancel.cancel();
                }
            } else if active.reason == InterruptReason::Stop {
                // Stop 后重新发送是明确继续，不重复取消已结束的请求。
                active.reason = InterruptReason::ResumedAfterStop;
            }
        }
    }

    /// 已绑定且尚未结算的执行仍可发布 Receive 交付，即使 Stop 已取消它。
    pub(super) fn unfinished_attempt_token(&self) -> Option<&CancellationToken> {
        self.active
            .as_ref()
            .filter(|active| active.outcome.is_none())
            .and_then(|active| active.cancel.as_ref())
    }

    pub(super) fn running_ticket(&self) -> Option<&UserInputRunTicket> {
        self.active
            .as_ref()
            .filter(|active| {
                self.valid
                    // Stop 暂停旧待办的自动派发，不限制新 Task 唤醒后的执行。
                    && (!self.paused || !active.managed)
                    && active.outcome.is_none()
                    && active.reason == InterruptReason::None
                    && active
                        .cancel
                        .as_ref()
                        .is_some_and(|token| !token.is_cancelled())
            })
            .map(|active| &active.ticket)
    }
}

impl UserInputMailbox {
    #[must_use]
    pub fn new(
        session_id: String,
        inbox: Arc<SessionInbox>,
        emit: Arc<dyn Fn(StateEvent) + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            session_id,
            generation: uuid::Uuid::now_v7().to_string(),
            inbox,
            direct_selection: tokio::sync::Mutex::new(()),
            state: Mutex::new(MailboxState {
                revision: 0,
                next_seq: 0,
                records: Vec::new(),
                terminal_identities: HashMap::new(),
                terminal_identity_order: VecDeque::new(),
                terminal_display: Vec::new(),
                ready: Vec::new(),
                commands: HashMap::new(),
                command_order: VecDeque::new(),
                taken_back_order: VecDeque::new(),
                withdrawals: HashMap::new(),
                command_locks: HashMap::new(),
                active: None,
                admissions_in_flight: Vec::new(),
                selection_epoch: 0,
                stop_epoch: 0,
                paused: false,
                model_request_in_flight: false,
                valid: true,
                delivered_notifications: HashSet::new(),
                delivery_journal: VecDeque::new(),
            }),
            emit,
            control_agent: AgentId::new(),
        })
    }

    #[must_use]
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// 同命令先核对首份回执。取回再按输入串行化，避免将另一命令刚提交的删除当作自己的回执。
    pub(super) async fn lock_command(&self, command: &str) -> futures::lock::OwnedMutexGuard<()> {
        self.lock_operation(OperationKey::Command(command.to_owned()))
            .await
    }

    pub(super) async fn lock_operation(
        &self,
        key: OperationKey,
    ) -> futures::lock::OwnedMutexGuard<()> {
        let lock = {
            let mut state = self.state.lock();
            state
                .command_locks
                .retain(|_, lock| lock.strong_count() != 0);
            let entry = state.command_locks.entry(key).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(futures::lock::Mutex::new(()));
                *entry = Arc::downgrade(&lock);
                lock
            })
        };
        lock.lock_owned().await
    }

    /// 该命令是否已有可回放的受理回执。
    ///
    /// 关闭闸门据此让已受理请求的重试继续命中既有回执，
    /// 避免把可能已入队的输入改判为确定拒绝。
    #[must_use]
    pub fn has_command_receipt(&self, command_id: &str) -> bool {
        self.state
            .lock()
            .commands
            .get(command_id)
            .is_some_and(|receipt| receipt.pending.is_none())
    }

    pub(crate) fn has_handed_off_inputs(&self) -> bool {
        self.state
            .lock()
            .records
            .iter()
            .any(|record| record.live_dispatch() && record.handed_off)
    }

    pub(crate) fn is_managed_attempt(&self) -> bool {
        self.state
            .lock()
            .active
            .as_ref()
            .is_some_and(|active| active.managed)
    }

    /// 同锁裁决：已接纳且尚未摄取的 steer 回 Receive；否则开启模型调用窗口。
    /// MQ 选择在 dispatch 的有界移交确认之前就已生效。不能只检查 handed_off。
    pub(crate) fn admit_model_request(
        self: &Arc<Self>,
        check_pending: bool,
        missing: &[MessageId],
    ) -> Result<ModelRequestGuard, Vec<MessageId>> {
        let mut state = self.state.lock();
        if check_pending {
            let pending = self.selected_steer_ids(&state, missing);
            if !pending.is_empty() {
                return Err(pending);
            }
        }
        debug_assert!(
            !state.model_request_in_flight,
            "model request guard must not nest"
        );
        state.model_request_in_flight = true;
        Ok(ModelRequestGuard {
            mailbox: Arc::clone(self),
            ticket: state.active.as_ref().map(|active| active.ticket.clone()),
        })
    }

    pub(crate) fn pending_steer_ids(&self, missing: &[MessageId]) -> Vec<MessageId> {
        self.selected_steer_ids(&self.state.lock(), missing)
    }

    fn selected_steer_ids(&self, state: &MailboxState, missing: &[MessageId]) -> Vec<MessageId> {
        let ticket = state.running_ticket();
        if !state
            .records
            .iter()
            .any(|record| record.live_dispatch() || record.awaiting_tool_boundary(ticket))
        {
            return Vec::new();
        }
        let selected = self.inbox.queue().selected_input_ids();
        state
            .records
            .iter()
            .filter_map(|record| {
                let id = MessageId::from(uuid::Uuid::parse_str(&record.input_id).ok()?);
                let pending = record.awaiting_tool_boundary(ticket)
                    || (record.live_dispatch() && selected.contains(&id));
                (pending && !missing.contains(&id)).then_some(id)
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn begin_model_request(self: &Arc<Self>) -> ModelRequestGuard {
        self.admit_model_request(false, &[])
            .expect("unconditional model admission")
    }

    /// 仅测试：观察实际 LLM 调用窗口是否开启。
    #[cfg(test)]
    pub(crate) fn is_model_request_in_flight(&self) -> bool {
        self.state.lock().model_request_in_flight
    }
}

/// 实际模型请求的在途 guard；生命周期覆盖一次 `run_reason` 的 select。
#[must_use = "dropping the guard immediately would re-enable soft steer delivery"]
pub(crate) struct ModelRequestGuard {
    mailbox: Arc<UserInputMailbox>,
    ticket: Option<UserInputRunTicket>,
}

impl Drop for ModelRequestGuard {
    fn drop(&mut self) {
        let mut state = self.mailbox.state.lock();
        if !state.model_request_in_flight
            || state.active.as_ref().map(|active| &active.ticket) != self.ticket.as_ref()
        {
            return;
        }
        // MQ 已放行 Force Steer 时，dispatch 可能还在等移交回执。不能把旧决定交给 Act。
        let selected = self.mailbox.inbox.queue().selected_input_ids();
        if !selected.is_empty()
            && state.records.iter().any(|record| {
                record.live_dispatch()
                    && record.dispatch != InputDispatch::DirectPrompt
                    && !record.handed_off
                    && super::state::matches_id(record, &selected)
            })
        {
            state.interrupt_for_steer(true);
        }
        state.model_request_in_flight = false;
    }
}

#[cfg(test)]
impl UserInputMailbox {
    // 旧单元测试以同步断言描述队列；这里 block_on 同一 async 实现，不复制事实源。
    pub fn enqueue_sync(
        &self,
        request: &peri_acp_types::session::EnqueueUserInputRequest,
    ) -> Result<peri_acp_types::session::UserInputQueueReceipt, UserInputQueueError> {
        futures::executor::block_on(self.enqueue(request))
    }

    pub fn dispatch_sync(
        &self,
        request: &peri_acp_types::session::DispatchUserInputsRequest,
    ) -> Result<peri_acp_types::session::UserInputQueueReceipt, UserInputQueueError> {
        futures::executor::block_on(self.dispatch(request))
    }

    pub fn take_back_sync(
        &self,
        request: &peri_acp_types::session::TakeBackUserInputRequest,
    ) -> Result<peri_acp_types::session::UserInputQueueReceipt, UserInputQueueError> {
        futures::executor::block_on(self.take_back(request))
    }

    #[must_use]
    pub fn snapshot_sync(&self) -> peri_acp_types::session::UserInputQueueSnapshot {
        futures::executor::block_on(self.snapshot())
    }

    pub fn hydrate_sync(&self) -> Result<(), UserInputQueueError> {
        futures::executor::block_on(self.hydrate())
    }

    pub fn attach_attempt_sync(
        &self,
        ticket: &UserInputRunTicket,
        cancel: CancellationToken,
    ) -> bool {
        futures::executor::block_on(self.attach_attempt(ticket, cancel))
    }

    pub fn attach_external_attempt_sync(
        &self,
        cancel: CancellationToken,
        resume_pending: bool,
    ) -> Option<UserInputRunTicket> {
        futures::executor::block_on(self.attach_external_attempt(cancel, resume_pending))
    }

    pub fn finish_attempt_sync(
        &self,
        ticket: &UserInputRunTicket,
        fallback: UserInputAttemptOutcome,
    ) {
        futures::executor::block_on(self.finish_attempt(ticket, fallback));
    }

    pub fn stop_sync(self: &Arc<Self>) {
        futures::executor::block_on(self.stop());
    }

    pub fn stop_attempt_sync(self: &Arc<Self>, request_id: &str, generation: &str) -> bool {
        futures::executor::block_on(self.stop_attempt(request_id, generation))
    }

    #[cfg(test)]
    pub fn enter_idle_sync(&self) {
        futures::executor::block_on(self.enter_idle());
    }

    pub fn mark_claimed_sync(&self, ids: &[peri_acp_types::messages::MessageId]) {
        futures::executor::block_on(self.mark_claimed(ids));
    }

    pub fn mark_delivered_sync(&self, ids: &[peri_acp_types::messages::MessageId]) -> Vec<String> {
        let inputs: Vec<_> = ids
            .iter()
            .map(|id| (*id, MessageContent::text("")))
            .collect();
        futures::executor::block_on(self.mark_delivered(&inputs))
    }
}

impl Debug for UserInputMailbox {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserInputMailbox")
            .field("session_id", &self.session_id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}
