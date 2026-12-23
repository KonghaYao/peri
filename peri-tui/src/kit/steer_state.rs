use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use peri_acp_types::messages::{ContentBlock, ImageSource, MessageContent};
use peri_acp_types::session::{
    UserInput, UserInputQueueReceipt, UserInputQueueSnapshot, UserInputState,
};
use ratatui_kit::prelude::Atom;
use tokio::sync::mpsc::UnboundedSender;

use super::atoms::{self, PendingAttachment};
pub(crate) use super::steer_command::{SteerCommand, SteerCommandKind};
use super::steer_queue::{SteerItemState, SteerQueueAction, SteerQueueItem};
pub(crate) use super::steer_report::FatalSubmissionReport;
use super::tui_render_unit::UserAttachment;

fn inline_reply(content: &MessageContent) -> bool {
    super::quest::session_active() && super::quest::is_reply(&content.text_content())
}

pub(crate) static STEERS: Atom<SteerState> = Atom::new(SteerState::default);
pub(crate) static STEER_TX: OnceLock<UnboundedSender<SteerCommand>> = OnceLock::new();

#[derive(Clone, Debug, Default)]
struct SessionSteers {
    epoch: u64,
    snapshot: Option<UserInputQueueSnapshot>,
    pending: Vec<SteerCommand>,
    queued_at: HashMap<String, peri_time::Instant>,
    recovered: Vec<RecoveredInput>,
    delivered: HashSet<String>,
    // 同一 input_id 只自动发送一次；重试沿用原 Dispatch 命令身份。
    auto_dispatched: HashSet<String>,
    // 仅影响待发送区展示；正式聊天气泡仍由 Delivered 确认。
    direct_submissions: HashSet<String>,
    // 已发出过至少一次请求的命令：重试据此区分首次拒绝与可能已受理的未知结果。
    attempted_commands: HashSet<String>,
    // 致命执行失败后结果未知的完整请求：保留原稿、附件与命令身份，等待服务端
    // 终态或实例快照对账；不能换 id 重发，也不能把缺失当作已交付。
    unsettled: Vec<UnsettledInput>,
}

/// 致命结算时输入所处的发送阶段。
///
/// `NotSent` 表示命令尚未进入发送分支（`generation` 仍为空），可安全恢复为
/// 草稿并按用户操作重新提交；`MaybeSent` 表示请求可能已到达服务端，必须
/// 保留原 `input_id` 等待正面终态，禁止换身份重发。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnsettledStage {
    NotSent,
    MaybeSent,
}

#[derive(Clone, Debug)]
struct UnsettledInput {
    input: UserInput,
    command_id: String,
    stage: UnsettledStage,
    epoch: u64,
}

/// 服务端在同一线性化点生成 revision 与内容；同 revision 只接受同一投影重复到达。
///
/// 严格更旧的 revision、或同 revision 的不同内容，都可能是乱序旧查询结果，
/// 覆盖当前投影会丢新消息。
fn newer_or_identical(previous: &UserInputQueueSnapshot, next: &UserInputQueueSnapshot) -> bool {
    if next.revision > previous.revision {
        return true;
    }
    next.revision == previous.revision
        && previous.active_request_id == next.active_request_id
        && previous.terminal_items == next.terminal_items
        && previous.items.len() == next.items.len()
        && previous.items.iter().zip(&next.items).all(|(left, right)| {
            left.input_id == right.input_id
                && left.state == right.state
                && left.content == right.content
                && left.original_draft == right.original_draft
                && left.plugin_selections == right.plugin_selections
        })
}

impl SessionSteers {
    fn reconcile_direct_submissions(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        for item in &snapshot.items {
            if item.state == UserInputState::Queued
                && !self.pending.iter().any(|command| {
                    matches!(&command.kind, SteerCommandKind::Enqueue(input)
                        if input.input_id == item.input_id)
                })
            {
                self.direct_submissions.remove(&item.input_id);
            }
        }
        // 终态是正面事实：Delivered 表示输入已进入执行，Withdrawn 表示输入确定未执行。
        // 只有快照中缺失 ID 才保持未知，不能据此推断成功。
        let terminal: Vec<(String, UserInputState)> = snapshot
            .terminal_items
            .iter()
            .map(|item| (item.input_id.clone(), item.state))
            .collect();
        for (input_id, state) in &terminal {
            if matches!(state, UserInputState::Delivered | UserInputState::Withdrawn) {
                self.direct_submissions.remove(input_id);
            }
        }
        // 快照 items 出现该 ID，或终态给出 Delivered/Withdrawn，都是服务端正面
        // 事实；此时本地未知账本交给真实投影，不能继续自行推断。
        let settled_ids: HashSet<&str> = snapshot
            .items
            .iter()
            .map(|item| item.input_id.as_str())
            .chain(
                terminal
                    .iter()
                    .filter(|(_, state)| {
                        matches!(state, UserInputState::Delivered | UserInputState::Withdrawn)
                    })
                    .map(|(input_id, _)| input_id.as_str()),
            )
            .collect();
        self.unsettled
            .retain(|entry| !settled_ids.contains(entry.input.input_id.as_str()));
        // 终态已经回答了 Enqueue 命令的结果；丢失的回执不应继续显示 Submitting 或重试。
        let terminal_ids: HashSet<&str> = terminal
            .iter()
            .map(|(input_id, _)| input_id.as_str())
            .collect();
        let settled_commands: Vec<String> = self
            .pending
            .iter()
            .filter(|command| {
                matches!(&command.kind, SteerCommandKind::Enqueue(input)
                    if terminal_ids.contains(input.input_id.as_str()))
            })
            .map(|command| command.command_id.clone())
            .collect();
        self.pending.retain(|command| {
            !matches!(&command.kind, SteerCommandKind::Enqueue(input)
                if terminal_ids.contains(input.input_id.as_str()))
        });
        for command_id in settled_commands {
            self.queued_at.remove(&command_id);
            self.attempted_commands.remove(&command_id);
        }
        // Delivered 的气泡只由事件泵按有序交付日志推送；终态快照只清除提交反馈。
        // 这里合成气泡会绕过 assistant 输出所在 FIFO，无法证明插入位置。
    }
}

#[derive(Clone, Debug)]
struct RecoveredInput {
    epoch: u64,
    input: UserInput,
    preserve_if_occupied: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SteerState {
    pub(crate) enabled: bool,
    /// 服务端确认入队请求可携带 `pluginSelections`；旧 Host 为 false。
    pub(crate) plugin_selections: bool,
    sessions: HashMap<String, SessionSteers>,
    quest_modes: HashMap<String, crate::kit::quest::QuestRequestMode>,
}

impl SteerState {
    pub(crate) fn take_queue_wait(
        &mut self,
        command: &SteerCommand,
    ) -> Option<std::time::Duration> {
        self.sessions
            .get_mut(&command.session_id)?
            .queued_at
            .remove(&command.command_id)
            .map(|queued| queued.elapsed())
    }

    pub(crate) fn direct_submitting(&self, session_id: &str, epoch: u64) -> bool {
        self.sessions
            .get(session_id)
            .is_some_and(|session| session.epoch == epoch && !session.direct_submissions.is_empty())
    }

    pub(crate) fn reset_session(&mut self, session_id: &str, epoch: u64) {
        let session = self.sessions.entry(session_id.to_owned()).or_default();
        session.epoch = epoch;
        session.snapshot = None;
        session.queued_at.clear();
        session.direct_submissions.clear();
        session.auto_dispatched.clear();
        for recovered in &mut session.recovered {
            recovered.epoch = epoch;
        }
        // 结果未知的完整请求不随会话重载消失：更新 epoch 后继续可见，
        // 由后续同 generation 快照或终态对账。
        for unsettled in &mut session.unsettled {
            unsettled.epoch = epoch;
        }
        // 已确认取回原稿归属会话，可随重载恢复；未确认命令保留旧 epoch，待受信快照确认实例后再恢复。
    }

    pub(crate) fn snapshot(&self, session_id: &str, epoch: u64) -> Option<&UserInputQueueSnapshot> {
        self.sessions
            .get(session_id)
            .filter(|session| session.epoch == epoch)?
            .snapshot
            .as_ref()
    }

    pub(crate) fn accept_snapshot(
        &mut self,
        snapshot: UserInputQueueSnapshot,
        epoch: u64,
        establish: bool,
    ) -> bool {
        let session = self
            .sessions
            .entry(snapshot.session_id.clone())
            .or_default();
        if session.epoch != epoch {
            return false;
        }
        match &session.snapshot {
            Some(previous) if previous.generation != snapshot.generation => return false,
            Some(previous) if !newer_or_identical(previous, &snapshot) => return false,
            None if !establish => return false,
            _ => {}
        }
        session.snapshot = Some(snapshot);
        session.reconcile_direct_submissions();
        true
    }

    pub(crate) fn remember_quest_mode(
        &mut self,
        command_id: &str,
        mode: crate::kit::quest::QuestRequestMode,
    ) {
        self.quest_modes.insert(command_id.to_owned(), mode);
    }

    pub(crate) fn take_quest_mode(
        &mut self,
        command_id: &str,
    ) -> Option<crate::kit::quest::QuestRequestMode> {
        self.quest_modes.remove(command_id)
    }

    pub(crate) fn begin(&mut self, command: SteerCommand) {
        let session = self
            .sessions
            .entry(command.session_id.clone())
            .or_insert_with(|| SessionSteers {
                epoch: command.epoch,
                ..SessionSteers::default()
            });
        if let SteerCommandKind::Enqueue(input) = &command.kind
            && session.pending.is_empty()
            && session.direct_submissions.is_empty()
            && session
                .snapshot
                .as_ref()
                .map_or(command.session_id.is_empty(), |snapshot| {
                    snapshot.active_request_id.is_none() && snapshot.items.is_empty()
                })
        {
            session.direct_submissions.insert(input.input_id.clone());
        }
        session
            .queued_at
            .entry(command.command_id.clone())
            .or_insert_with(peri_time::monotonic_now);
        session.attempted_commands.remove(&command.command_id);
        session.pending.push(command);
    }

    /// 为刚受理的 Enqueue 生成紧随其后的 Dispatch：Enter 与 ↑ 共用同一发送
    /// 选择，服务端再按 loop 阶段决定打断模型还是只放行 MQ。
    ///
    /// 只有「这一轮的第一条」才补发送选择：接收快照没有活跃执行，且队列里
    /// 只有它自己。执行中的后续输入必须留在 `Queued`，否则多个 Enqueue 各自
    /// 自动 Dispatch 会一起进入下一次 Receive，合并成同一个模型请求；它们由
    /// 工具边界或下一次 idle 按 FIFO 逐条抽取。
    ///
    /// 同一 `input_id` 只生成一次，且必须沿用入队时绑定的 generation；失败
    /// 只影响这次发送选择，入队成功的待发送项仍在队列中。
    pub(crate) fn begin_auto_dispatch(&mut self, source: &SteerCommand) -> Option<SteerCommand> {
        let SteerCommandKind::Enqueue(input) = &source.kind else {
            return None;
        };
        let generation = source.generation.clone()?;
        {
            let session = self.sessions.get_mut(&source.session_id)?;
            if session.epoch != source.epoch
                || session
                    .pending
                    .iter()
                    .any(|pending| pending.command_id == source.command_id)
            {
                return None;
            }
            // 服务端可能已按 idle 调度选中或摄取这条输入；只有仍在待发的
            // 输入才需要补一次明确的发送选择。
            let starts_turn = session.snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.active_request_id.is_none()
                    && snapshot
                        .items
                        .iter()
                        .all(|item| item.input_id == input.input_id)
                    && snapshot.items.iter().any(|item| {
                        item.input_id == input.input_id && item.state == UserInputState::Queued
                    })
            });
            if !starts_turn {
                return None;
            }
            if !session.auto_dispatched.insert(input.input_id.clone()) {
                return None;
            }
        }
        let command = SteerCommand {
            session_id: source.session_id.clone(),
            epoch: source.epoch,
            command_id: uuid::Uuid::now_v7().to_string(),
            generation: Some(generation),
            auto_dispatch: true,
            kind: SteerCommandKind::Dispatch(vec![input.input_id.clone()]),
        };
        self.begin(command.clone());
        Some(command)
    }

    pub(crate) fn pending_command(
        &self,
        session_id: &str,
        command_id: &str,
    ) -> Option<&SteerCommand> {
        self.sessions
            .get(session_id)?
            .pending
            .iter()
            .find(|command| command.command_id == command_id)
    }

    /// 把命令绑定的 generation 写回待结算命令；命令已被致命失败结算或
    /// 会话重置时返回 `false`，调用方不得再发送该请求。
    pub(crate) fn bind_command_generation(&mut self, command: &SteerCommand) -> bool {
        let Some(session) = self.sessions.get_mut(&command.session_id) else {
            return false;
        };
        let Some(pending) = session
            .pending
            .iter_mut()
            .find(|pending| pending.command_id == command.command_id)
        else {
            return false;
        };
        pending.generation.clone_from(&command.generation);
        true
    }

    pub(crate) fn resume_pending(&mut self, session_id: &str, epoch: u64) -> Vec<SteerCommand> {
        let Some(session) = self
            .sessions
            .get_mut(session_id)
            .filter(|session| session.epoch == epoch)
        else {
            return Vec::new();
        };
        let Some(snapshot) = &session.snapshot else {
            return Vec::new();
        };
        session
            .pending
            .iter_mut()
            .filter_map(|command| {
                if command.epoch == epoch || command.generation.is_none() {
                    return None;
                }
                // 旧实例结果仍展示以保留原稿；只有相同实例可重试原命令核对回执。
                command.epoch = epoch;
                (command.generation.as_deref() == Some(snapshot.generation.as_str()))
                    .then(|| command.clone())
            })
            .collect()
    }

    pub(crate) fn settle(&mut self, command: &SteerCommand, receipt: UserInputQueueReceipt) {
        self.accept_snapshot(receipt.snapshot, command.epoch, true);
        let session = self.sessions.entry(command.session_id.clone()).or_default();
        session.queued_at.remove(&command.command_id);
        session.attempted_commands.remove(&command.command_id);
        session
            .pending
            .retain(|pending| pending.command_id != command.command_id);
        session.reconcile_direct_submissions();
        if let Some(input) = receipt.taken_back
            && matches!(
                command.kind,
                SteerCommandKind::TakeBack {
                    restore_draft: true,
                    ..
                }
            )
            && !session
                .recovered
                .iter()
                .any(|recovered| recovered.input.input_id == input.input_id)
        {
            session.recovered.push(RecoveredInput {
                epoch: session.epoch,
                input,
                preserve_if_occupied: false,
            });
        }
    }

    pub(crate) fn rebind_initial(&mut self, command: &SteerCommand, session_id: &str, epoch: u64) {
        let mut direct = false;
        let mut attempted = false;
        if let Some(previous) = self.sessions.get_mut(&command.session_id) {
            previous.queued_at.remove(&command.command_id);
            if let SteerCommandKind::Enqueue(input) = &command.kind {
                direct = previous.direct_submissions.remove(&input.input_id);
            }
            previous
                .pending
                .retain(|pending| pending.command_id != command.command_id);
            attempted = previous.attempted_commands.remove(&command.command_id);
        }
        let mut bound = command.clone();
        bound.session_id = session_id.to_owned();
        bound.epoch = epoch;
        // 首会话由本次提交建立时，模式判定随实际绑定身份落定。
        if let Some(mode) = self.quest_modes.get_mut(&command.command_id)
            && mode.session.is_empty()
        {
            mode.session = session_id.to_owned();
            mode.epoch = epoch;
        }
        self.begin(bound);
        let session = self
            .sessions
            .get_mut(session_id)
            .expect("bound session exists");
        if attempted {
            session
                .attempted_commands
                .insert(command.command_id.clone());
        }
        if direct && let SteerCommandKind::Enqueue(input) = &command.kind {
            session.direct_submissions.insert(input.input_id.clone());
        }
    }

    pub(crate) fn reject(&mut self, command: &SteerCommand, definitely_rejected: bool) {
        if definitely_rejected {
            self.quest_modes.remove(&command.command_id);
        }
        let session = self.sessions.entry(command.session_id.clone()).or_default();
        session.queued_at.remove(&command.command_id);
        let was_pending = session
            .pending
            .iter()
            .any(|pending| pending.command_id == command.command_id);
        let mut settled_unknown = false;
        if let SteerCommandKind::Enqueue(input) = &command.kind {
            // 超时/未知结果必须重新可见；明确拒绝则交给原稿恢复。
            session.direct_submissions.remove(&input.input_id);
            if let Some(index) = session.unsettled.iter().position(|entry| {
                entry.input.input_id == input.input_id && entry.command_id == command.command_id
            }) {
                settled_unknown = true;
                // 已在致命失败中结算为结果未知：只有服务端的明确拒绝才能
                // 降级为“确定未发出”，恢复原稿且只生成一份。
                if definitely_rejected {
                    let mut entry = session.unsettled.remove(index);
                    entry.stage = UnsettledStage::NotSent;
                    session.recovered.push(RecoveredInput {
                        epoch: session.epoch,
                        input: entry.input,
                        preserve_if_occupied: true,
                    });
                }
            }
        }
        if definitely_rejected && !settled_unknown {
            session
                .pending
                .retain(|pending| pending.command_id != command.command_id);
            // 明确拒绝只在尚未生成恢复稿时补一份：致命失败已把 `NotSent`
            // 输入放进 `recovered`，迟到的明确拒绝不得再生成重复草稿。
            if let SteerCommandKind::Enqueue(input) = &command.kind
                && !session
                    .recovered
                    .iter()
                    .any(|recovered| recovered.input.input_id == input.input_id)
            {
                session.recovered.push(RecoveredInput {
                    epoch: session.epoch,
                    input: input.clone(),
                    preserve_if_occupied: true,
                });
            }
        }
        if definitely_rejected {
            session.attempted_commands.remove(&command.command_id);
        } else if was_pending {
            // 保留重试的命令曾发出过请求；后续关闭/会话缺失拒绝不再当作首次确定拒绝。
            session
                .attempted_commands
                .insert(command.command_id.clone());
        }
        // 结果不明确时仍保留原请求和输入身份；不改走旧 prompt 或重新生成 ID。
    }

    /// 该命令是否已发出过至少一次请求；重试据此与首次尝试区分。
    pub(crate) fn command_was_attempted(&self, session_id: &str, command_id: &str) -> bool {
        self.sessions
            .get(session_id)
            .is_some_and(|session| session.attempted_commands.contains(command_id))
    }

    /// 致命执行失败（含交付日志溢出）必须结束本地提交反馈，避免用户停留在
    /// “正在提交…”而看不到显式错误；真正的气泡仍不会被伪造。
    ///
    /// 结算只覆盖当前 epoch 的 Enqueue：
    /// - `generation` 为空表示请求尚未进入发送分支，按确定未发出恢复完整原稿；
    /// - `generation` 已绑定表示结果未知，保留完整请求与 `input_id`，等待
    ///   服务端终态或实例快照对账，不自动重发、不生成气泡。
    ///
    /// 旧 epoch 命令留给 `resume_pending` 对账，不能在这里一并删除。
    pub(crate) fn fail_session_submissions(&mut self, session_id: &str) -> FatalSubmissionReport {
        let mut report = FatalSubmissionReport::default();
        let Some(session) = self.sessions.get_mut(session_id) else {
            return report;
        };
        session.direct_submissions.clear();
        let epoch = session.epoch;
        // 已出现在当前实例快照 items 中的输入已有正面队列投影，不再进入未知账本。
        let projected_ids: HashSet<String> = session
            .snapshot
            .as_ref()
            .map(|snapshot| {
                snapshot
                    .items
                    .iter()
                    .map(|item| item.input_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let settled: Vec<SteerCommand> = session
            .pending
            .iter()
            .filter(|command| {
                command.epoch == epoch && matches!(command.kind, SteerCommandKind::Enqueue(_))
            })
            .cloned()
            .collect();
        session.pending.retain(|command| {
            !(command.epoch == epoch && matches!(command.kind, SteerCommandKind::Enqueue(_)))
        });
        for command in settled {
            session.queued_at.remove(&command.command_id);
            session.attempted_commands.remove(&command.command_id);
            let SteerCommandKind::Enqueue(input) = command.kind else {
                continue;
            };
            let stage = if command.generation.is_none() {
                UnsettledStage::NotSent
            } else {
                UnsettledStage::MaybeSent
            };
            let entry = UnsettledInput {
                input,
                command_id: command.command_id,
                stage,
                epoch,
            };
            match entry.stage {
                UnsettledStage::NotSent => {
                    session.recovered.push(RecoveredInput {
                        epoch: session.epoch,
                        input: entry.input.clone(),
                        preserve_if_occupied: true,
                    });
                    report.not_sent.push(entry.input);
                }
                UnsettledStage::MaybeSent => {
                    if projected_ids.contains(&entry.input.input_id) {
                        continue;
                    }
                    if let Some(existing) = session
                        .unsettled
                        .iter_mut()
                        .find(|existing| existing.input.input_id == entry.input.input_id)
                    {
                        existing.stage = entry.stage;
                    } else {
                        report.uncertain.push(entry.input.clone());
                        session.unsettled.push(entry);
                    }
                }
            }
        }
        report
    }

    pub(crate) fn claim_delivery(&mut self, session_id: &str, input_id: &str) -> bool {
        let session = self.sessions.entry(session_id.to_owned()).or_default();
        let inserted = session.delivered.insert(input_id.to_owned());
        session.direct_submissions.remove(input_id);
        session.auto_dispatched.remove(input_id);
        session
            .unsettled
            .retain(|entry| entry.input.input_id != input_id);
        session.pending.retain(|command| {
            !matches!(&command.kind, SteerCommandKind::Enqueue(input) if input.input_id == input_id)
        });
        if let Some(snapshot) = &mut session.snapshot {
            snapshot.items.retain(|item| item.input_id != input_id);
        }
        inserted
    }

    pub(crate) fn recover(
        &mut self,
        session_id: &str,
        epoch: u64,
        draft_is_empty: bool,
    ) -> Option<UserInput> {
        let session = self
            .sessions
            .get_mut(session_id)
            .filter(|session| session.epoch == epoch)?;
        if !draft_is_empty {
            // 追问有自己独立的编辑器。底部存在新任务草稿也能安全取回。
            if let Some(index) = session
                .recovered
                .iter()
                .position(|entry| entry.epoch == epoch && inline_reply(&entry.input.content))
            {
                return Some(session.recovered.remove(index).input);
            }
            // 撤回只在空输入框恢复，不能在用户清空新稿后再次自动填入。
            // 明确提交失败的原稿仍保留，避免将撤回规则应用到未发送失败。
            session
                .recovered
                .retain(|recovered| recovered.epoch != epoch || recovered.preserve_if_occupied);
            return None;
        }
        let index = session
            .recovered
            .iter()
            .position(|recovered| recovered.epoch == epoch)?;
        Some(session.recovered.remove(index).input)
    }

    pub(crate) fn pending_recovery_ids(&self, session_id: &str) -> Vec<String> {
        let Some(session) = self.sessions.get(session_id) else {
            return Vec::new();
        };
        session
            .recovered
            .iter()
            .filter(|recovered| recovered.epoch == session.epoch)
            .map(|recovered| recovered.input.input_id.clone())
            .collect()
    }

    pub(crate) fn rows(&self, session_id: &str) -> Vec<SteerQueueItem> {
        let Some(session) = self.sessions.get(session_id) else {
            return Vec::new();
        };
        let mut rows: Vec<_> = session
            .snapshot
            .as_ref()
            .into_iter()
            .flat_map(|snapshot| &snapshot.items)
            .filter(|item| {
                matches!(
                    item.state,
                    UserInputState::Queued | UserInputState::Dispatching | UserInputState::Claimed
                )
            })
            .filter(|item| !session.delivered.contains(&item.input_id))
            .filter(|item| !session.direct_submissions.contains(&item.input_id))
            .map(|item| SteerQueueItem {
                id: item.input_id.clone(),
                text: item.original_draft.clone(),
                state: match item.state {
                    UserInputState::Queued => SteerItemState::Queued,
                    UserInputState::Claimed => SteerItemState::Claimed,
                    _ => SteerItemState::Dispatching,
                },
            })
            .collect();
        {
            let iteration_items = session
                .pending
                .iter()
                .filter(|command| command.epoch == session.epoch);
            for command in iteration_items {
                match &command.kind {
                    SteerCommandKind::Enqueue(input) => {
                        if let Some(row) = rows.iter_mut().find(|row| row.id == input.input_id) {
                            row.state = SteerItemState::Submitting;
                        } else if !session.delivered.contains(&input.input_id)
                            && !session.direct_submissions.contains(&input.input_id)
                        {
                            rows.push(SteerQueueItem {
                                id: input.input_id.clone(),
                                text: input.original_draft.clone(),
                                state: SteerItemState::Submitting,
                            });
                        }
                    }
                    SteerCommandKind::Dispatch(ids) => {
                        for row in &mut rows {
                            if ids.contains(&row.id) {
                                row.state = SteerItemState::Publishing;
                            }
                        }
                    }
                    SteerCommandKind::TakeBack { id, .. } => {
                        if let Some(row) = rows.iter_mut().find(|row| row.id == *id) {
                            row.state = SteerItemState::Withdrawing;
                        }
                    }
                    SteerCommandKind::Refresh => {}
                }
            }
        }
        {
            let iteration_items = session
                .unsettled
                .iter()
                .filter(|entry| entry.epoch == session.epoch)
                .filter(|entry| !session.delivered.contains(&entry.input.input_id));
            for unsettled in iteration_items {
                if rows.iter().any(|row| row.id == unsettled.input.input_id) {
                    continue;
                }
                rows.push(SteerQueueItem {
                    id: unsettled.input.input_id.clone(),
                    text: unsettled.input.original_draft.clone(),
                    state: SteerItemState::Uncertain,
                });
            }
        }
        {
            let iteration_items = session
                .recovered
                .iter()
                .filter(|recovered| recovered.epoch == session.epoch);
            for recovered in iteration_items {
                rows.push(SteerQueueItem {
                    id: recovered.input.input_id.clone(),
                    text: recovered.input.original_draft.clone(),
                    state: SteerItemState::Withdrawing,
                });
            }
        }
        rows
    }

    fn action_kind(
        &self,
        session_id: &str,
        epoch: u64,
        action: SteerQueueAction,
        draft_is_empty: bool,
    ) -> Option<SteerCommandKind> {
        let snapshot = self.snapshot(session_id, epoch)?;
        let rows = self.rows(session_id);
        let queued = |id: &str| {
            rows.iter()
                .any(|row| row.id == id && row.state == SteerItemState::Queued)
                && snapshot
                    .items
                    .iter()
                    .any(|item| item.input_id == id && item.state == UserInputState::Queued)
        };
        match action {
            SteerQueueAction::Dispatch { ids } => {
                let ids: Vec<_> = ids.into_iter().filter(|id| queued(id)).collect();
                (!ids.is_empty()).then_some(SteerCommandKind::Dispatch(ids))
            }
            SteerQueueAction::TakeBack { id }
                if rows
                    .iter()
                    .any(|row| row.id == id && row.state.can_take_back())
                    && snapshot.items.iter().any(|item| {
                        item.input_id == id
                            && matches!(
                                item.state,
                                UserInputState::Queued | UserInputState::Dispatching
                            )
                    }) =>
            {
                let restore_draft = draft_is_empty
                    || snapshot
                        .items
                        .iter()
                        .any(|item| item.input_id == id && inline_reply(&item.content));
                Some(SteerCommandKind::TakeBack { id, restore_draft })
            }
            _ => None,
        }
    }
}

#[must_use]
pub(crate) fn is_enabled() -> bool {
    STEERS.state().read().enabled
}

/// 服务端是否确认 `EnqueueUserInputRequest.pluginSelections` 可用。
#[must_use]
pub(crate) fn supports_plugin_selections() -> bool {
    let atom = STEERS.state();
    let state = atom.read();
    state.enabled && state.plugin_selections
}

pub(crate) fn session_boundary(session_id: &str, epoch: u64) {
    STEERS.state().write().reset_session(session_id, epoch);
}

pub(crate) fn establish_session_snapshot(snapshot: UserInputQueueSnapshot) {
    if atoms::ACTIVE_SESSION_ID.state().read().as_str() != snapshot.session_id {
        return;
    }
    let epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let retries = {
        let atom = STEERS.state();
        let mut state = atom.write();
        let session_id = snapshot.session_id.clone();
        if !state.accept_snapshot(snapshot, epoch, true) {
            return;
        }
        state.resume_pending(&session_id, epoch)
    };
    for command in retries {
        let _ = send(command);
    }
}

pub(crate) fn enqueue(
    original_draft: String,
    attachments: Vec<PendingAttachment>,
    plugin_selections: Vec<peri_acp_types::session::PluginSelection>,
    wire_text: Option<&str>,
    target: Option<(&str, u64)>,
    quest_mode: Option<crate::kit::quest::QuestRequestMode>,
) -> Result<(), String> {
    let session_id = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let epoch = atoms::BRIDGE_RESET_COUNTER.get();
    if target.is_some_and(|scope| scope != (session_id.as_str(), epoch)) {
        return Err(crate::i18n::tr("quest-read-only"));
    }
    let bubble_text = wire_text.unwrap_or(&original_draft).to_owned();
    let input = UserInput {
        input_id: uuid::Uuid::now_v7().to_string(),
        // Quest 标记与引用只进入交付正文。待发预览、撤回和拒收均保留用户原稿。
        content: content_with_attachments(&bubble_text, &attachments),
        original_draft,
        plugin_selections,
    };
    let command = SteerCommand {
        session_id,
        epoch,
        command_id: uuid::Uuid::now_v7().to_string(),
        generation: None,
        auto_dispatch: false,
        kind: SteerCommandKind::Enqueue(input),
    };
    {
        let atom = STEERS.state();
        let mut state = atom.write();
        if let Some(mode) = quest_mode {
            state.remember_quest_mode(&command.command_id, mode);
        }
        state.begin(command.clone());
    }
    if let Err(error) = send(command.clone()) {
        STEERS.state().write().reject(&command, true);
        return Err(error);
    }
    crate::kit::quest::note_live_submission(&bubble_text);
    Ok(())
}

pub(crate) fn act(action: SteerQueueAction, draft_is_empty: bool) {
    let session_id = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let atom = STEERS.state();
    let mut state = atom.write();
    let Some(kind) = state.action_kind(&session_id, epoch, action, draft_is_empty) else {
        return;
    };
    let command = SteerCommand {
        session_id: session_id.clone(),
        epoch,
        command_id: uuid::Uuid::now_v7().to_string(),
        generation: state
            .snapshot(&session_id, epoch)
            .map(|snapshot| snapshot.generation.clone()),
        auto_dispatch: false,
        kind,
    };
    state.begin(command.clone());
    drop(state);
    if send(command.clone()).is_err() {
        STEERS.state().write().reject(&command, true);
    }
}

fn send(command: SteerCommand) -> Result<(), String> {
    STEER_TX
        .get()
        .ok_or_else(|| "user input consumer unavailable".to_owned())?
        .send(command)
        .map_err(|_| "user input consumer closed".to_owned())
}

/// 由草稿文本 + 待发送附件构造提交内容：首个 text 块（非空时）+ 逐张 image 块。
///
/// 单一事实源：steer 入队（`enqueue`）与主提交路径（`submit_consumer`）共用，
/// 避免两条提交路径的 content 形状漂移。空文本 + 有附件（图片-only 提交）不
/// 产出空 text 块——provider 会拒收空 text block。
pub(crate) fn content_with_attachments(
    text: &str,
    attachments: &[PendingAttachment],
) -> MessageContent {
    if attachments.is_empty() {
        return MessageContent::text(text);
    }
    let mut blocks = Vec::with_capacity(attachments.len() + 1);
    if !text.is_empty() {
        blocks.push(ContentBlock::text(text));
    }
    blocks.extend(attachments.iter().map(|attachment| {
        ContentBlock::image_base64(
            attachment.media_type.clone(),
            attachment.base64_data.clone(),
        )
    }));
    MessageContent::blocks(blocks)
}

/// 待发送附件 → 展示记录（提交路径）：只取渲染所需的顺序、大小与摘要，不带 base64 载荷。
pub(crate) fn attachment_displays(attachments: &[PendingAttachment]) -> Vec<UserAttachment> {
    attachments
        .iter()
        .map(|attachment| {
            UserAttachment::from_base64_payload(&attachment.base64_data, &attachment.media_type)
        })
        .collect()
}

/// 投递内容 → 展示记录（投递路径）：与 [`attachment_displays`] 同源口径——两条
/// 提交路径的图片块由 [`content_with_attachments`] 逐字节复制，大小必然一致。
pub(crate) fn attachment_displays_from_content(content: &MessageContent) -> Vec<UserAttachment> {
    let MessageContent::Blocks(blocks) = content else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image {
                source: ImageSource::Base64 { media_type, data },
            } => Some(UserAttachment::from_base64_payload(data, media_type)),
            _ => None,
        })
        .collect()
}

/// 把已投递内容里的图片块还原为待发送附件（撤回路径用）。
pub(crate) fn attachments_from_content(content: &MessageContent) -> Vec<PendingAttachment> {
    let MessageContent::Blocks(blocks) = content else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image {
                source: ImageSource::Base64 { media_type, data },
            } => Some(PendingAttachment::image(media_type.clone(), data.clone())),
            _ => None,
        })
        .collect()
}

/// 提交边界：把附件载荷登记进上传仓库（视图模型只保留摘要，不落盘）。
pub(crate) fn retain_attachment_uploads(attachments: &[PendingAttachment]) {
    for attachment in attachments {
        crate::kit::image_view::retain_upload(
            attachment.upload_id(),
            std::sync::Arc::from(attachment.base64_data.as_str()),
        );
    }
}

/// 投递边界：把 `MessageContent` 里的图片块载荷登记进上传仓库。
///
/// 投递路径的图片块由 [`content_with_attachments`] 逐字节复制，摘要与提交路径
/// 一致，重复登记按摘要去重。
pub(crate) fn retain_content_uploads(content: &MessageContent) {
    let MessageContent::Blocks(blocks) = content else {
        return;
    };
    for block in blocks {
        if let ContentBlock::Image {
            source: ImageSource::Base64 { media_type, data },
        } = block
        {
            crate::kit::image_view::retain_upload(
                crate::kit::image_view::UploadId::from_payload(data, media_type),
                std::sync::Arc::from(data.as_str()),
            );
        }
    }
}

#[cfg(test)]
#[path = "steer_state_test.rs"]
mod tests;

#[cfg(test)]
#[path = "steer_state_idle_test.rs"]
mod idle_tests;
