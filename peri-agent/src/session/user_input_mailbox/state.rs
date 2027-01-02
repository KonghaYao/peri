//! 运行期记录、命令回执与派生辅助。
//!
//! 记录不复制 MQ 的权威状态，只为纯内存投影缓存正文与原稿；显式
//! `refresh_from_store` 用查询结果补齐或清理这些记录。

use std::hash::{Hash, Hasher};

use peri_acp_types::messages::BaseMessage;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::messages::MessageId;
use peri_acp_types::session::MqEnqueueDisposition;
use peri_acp_types::session::MqEntry;
use peri_acp_types::session::PluginSelection;
use peri_acp_types::session::UserInput;
use peri_acp_types::session::UserInputItemResult;
use peri_acp_types::session::UserInputState;
use peri_acp_types::store::PersistedPayload;

use crate::session::user_input_mailbox::mailbox::{InputAdmission, InputDispatch};
use crate::session::user_input_mailbox::CommandReceipt;
use crate::session::user_input_mailbox::InputRecord;
use crate::session::user_input_mailbox::MailboxState;
use crate::session::user_input_mailbox::UserInputQueueError;
use crate::session::user_input_mailbox::UserInputRunTicket;

impl MailboxState {
    pub(super) fn next_record_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    pub(super) fn retain_dispatching(&mut self) {
        self.ready.retain(|id| {
            self.records
                .iter()
                .any(|record| record.live_dispatch() && record.input_id == *id)
        });
    }
}

impl InputRecord {
    pub(super) fn new(
        input_id: String,
        fingerprint: u64,
        seq: u64,
        content: MessageContent,
        original_draft: String,
        plugin_selections: Vec<PluginSelection>,
    ) -> Self {
        Self {
            input_id,
            dispatch: InputDispatch::Automatic,
            // 仅靠 MQ 行恢复不出旧进程的执行授权。新接纳另行指定资格。
            admission: InputAdmission::Draft,
            boundary_attempt: None,
            fingerprint,
            seq,
            content,
            original_draft,
            plugin_selections,
            state: UserInputState::Queued,
            handed_off: false,
            delivery_reserved: true,
        }
    }
}

pub(super) fn new_ticket() -> UserInputRunTicket {
    UserInputRunTicket {
        id: uuid::Uuid::now_v7().to_string(),
        direct_prompt: false,
    }
}

pub(super) fn validate_input_id(id: &str) -> Result<(), UserInputQueueError> {
    let parsed = uuid::Uuid::parse_str(id).map_err(|_| UserInputQueueError::InvalidIdentity)?;
    if parsed.to_string() != id {
        return Err(UserInputQueueError::InvalidIdentity);
    }
    Ok(())
}

pub(super) fn remember_command(
    state: &mut MailboxState,
    command: &str,
    fingerprint: u64,
    results: Vec<UserInputItemResult>,
    taken_back: Option<UserInput>,
) {
    let is_new = !state.commands.contains_key(command);
    state.commands.insert(
        command.to_owned(),
        CommandReceipt {
            fingerprint,
            pending: None,
            results,
            taken_back,
        },
    );
    if is_new {
        state.command_order.push_back(command.to_owned());
    }
    prune_commands(state);
    if state
        .commands
        .get(command)
        .is_some_and(|receipt| receipt.taken_back.is_some())
    {
        state.taken_back_order.retain(|key| key != command);
        state.taken_back_order.push_back(command.to_owned());
        while state.taken_back_order.len()
            > crate::session::user_input_mailbox::window::TAKEN_BACK_DRAFT_CAPACITY
        {
            let Some(oldest) = state.taken_back_order.pop_front() else {
                break;
            };
            if let Some(receipt) = state.commands.get_mut(&oldest) {
                receipt.taken_back = None;
            }
        }
    }
}

/// 有界回收命令回执：优先淘汰已完成项；全部进行中时也淘汰最旧一条以保持有界。
pub(super) fn prune_commands(state: &mut MailboxState) {
    let mut rotated = 0usize;
    while state.commands.len()
        > crate::session::user_input_mailbox::window::COMMAND_RECEIPT_CAPACITY
    {
        let Some(oldest) = state.command_order.pop_front() else {
            break;
        };
        match state.commands.get(&oldest) {
            Some(receipt) if receipt.pending.is_some() => {
                state.command_order.push_back(oldest);
                rotated += 1;
                if rotated >= state.command_order.len() {
                    if let Some(evicted) = state.command_order.pop_front() {
                        state.commands.remove(&evicted);
                        state.taken_back_order.retain(|key| key != &evicted);
                    }
                    rotated = 0;
                }
            }
            Some(_) => {
                state.commands.remove(&oldest);
                state.taken_back_order.retain(|key| key != &oldest);
                rotated = 0;
            }
            None => rotated = 0,
        }
    }
}

pub(super) fn results_for(state: &MailboxState, ids: &[String]) -> Vec<UserInputItemResult> {
    ids.iter()
        .map(|id| UserInputItemResult {
            input_id: id.clone(),
            state: state
                .records
                .iter()
                .find(|record| record.input_id == *id)
                .map(|record| record.state)
                .or_else(|| {
                    uuid::Uuid::parse_str(id)
                        .ok()
                        .and_then(|input_uuid| state.terminal_identities.get(&input_uuid))
                        .map(|identity| identity.state)
                })
                .unwrap_or(UserInputState::Unknown),
        })
        .collect()
}

/// 已移交历史的入队事实：该 ID 没有待发记录，也没有后续投递事件。
///
/// 只把本次请求的 `Unknown` 收敛为 `Delivered`；既有记录/终态身份如实保留。
/// 调用方（如 ACP v2 适配器）据此立即应答，而不是等待永远不会到来的交付事件。
pub(super) fn handed_off_results(
    disposition: MqEnqueueDisposition,
    mut results: Vec<UserInputItemResult>,
    input_id: &str,
) -> Vec<UserInputItemResult> {
    if disposition == MqEnqueueDisposition::AlreadyHandedOff {
        for result in &mut results {
            if result.input_id == input_id && result.state == UserInputState::Unknown {
                result.state = UserInputState::Delivered;
            }
        }
    }
    results
}

pub(super) fn is_pending(state: UserInputState) -> bool {
    matches!(
        state,
        UserInputState::Queued | UserInputState::Dispatching | UserInputState::Claimed
    )
}

pub(super) fn matches_id(record: &InputRecord, ids: &[MessageId]) -> bool {
    uuid::Uuid::parse_str(&record.input_id)
        .ok()
        .is_some_and(|id| ids.contains(&MessageId::from(id)))
}

pub(super) fn ready_ids(state: &MailboxState) -> Vec<String> {
    state.ready.clone()
}

pub(super) fn promote_next(state: &mut MailboxState, resume_pending: bool) -> bool {
    if !state.ready.is_empty()
        || state
            .records
            .iter()
            .any(|record| record.live_dispatch() || record.state == UserInputState::Claimed)
    {
        return false;
    }
    let next = state
        .records
        .iter()
        .find(|record| {
            record.state == UserInputState::Queued
                && (record.admission == InputAdmission::Prompt
                    || (resume_pending
                        && matches!(
                            record.admission,
                            InputAdmission::Revoked {
                                resume_prompt: true
                            }
                        )))
        })
        .map(|record| record.input_id.clone());
    next.is_some_and(|id| !promote_ids(state, &[id]).is_empty())
}

pub(super) fn promote_ids(state: &mut MailboxState, ids: &[String]) -> Vec<String> {
    select_dispatch(state, ids, InputDispatch::Automatic).0
}

pub(super) fn select_dispatch(
    state: &mut MailboxState,
    ids: &[String],
    mode: InputDispatch,
) -> (Vec<String>, u64) {
    let seq = state.next_record_seq();
    let mut promoted = Vec::new();
    let mut changed = false;
    // 单次 ALL 按服务端原顺序，后续命令追加到 ready。自动调度不能重选在途项。
    for record in &mut state.records {
        if !ids.contains(&record.input_id) {
            continue;
        }
        match record.state {
            UserInputState::Queued => {
                record.state = UserInputState::Dispatching;
                record.handed_off = false;
                changed = true;
            }
            UserInputState::Dispatching if mode != InputDispatch::Automatic => {}
            _ => continue,
        }
        record.reselect();
        record.seq = seq;
        record.dispatch = mode;
        if !state.ready.contains(&record.input_id) {
            state.ready.push(record.input_id.clone());
        }
        promoted.push(record.input_id.clone());
    }
    if changed {
        state.revision += 1;
    }
    if !promoted.is_empty() && mode != InputDispatch::Automatic {
        state.paused = false;
        if mode == InputDispatch::Explicit {
            // 单发和全发都只选择点击时的 ID，未选中的旧 Steer 不随本次发送。
            state.selection_epoch += 1;
            for record in &mut state.records {
                if record.state == UserInputState::Queued {
                    record.boundary_attempt = None;
                }
            }
        }
    }
    (promoted, seq)
}

pub(super) fn user_input_payload(entry: &MqEntry) -> Option<(MessageContent, String)> {
    match &entry.payload {
        PersistedPayload::Message(BaseMessage::Human { content, .. }) => Some((
            content.clone(),
            entry.original_draft.clone().unwrap_or_default(),
        )),
        _ => None,
    }
}

pub(super) fn user_input_from_entry(
    entry: &MqEntry,
    plugin_selections: Vec<PluginSelection>,
) -> Option<UserInput> {
    let (content, original_draft) = user_input_payload(entry)?;
    Some(UserInput {
        input_id: entry.id.as_uuid().to_string(),
        content,
        original_draft,
        plugin_selections,
    })
}

pub(super) fn fingerprint_for(
    input_id: &str,
    content: &MessageContent,
    original_draft: &str,
    plugin_selections: &[PluginSelection],
) -> u64 {
    compute_fingerprint((
        "user_input",
        input_id,
        content,
        original_draft,
        plugin_selections,
    ))
}

pub(super) fn compute_fingerprint<T: serde::Serialize>(value: T) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(&value)
        .expect("队列 DTO 可序列化")
        .hash(&mut hasher);
    hasher.finish()
}
