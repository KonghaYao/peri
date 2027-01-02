//! 终态展示窗口、身份账本与有界交付日志的存储辅助。
//!
//! 生命周期与容量决策见主模块 `MailboxState::terminal_identities` 的注释：
//! 身份账本随 generation 回收；展示窗口与交付日志有界，但交付槽位在 enqueue
//! 时预留，因此日志不会在消息写入 transcript 后溢出。

use std::sync::Arc;

use peri_acp_types::identity::SessionSeq;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session::UserInputState;

use crate::session::user_input_mailbox::MailboxState;
use crate::session::user_input_mailbox::UserInputMailbox;

pub(super) const TERMINAL_CAPACITY: usize = 128;
pub(super) const DELIVERY_JOURNAL_CAPACITY: usize = 128;
/// 终态身份账本的容量窗口；超出后淘汰最旧且未被记录引用的身份。
pub(super) const TERMINAL_IDENTITY_CAPACITY: usize = 4096;
/// 已完成命令回执的容量窗口；进行中的命令永不淘汰。
pub(super) const COMMAND_RECEIPT_CAPACITY: usize = 256;
/// 仍保留完整 `taken_back` 原稿的回执数量；更旧回执只保留结果。
pub(super) const TAKEN_BACK_DRAFT_CAPACITY: usize = 16;

/// 已进入 canonical transcript、等待事件泵按序推送的交付确认。
#[derive(Clone, Debug)]
pub(crate) struct PendingDeliveryNotification {
    pub(crate) input_id: String,
    // 事件泵在每条事件前检查日志。快照独立保存序号，共享不可变正文，避免反复复制图片。
    pub(crate) content: Arc<MessageContent>,
    /// 对应 `UserInputDelivered` 事件发布时补打的序号；绑定前为 `None`。
    ///
    /// 交付事件经可靠 render FIFO 由 forwarder 发布，发布成功后立即绑定；
    /// 泵只允许在 `session_seq` 严格更小的当前事件之前补发该交付，未绑定的
    /// 条目只能在尾部补发（无 mailbox 或发布失败的降级路径）。
    pub(crate) session_seq: Option<SessionSeq>,
}

impl UserInputMailbox {
    /// 把交付确认绑定到其事件发布时获得的序号；重复绑定保留首个序号。
    ///
    /// 发布与广播之间存在竞态：事件可能先被泵看到，此时 journal 仍未绑定。
    /// 泵在推送该事件后会按 `input_id` ack，绑定迟到不会造成重复。
    pub(crate) fn bind_delivery_sequence(&self, input_id: &str, session_seq: SessionSeq) {
        let mut state = self.state.lock();
        if let Some(entry) = state
            .delivery_journal
            .iter_mut()
            .find(|entry| entry.input_id == input_id)
        {
            if entry.session_seq.is_none() {
                entry.session_seq = Some(session_seq);
            }
        }
    }
}

pub(super) struct TerminalIdentity {
    pub(super) fingerprint: u64,
    pub(super) state: UserInputState,
}

pub(super) struct TerminalDisplay {
    pub(super) input_id: String,
    pub(super) published: bool,
}

/// enqueue 时已预留、尚未转成日志条目的槽位。
pub(super) fn reserved_delivery_slots(state: &MailboxState) -> usize {
    state
        .records
        .iter()
        .filter(|record| record.delivery_reserved)
        .count()
}

/// 记录终态身份；`fallback` 用于记录已在对账中被清理的竞态路径。
///
/// takeback 在等待 MQ 取消期间可能被 `refresh_from_store` 清掉 Queued 记录；
/// 此时仍必须用取消条目自身的身份写入 `Withdrawn`，否则同一 ID 会重新获得
/// 执行资格。记录存在时以记录为准，`fallback` 不参与。
pub(super) fn retain_terminal(
    state: &mut MailboxState,
    id: &str,
    fallback: Option<(u64, UserInputState)>,
) {
    let Ok(input_uuid) = uuid::Uuid::parse_str(id) else {
        return;
    };
    let identity = state
        .records
        .iter_mut()
        .find(|record| record.input_id == id)
        .map(|record| {
            // 交付日志或撤回回执已接管正文。终态展示与去重只需要身份，避免继续保留图片。
            record.content = MessageContent::default();
            record.original_draft = String::new();
            (record.fingerprint, record.state)
        })
        .or(fallback);
    let Some((fingerprint, terminal_state)) = identity else {
        // 无记录且调用方无兜底身份：不能假定调用方仍持有记录，否则
        // dispatch / takeback 同时成功时会 panic。
        return;
    };
    if state.terminal_identities.contains_key(&input_uuid) {
        return;
    }
    state.terminal_identities.insert(
        input_uuid,
        TerminalIdentity {
            fingerprint,
            state: terminal_state,
        },
    );
    state.terminal_identity_order.push_back(input_uuid);
    prune_terminal_identities(state);
    state.terminal_display.push(TerminalDisplay {
        input_id: id.to_owned(),
        published: false,
    });
}

/// 淘汰最旧的终态身份；仍被运行期记录引用的身份保留到记录清理之后。
fn prune_terminal_identities(state: &mut MailboxState) {
    let mut rotated = 0usize;
    while state.terminal_identities.len() > TERMINAL_IDENTITY_CAPACITY {
        let Some(oldest) = state.terminal_identity_order.pop_front() else {
            break;
        };
        if !state.terminal_identities.contains_key(&oldest) {
            rotated = 0;
            continue;
        }
        let referenced = state
            .records
            .iter()
            .any(|record| record.input_id == oldest.to_string());
        if referenced {
            state.terminal_identity_order.push_back(oldest);
            rotated += 1;
            if rotated >= state.terminal_identity_order.len() {
                break;
            }
            continue;
        }
        state.terminal_identities.remove(&oldest);
        rotated = 0;
    }
}

// 仅淘汰按终结顺序排列且已发布的展示记录；不删除 generation 内身份账本。
// 超出恢复窗口且所有事件均丢失时，客户端必须保持未知，不能猜测交付位置。
pub(super) fn prune_terminal_records(state: &mut MailboxState) {
    while state.terminal_display.len() > TERMINAL_CAPACITY {
        if !state.terminal_display[0].published {
            break;
        }
        let removed = state.terminal_display.remove(0);
        state
            .records
            .retain(|record| record.input_id != removed.input_id);
        state.delivered_notifications.remove(&removed.input_id);
    }
}
