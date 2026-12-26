use ratatui_kit::prelude::State;

use crate::i18n;
use crate::kit::acp_types::AcpEventWithEpoch;
use crate::kit::atoms::{
    self, ACP_STATE, BufferedInput, INPUT_BUFFER, SUBMIT_TX, WIZARD_ACTIVE, local_event_tx,
};
use crate::kit::submit_request::{SessionControlRequest, SubmitRequest};
use crate::kit::{quest, steer_state};
use peri_tui_components::textarea::TextAreaState;

/// 取出待发送附件。附件只在「确定要提交 agent 文本」时消费——控制类请求
/// （`/clear` 等）不碰 `PENDING_ATTACHMENTS`，图片保留在 composer 供下次提交。
fn take_pending_attachments() -> Vec<crate::kit::atoms::PendingAttachment> {
    std::mem::take(&mut *crate::kit::atoms::PENDING_ATTACHMENTS.state().write())
}

pub(super) fn submit_text(submitted: String) {
    // 图片-only 提交（空文本 + 有附件）：不走 slash 解析。仅在对端支持用户输入
    // 队列时可用；旧服务端下附件原样留在 composer（不静默丢弃，用户补文本即可）。
    let attachment_only = submitted.trim().is_empty()
        && crate::kit::steer_state::is_enabled()
        && !crate::kit::atoms::PENDING_ATTACHMENTS
            .state()
            .read()
            .is_empty();

    let request = if attachment_only {
        Some(SubmitRequest::AgentText {
            text: submitted.clone(),
            attachments: take_pending_attachments(),
            plugin_selections: Vec::new(),
            quest: None,
        })
    } else {
        crate::kit::submit_request::parse_submit_request(&submitted).map(|request| match request {
            SubmitRequest::AgentText { text, .. } => SubmitRequest::AgentText {
                // 普通 Quest 可能粘贴缩进的代码，解析命令时的 trim 不能改变原稿。
                text: if quest::session_active() && !is_remote_command(&text) {
                    submitted
                } else {
                    text
                },
                attachments: take_pending_attachments(),
                plugin_selections: Vec::new(),
                quest: None,
            },
            other => other,
        })
    };
    let Some(request) = request else {
        return;
    };
    // AgentText 提交把待提交插件选择一并冻结；控制类请求保留选择给下一次任务。
    let request = match request {
        SubmitRequest::AgentText {
            text,
            attachments,
            plugin_selections: _,
            quest,
        } => SubmitRequest::AgentText {
            text,
            attachments,
            plugin_selections: std::mem::take(
                &mut *crate::kit::atoms::PENDING_PLUGIN_SELECTIONS.state().write(),
            ),
            quest,
        },
        other => other,
    };

    let is_loading = ACP_STATE.state().read().is_loading;
    let mut sent = true;
    let action = dispatch_submit_request(request, is_loading, |request| {
        sent = SUBMIT_TX.get().is_some_and(|tx| tx.send(request).is_ok());
    });
    if sent {
        match action {
            QuestAction::New {
                session,
                epoch,
                quote,
            } => {
                quest::show_new_prompt();
                quest::bind_new_quest(&session, epoch, quote);
            }
            QuestAction::Reply(id) => quest::reply_sent(&id),
            QuestAction::None => {}
        }
    }
}

/// 只在提交被接收后切换编辑目标。消息本身仍由原来的交付事件生成。
enum QuestAction {
    None,
    New {
        session: String,
        epoch: u64,
        quote: quest::Quote,
    },
    Reply(String),
}

fn dispatch_submit_request<F>(
    request: SubmitRequest,
    is_loading: bool,
    mut send_request: F,
) -> QuestAction
where
    F: FnMut(SubmitRequest),
{
    match request {
        SubmitRequest::OpenPanel(kind) => crate::kit::panel_registry::open_panel(kind),
        SubmitRequest::SessionControl(SessionControlRequest::ToggleSetup) => {
            *WIZARD_ACTIVE.state().write() = true;
        }
        SubmitRequest::AgentText {
            text,
            attachments,
            plugin_selections,
            ..
        } => {
            crate::kit::input_history::push_history(&text);
            crate::kit::input_history::reset_history_cursor();
            let remote = is_remote_command(&text);
            let guarded = quest::session_active() && !remote;
            // 普通输入和追问共享解析、历史、附件与队列，仅交付正文的任务头不同。
            let reply = if guarded {
                quest::REPLY.state().read().clone()
            } else {
                None
            };
            let wire = guarded.then(|| match &reply {
                Some(target) => target.quote.wire(&text),
                None => quest::new_prompt(&text),
            });
            let new_quest = if guarded && reply.is_none() {
                wire.as_deref().and_then(|encoded| {
                    let (id, _) = quest::parse_user(encoded)?;
                    let original = quest::user_text(&text, attachments.len());
                    Some(quest::Quote::new(id, &original, None))
                })
            } else {
                None
            };
            let session = atoms::ACTIVE_SESSION_ID.state().read().clone();
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            // 以实际生成的 wire 判定模式；用户文本恰好以 [Q...] 开头不算 Quest。
            let request_mode = (!remote).then(|| quest::QuestRequestMode {
                session: session.clone(),
                epoch,
                quest: wire.is_some(),
            });
            let target = reply.as_ref().map(|r| (r.session.as_str(), r.epoch));
            let action = match &reply {
                Some(r) => QuestAction::Reply(r.quote.id.clone()),
                None => match new_quest {
                    Some(quote) => QuestAction::New {
                        session,
                        epoch,
                        quote,
                    },
                    None => QuestAction::None,
                },
            };
            let input = BufferedInput::with_attachments(text, attachments)
                .with_plugin_selections(plugin_selections)
                .with_quest_mode(request_mode);
            if let Err(error) = route_text(input, wire, remote, is_loading, target, |request| {
                send_request(request);
                Ok(())
            }) {
                tracing::warn!(error = %error, "user input queue submission rejected locally");
                if reply.is_some() {
                    quest::notify("quest-send-error", &error);
                }
                return QuestAction::None;
            }
            return action;
        }
        request @ (SubmitRequest::SessionControl(_)
        | SubmitRequest::ViewAction(_)
        | SubmitRequest::KeepGoing) => {
            if is_loading {
                show_submit_blocked_notification(&request);
            } else {
                send_request(request);
            }
        }
    }
    QuestAction::None
}

const BUFFER_LIMIT: usize = 32;

fn quest_buffer_full(is_loading: bool) -> bool {
    is_loading
        && quest::session_active()
        && !steer_state::is_enabled()
        && INPUT_BUFFER.state().read().len() >= BUFFER_LIMIT
}

/// 旧 Host 没有独立 original_draft。排队预览和零产出回滚都要先脱去协议头。
pub(super) fn legacy_draft(text: &str) -> &str {
    if quest::session_active()
        && let Some((_, body)) = quest::parse_user(text)
    {
        body
    } else {
        text
    }
}

/// 输入提交时只编码一次。新 Host 退稿依赖原文，旧 Host 的本地气泡与 RPC
/// 则必须使用同一份已编码正文，包含等待期间新增或追问的任务身份。
fn route_text(
    input: BufferedInput,
    wire: Option<String>,
    remote: bool,
    is_loading: bool,
    target: Option<(&str, u64)>,
    send_request: impl FnOnce(SubmitRequest) -> Result<(), String>,
) -> Result<(), String> {
    let BufferedInput {
        text,
        attachments,
        plugin_selections,
        quest,
    } = input;
    if steer_state::is_enabled() && !remote {
        return steer_state::enqueue(
            text,
            attachments,
            plugin_selections,
            wire.as_deref(),
            target,
            quest,
        );
    }
    let text = wire.unwrap_or(text);
    if is_loading {
        let input_buffer = INPUT_BUFFER.state();
        let mut guard = input_buffer.write();
        if quest::session_active() && guard.len() >= BUFFER_LIMIT {
            return Err(i18n::tr("quest-queue-full"));
        }
        guard.push_back(
            BufferedInput::with_attachments(text, attachments)
                .with_plugin_selections(plugin_selections)
                .with_quest_mode(quest),
        );
        while guard.len() > BUFFER_LIMIT {
            guard.pop_front();
        }
        return Ok(());
    }
    send_local_user_bubble(&text, &attachments);
    send_request(SubmitRequest::AgentText {
        text,
        attachments,
        plugin_selections,
        quest,
    })
}

/// Enter 提交落点（输入区 Enter 分支与 SlashCompletion「无候选 Confirm」
/// 共用同一实现）：steer 阻断提示 → 取出文本 → [`submit_text`] 统一落点 →
/// 清理弹窗与预测态。
///
/// [Why 单一实现] 空候选弹窗按 Enter 走提交分支后，必须与输入区 Enter 完全
/// 同路，否则两条提交路径会各自漂移（附件消费、steer 阻断、历史记录任一处
/// 不一致都会变成静默行为差异）。
pub(super) fn commit_input(state: State<TextAreaState>) {
    if crate::kit::workspace_switch::input_blocked() {
        crate::kit::workspace_switch::notify(i18n::tr("workspace-input-blocked"));
        return;
    }
    if quest::session_active() && quest::reply_switching() {
        return;
    }
    super::exit_entry_focus_on_edit();
    let mut s = state.write();
    if let Some(blocked) = commit_block_reason(&s.text) {
        handle_commit_block(blocked, &s.text);
        return;
    }
    let submitted = s.take_text();
    drop(s);

    submit_text(submitted);
    super::popup::reset_mention_popup();
    super::popup::reset_slash_popup();
    *crate::kit::atoms::PREDICTION.state().write() = crate::kit::atoms::PredictionState::default();
}

/// `commit_input` 的提交前阻断分支；返回 `Some` 时草稿与选择必须原样保留。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommitBlock {
    RemoteCommand,
    PluginSelectionUnavailable,
    QuestBufferFull,
    QuestReadOnly,
    QuestUnavailable,
}

/// 本次 Enter 是否作为 AgentText 下发（含图片-only 提交）。
///
/// 能力闸门只约束会携带选择发送的请求；本地命令（如 `/setup`）不经过
/// 入队协议，不能被升级后残留的选择阻断。
fn submits_agent_text(text: &str, has_attachments: bool) -> bool {
    match crate::kit::submit_request::parse_submit_request(text) {
        Some(SubmitRequest::AgentText { .. }) => true,
        Some(_) => false,
        None => crate::kit::steer_state::is_enabled() && has_attachments,
    }
}

/// 旧 Host 的 EnqueueUserInputRequest 拒绝 pluginSelections：能力未协商时
/// 必须在取走草稿前阻断，不能静默丢弃标签后照常提交。
pub(super) fn commit_block_reason(text: &str) -> Option<CommitBlock> {
    if crate::kit::steer_state::is_enabled()
        && crate::kit::atoms::ACP_STATE.state().read().is_loading
        && is_remote_command(text)
    {
        return Some(CommitBlock::RemoteCommand);
    }
    if !submits_agent_text(
        text,
        !crate::kit::atoms::PENDING_ATTACHMENTS
            .state()
            .read()
            .is_empty(),
    ) {
        return None;
    }
    // 追问必须仍指向当前可执行会话。切换、断连时保留整份输入，
    // 不允许把过期目标静默降为新任务。命令仍按 Chat 自己的规则提交。
    if quest::session_active()
        && !is_remote_command(text)
        && let Some(target) = quest::REPLY.state().read().as_ref()
    {
        if target.session.is_empty()
            || atoms::ACTIVE_SESSION_ID.state().read().as_str() != target.session
            || atoms::BRIDGE_RESET_COUNTER.get() != target.epoch
            || atoms::ACTIVE_EXECUTION_CWD.state().read().is_none()
        {
            return Some(CommitBlock::QuestReadOnly);
        }
        let unavailable = if steer_state::is_enabled() {
            steer_state::STEER_TX.get().is_none_or(|tx| tx.is_closed())
        } else {
            SUBMIT_TX.get().is_none_or(|tx| tx.is_closed())
        };
        if unavailable {
            return Some(CommitBlock::QuestUnavailable);
        }
    }
    // 满载时在 take_text 和附件转移之前阻断，不能挤掉先前已排队的追问。
    if quest_buffer_full(ACP_STATE.state().read().is_loading) {
        return Some(CommitBlock::QuestBufferFull);
    }
    if !crate::kit::atoms::PENDING_PLUGIN_SELECTIONS
        .state()
        .read()
        .is_empty()
        && !crate::kit::steer_state::supports_plugin_selections()
    {
        return Some(CommitBlock::PluginSelectionUnavailable);
    }
    None
}

pub(super) fn handle_commit_block(blocked: CommitBlock, text: &str) {
    match blocked {
        CommitBlock::RemoteCommand => {
            show_submit_blocked_notification(
                &crate::kit::submit_request::SubmitRequest::AgentText {
                    text: text.to_owned(),
                    attachments: Vec::new(),
                    plugin_selections: Vec::new(),
                    quest: None,
                },
            );
        }
        CommitBlock::PluginSelectionUnavailable => {
            notify_block("submit-plugin-selection-unavailable")
        }
        CommitBlock::QuestBufferFull => notify_block("quest-queue-full"),
        CommitBlock::QuestReadOnly => notify_block("quest-read-only"),
        CommitBlock::QuestUnavailable => notify_block("steer-input-rejected"),
    }
}

fn notify_block(key: &str) {
    *crate::kit::atoms::NOTIFICATION.state().write() = Some(crate::kit::atoms::Notification {
        message: i18n::tr(key),
        until: peri_time::monotonic_now() + std::time::Duration::from_secs(3),
    });
    crate::kit::atoms::RENDER_HEARTBEAT
        .set(crate::kit::atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
}

pub(super) fn show_submit_blocked_notification(request: &SubmitRequest) {
    let message = match request {
        SubmitRequest::SessionControl(_)
        | SubmitRequest::ViewAction(_)
        | SubmitRequest::AgentText { .. } => i18n::tr("submit-blocked"),
        _ => return,
    };
    *crate::kit::atoms::NOTIFICATION.state().write() = Some(crate::kit::atoms::Notification {
        message,
        until: peri_time::monotonic_now() + std::time::Duration::from_secs(3),
    });
    crate::kit::atoms::RENDER_HEARTBEAT
        .set(crate::kit::atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
}

#[must_use]
pub(crate) fn is_remote_command(text: &str) -> bool {
    let Some(name) = text
        .split_whitespace()
        .next()
        .and_then(|token| token.strip_prefix('/'))
    else {
        return false;
    };
    crate::kit::atoms::AVAILABLE_SLASH_COMMANDS
        .state()
        .read()
        .iter()
        .any(|entry| {
            name == entry.fullname
                || entry.aliases.iter().any(|alias| name == alias)
                || (entry.level == 1 && name.strip_prefix("core:") == Some(entry.fullname.as_str()))
        })
}

/// 发送本地 user bubble 事件（`LocalUserBubble`）到 acp_bridge。
///
/// `attachments` 只用于消息区的附件记录（图片序号 + 大小），不改变上行内容——
/// 上行载荷仍由 [`SubmitRequest::AgentText`] 携带。
///
/// pub(crate)：非 loading 提交路径与 `acp_events::render::drain_input_buffer`
/// （Slice 3 D4）共用——drain 排队项时镜像非 loading 路径，先本地气泡再提交。
pub(crate) fn send_local_user_bubble(
    text: &str,
    attachments: &[crate::kit::atoms::PendingAttachment],
) {
    use crate::kit::acp_types::AcpEventData;
    // 未判定模式下的实时气泡不参与历史推断，避免首请求提前固定 beta。
    crate::kit::quest::note_live_submission(text);
    // 气泡一旦出现，图片就应该能画：载荷在此刻登记进上传仓库（视图模型只留摘要）。
    crate::kit::steer_state::retain_attachment_uploads(attachments);
    if let Some(tx) = local_event_tx() {
        let _ = tx.send(AcpEventWithEpoch {
            child_origin: None,
            view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
            event: AcpEventData::LocalUserBubble {
                text: text.to_string(),
                attachments: crate::kit::steer_state::attachment_displays(attachments),
            },
            active_session_id: String::new(),
        });
    }
}

/// 退出 history 浏览模式（如果当前正在浏览）。
///
/// 任何改变编辑文本的 handler 都应在写入前调用：保留当前编辑内容作为新草稿，
/// 但清掉浏览指针，避免下一次 history_up 复用陈旧的浏览位置。
/// 非历史模式下调用为 no-op。
pub(super) fn exit_history_mode_if_active() {
    use crate::kit::atoms::INPUT_HISTORY_CURSOR;
    if INPUT_HISTORY_CURSOR.state().read().index().is_some() {
        crate::kit::input_history::reset_history_cursor();
    }
}

#[cfg(test)]
#[path = "submit_test.rs"]
mod tests;

// dirs::home_dir() 在 Windows 走 profile API 而不读取 HOME，这些用例依赖临时 HOME 隔离 marker。
#[cfg(all(test, unix))]
#[path = "quest_submit_test.rs"]
mod quest_tests;
