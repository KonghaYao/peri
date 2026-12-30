//! ratatui-kit ConfirmPopup component.
//!
//! 确认弹窗：从 `CONFIRM_PAYLOAD` atom 读取确认信息（title / message / details / pending_action），
//! Enter 执行确认，Esc 取消关闭。
//!
//! 「所见即所确认」：渲染帧把 payload 的版本与动作快照进事件闭包，确认时只有当前
//! payload 版本与快照一致才执行；两者之间 payload 被其它发布点替换则拒绝执行并提示，
//! 用户不会执行到自己没看到的动作。
use std::time::Duration;

use ratatui_kit::crossterm::event::Event;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::style::Stylize;
use ratatui_kit::ratatui::text::Line;

use crate::i18n;
use crate::kit::ask_user_action::AskUserResponseAction;

use peri_tui_components::dialog::Dialog;
use peri_tui_components::overlay::{
    ActionLayout, ActionPopup, OverlayAction, OverlayFrame, actions,
};

use peri_theme::atoms::THEME_ATOM;

/// 渲染某帧时锁定的确认目标：该帧展示的 payload 版本 + 动作。
///
/// 事件闭包随渲染帧重建，闭包持有的是「用户这一帧看到的」内容；确认时用版本校验
/// 它仍是当前 payload，从而把「用户看到的动作」与「执行的动作」绑在一起。
#[derive(Debug, Clone)]
pub(crate) struct RenderedConfirm {
    version: u64,
    action: ConfirmAction,
    buttons: Option<ActionLayout>,
}

impl RenderedConfirm {
    #[must_use]
    fn from_payload(payload: &ConfirmPayload, buttons: Option<ActionLayout>) -> Self {
        Self {
            version: payload.version,
            action: payload.pending_action.clone(),
            buttons,
        }
    }
}

/// 确认键（Enter / 鼠标点击）的判定结果。
#[derive(Debug)]
enum ConfirmOutcome {
    /// 版本一致：该动作就是用户看到的动作。
    Execute(ConfirmAction),
    /// 版本不一致：用户看到的 payload 已被替换，本次确认作废。
    Superseded,
    /// 当前无 payload：没有动作可执行。
    Empty,
}

/// 校验「渲染帧看到的 payload 版本」与「当前 payload 版本」是否一致。
fn resolve_confirm(
    rendered: Option<&RenderedConfirm>,
    current: Option<&ConfirmPayload>,
) -> ConfirmOutcome {
    match (rendered, current) {
        (Some(seen), Some(payload)) if payload.version == seen.version => {
            ConfirmOutcome::Execute(seen.action.clone())
        }
        // 有快照但已换人或已清空 → 用户看到的确认已失效。
        (Some(_), Some(_)) => ConfirmOutcome::Superseded,
        (Some(_), None) => ConfirmOutcome::Empty,
        // 渲染帧是空态（用户没看到任何动作），此后才出现的 payload 同样不算数。
        (None, Some(_)) => ConfirmOutcome::Superseded,
        (None, None) => ConfirmOutcome::Empty,
    }
}

/// 提示「确认内容已被替换」——本次确认作废，必须让用户看到，不能静默执行旧动作。
fn notify_superseded() {
    *NOTIFICATION.state().write() = Some(Notification {
        message: i18n::tr("popup-confirm-superseded"),
        until: peri_time::monotonic_now() + Duration::from_secs(2),
    });
}

/// 确认执行：版本一致才执行动作并关闭弹窗；被替换则保留弹窗并提示，等下一帧重新确认。
fn confirm(rendered: Option<&RenderedConfirm>) -> EventResult {
    let payload_atom = CONFIRM_PAYLOAD.state();
    let outcome = {
        let current = payload_atom.read();
        resolve_confirm(rendered, current.as_ref())
    };
    match outcome {
        ConfirmOutcome::Execute(action) => {
            // 先关闭当前确认，再入队；消费者可能立即发布下一次确认。
            *CONFIRM_PAYLOAD.state().write() = None;
            crate::kit::popup_overlay::close_popup();
            execute_confirm_action(&action, |action| {
                if let Some(tx) = ASK_USER_RESPONSE_TX.get() {
                    let _ = tx.send(action);
                }
            });
        }
        // 不执行、不关闭：下一帧渲染新 payload，用户可对新内容再确认。
        ConfirmOutcome::Superseded => notify_superseded(),
        ConfirmOutcome::Empty => {
            *CONFIRM_PAYLOAD.state().write() = None;
            crate::kit::popup_overlay::close_popup();
        }
    }
    EventResult::Consumed
}

/// 确认弹窗事件判定——组件只做注册；渲染快照由调用方按帧注入（测试直接投喂）。
fn handle_confirm_event(
    event: &Event,
    rendered: Option<&RenderedConfirm>,
    area: Option<Rect>,
) -> EventResult {
    let dialog = Dialog::for_frame(area);
    match dialog.decision(event, rendered.and_then(|frame| frame.buttons)) {
        Some(OverlayAction::Confirm) => confirm(rendered),
        Some(OverlayAction::Back) => dismiss(),
        None if dialog.owns_click(event) => EventResult::Consumed,
        None => EventResult::Ignored,
    }
}

/// 返回继续作答：清空待确认项并关闭弹窗。
fn dismiss() -> EventResult {
    *CONFIRM_PAYLOAD.state().write() = None;
    crate::kit::popup_overlay::close_popup();
    EventResult::Consumed
}

#[component]
pub fn ConfirmPopup(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let payload_store = hooks.use_atom(&CONFIRM_PAYLOAD);
    let payload = payload_store.read().clone();
    let _ = payload_store;

    // 宿主在定位本帧弹窗时同步登记边界，包括首次绘制和终端缩放。
    let area = *atoms::POPUP_AREA.state().read();
    let _ = hooks.use_atom(&LANG_VERSION);
    let scroll = super::use_popup_scroll(&mut hooks, payload.as_ref().map(|p| p.version));
    let guard = theme_def.read();
    let popup_tokens = &guard.component.popup;
    let semantic = &guard.semantic;
    let action_row = payload.as_ref().map(|_| {
        actions(
            &i18n::tr("popup-confirm-btn-confirm"),
            &i18n::tr("popup-confirm-btn-back"),
            &guard,
        )
    });
    let buttons = action_row
        .as_ref()
        .and_then(|row| area.map(|area| row.layout(area)));
    let rendered = payload
        .as_ref()
        .map(|p| RenderedConfirm::from_payload(p, buttons));

    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::High,
        EventOptions { hit_test: true },
        move |event| handle_confirm_event(&event, rendered.as_ref(), area),
    );

    let mut lines: Vec<Line<'_>> = Vec::new();

    match &payload {
        None => {
            lines.push(
                Line::from(i18n::tr("popup-confirm-empty"))
                    .fg(semantic.text.muted)
                    .italic(),
            );
            lines.push(Line::from(""));
            lines.push(Line::from(i18n::tr("common-esc-close")).fg(semantic.text.dim));
        }
        Some(p) => {
            lines.push(
                Line::from(p.title.clone())
                    .fg(popup_tokens.action_primary)
                    .bold(),
            );
            lines.push(Line::from(""));
            lines.push(Line::from(p.message.clone()).fg(semantic.text.primary));
            for detail in &p.details {
                lines.push(Line::from(detail.clone()).fg(semantic.text.muted));
            }
        }
    }

    let frame = OverlayFrame::themed(i18n::tr("popup-confirm-title"), &guard);
    super::action_popup(
        ActionPopup {
            scrollbar: peri_tui_components::scrollbar::ScrollbarStyles::from_theme(&guard),
            frame,
            body: lines,
            buttons: action_row,
            hint: None,
        },
        scroll,
    )
}
pub(crate) fn execute_confirm_action(
    action: &ConfirmAction,
    mut send_ask_user: impl FnMut(AskUserResponseAction),
) {
    match action {
        ConfirmAction::ThreadSwitch {
            target_id,
            source_identity,
        } => {
            if let Some(tx) = atoms::THREAD_LOAD_TX.get() {
                let _ = tx.send_confirmed(target_id.clone(), source_identity.clone());
            }
        }
        ConfirmAction::RejectAskUser {
            owner,
            request_id_json,
        } => {
            send_ask_user(AskUserResponseAction::Reject {
                owner: owner.clone(),
                request_id_str: request_id_json.clone(),
            });
            crate::kit::panel_registry::close_ask_user_panel_for_owner(owner);
        }
    }
}

#[cfg(test)]
#[path = "confirm_popup_test.rs"]
mod tests;

use crate::kit::atoms::ASK_USER_RESPONSE_TX;

use crate::kit::atoms::CONFIRM_PAYLOAD;

use crate::kit::atoms::ConfirmAction;

use crate::kit::atoms::ConfirmPayload;

use crate::kit::atoms::LANG_VERSION;

use crate::kit::atoms::NOTIFICATION;

use crate::kit::atoms;
use crate::kit::atoms::Notification;
