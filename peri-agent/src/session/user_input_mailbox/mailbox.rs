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
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InterruptReason {
    None,
    Steer,
    Stop,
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
}

/// 运行期调度记录；正文与原稿是投影缓存，对账仍以 MQ 查询结果为准。
pub(super) struct InputRecord {
    /// 直接 ACP prompt 也会进入同一队列，来源只在本次派发有效。
    pub(super) direct_prompt: bool,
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
    pub(super) fn awaiting_tool_boundary(&self, ticket: Option<&UserInputRunTicket>) -> bool {
        self.state == UserInputState::Queued
            && ticket.is_some()
            && self.boundary_attempt.as_ref() == ticket
    }
}

pub(super) struct CommandReceipt {
    pub(super) fingerprint: u64,
    pub(super) results: Vec<UserInputItemResult>,
    pub(super) taken_back: Option<UserInput>,
}

pub(super) struct MailboxState {
    pub(super) revision: u64,
    /// 记录序号的下一个值；用于判断一条记录是否早于某次 MQ 查询。
    pub(super) next_seq: u64,
    pub(super) records: Vec<InputRecord>,
    // generation 内的终态身份不可淘汰，否则同 ID 会重新获得执行资格。
    //
    // 生命周期：只随 generation 结束（会话重载/进程重建）回收。客户端可以在
    // 同一 generation 内无限期重提任一旧 ID，因此不存在不破坏幂等的回收时点；
    // 有界 LRU 会让被淘汰的 ID 重新可执行，不能采用。
    //
    // 空间：input_id 已是规范 UUID，这里用 16B UUID 作为紧凑身份键（而不是
    // 36B 字符串 + 堆分配）。每条记录约 16B key + 8B fingerprint + 1B state，
    // 加 HashMap 开销约 40-56B；100 万条输入约 40-56 MiB。这是精确幂等的代价。
    pub(super) terminal_identities: HashMap<uuid::Uuid, TerminalIdentity>,
    pub(super) terminal_display: Vec<TerminalDisplay>,
    pub(super) ready: Vec<String>,
    pub(super) commands: HashMap<String, CommandReceipt>,
    pub(super) active: Option<ActiveRun>,
    /// 等待 MQ 提交的接纳。按请求计容量，对账按 ID 避免抢先恢复其调度策略。
    pub(super) admissions_in_flight: Vec<uuid::Uuid>,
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
                active.reason = InterruptReason::Steer;
            }
        }
    }

    /// Stop 复位后，旧 Receive 仍可能在写历史与发布交付之间。
    pub(super) fn awaiting_stopped_receive(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active.outcome.is_none()
                && active
                    .cancel
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled)
        })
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
    /// 在选择生效后立即裁决。移交确认可以晚于旧模型请求结束。
    pub(super) fn interrupt_uncovered_request(
        &self,
        selection: &peri_acp_types::session::MqSendOutcome,
    ) {
        use peri_acp_types::session::MqSendStatus;

        let mut state = self.state.lock();
        if state.model_request_in_flight
            && selection.items.iter().any(|item| {
                item.status == MqSendStatus::Accepted
                    && state.records.iter().any(|record| {
                        record.state == UserInputState::Dispatching
                            && !record.direct_prompt
                            && super::state::matches_id(record, &[item.id])
                    })
            })
        {
            state.interrupt_for_steer(true);
        }
    }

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
                terminal_display: Vec::new(),
                ready: Vec::new(),
                commands: HashMap::new(),
                active: None,
                admissions_in_flight: Vec::new(),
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

    /// 该命令是否已有可回放的受理回执。
    ///
    /// 关闭闸门据此让已受理请求的重试继续命中既有回执，
    /// 避免把可能已入队的输入改判为确定拒绝。
    #[must_use]
    pub fn has_command_receipt(&self, command_id: &str) -> bool {
        self.state.lock().commands.contains_key(command_id)
    }

    pub(crate) fn has_handed_off_inputs(&self) -> bool {
        self.state
            .lock()
            .records
            .iter()
            .any(|record| record.state == UserInputState::Dispatching && record.handed_off)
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
        if !state.records.iter().any(|record| {
            record.state == UserInputState::Dispatching || record.awaiting_tool_boundary(ticket)
        }) {
            return Vec::new();
        }
        let selected = self.inbox.queue().selected_input_ids();
        state
            .records
            .iter()
            .filter_map(|record| {
                let id = MessageId::from(uuid::Uuid::parse_str(&record.input_id).ok()?);
                let pending = record.awaiting_tool_boundary(ticket)
                    || (record.state == UserInputState::Dispatching && selected.contains(&id));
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
                record.state == UserInputState::Dispatching
                    && !record.direct_prompt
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

    pub fn stop_sync(&self) {
        futures::executor::block_on(self.stop());
    }

    pub fn stop_attempt_sync(&self, request_id: &str, generation: &str) -> bool {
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
