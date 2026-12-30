//! ratatui-kit HitlPopup component.
//!
//! HITL (Human-in-the-Loop) 审批弹窗：从 `HITL_PENDING` atom 读取真实工具调用
//! 信息（tool_name + tool_input + batch），渲染待审批的具体内容。
//!
//! I21-A：替换原 mock_approval() 写死 "FileWrite" 假数据——现在 popup 展示
//! agent 实际触发的工具调用，用户能据此判断该不该授权。
//!
//! ## 用户路径
//!
//! - **Enter**：approve——从 composite 快照取 ID，经 `HITL_RESPONSE_TX` 发 `Approve`
//!   到 hitl_response_consumer，由其按 semantic owner 调用
//!   `client.respond_interaction(owner, selected/allow_once)`。
//! - **Esc**：reject——同样读 id 发 `Reject`（outcome=cancelled）。
//!
//! ## 事件优先级（H2 修复）
//!
//! HitlPopup 的 Enter/Esc handler 用 `EventPriority::High`，先于 `register_root_handlers`
//! 的 Normal Esc handler 执行（root handler 在 `FocusLayer::Popup` 时会直接 `close_popup`
//! 并 Consumed 截断）。High 优先级让 popup 有机会从 composite 快照发响应；
//! Consumed 后 root handler 不再执行，避免 close 在 send 之前清空 id。
//! 其他 popup（AskUser/Rewind/OAuth）仍用 Normal，依赖 root handler 关闭。

use peri_tui_components::dialog::Dialog;
use peri_tui_components::overlay::{ActionLayout, ActionPopup, OverlayAction, actions};
use ratatui_kit::crossterm::event::Event;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::style::Stylize;
use ratatui_kit::ratatui::text::Line;

use crate::acp_client::InteractionOwner;
use crate::i18n;

use crate::kit::atoms::POPUP_AREA;
use crate::kit::hitl_response::HitlResponseAction;

use fluent_bundle::FluentValue;
use peri_theme::atoms::THEME_ATOM;
use tokio::sync::mpsc::UnboundedSender;

/// Route the displayed request only. A newer request may already own the popup.
fn handle_hitl_event(
    event: &Event,
    dialog: &Dialog,
    buttons: Option<ActionLayout>,
    displayed: Option<&(InteractionOwner, String)>,
    tx: Option<&UnboundedSender<HitlResponseAction>>,
) -> EventResult {
    let Some(action) = dialog.decision(event, buttons) else {
        return if dialog.owns_click(event) {
            EventResult::Consumed
        } else {
            EventResult::Ignored
        };
    };
    if let Some((owner, request_id)) = displayed
        && let Some(tx) = tx
    {
        let request_id_str = request_id.clone();
        let response = match action {
            OverlayAction::Confirm => HitlResponseAction::Approve {
                owner: owner.clone(),
                request_id_str,
            },
            OverlayAction::Back => HitlResponseAction::Reject {
                owner: owner.clone(),
                request_id_str,
            },
        };
        if tx.send(response).is_err() {
            tracing::warn!("HITL response channel closed before the decision could be queued");
        }
        crate::kit::popup_overlay::close_hitl_popup_for_owner(owner);
    }
    EventResult::Consumed
}

#[component]
pub fn HitlPopup(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let pending_store = hooks.use_atom(&HITL_PENDING);
    let pending = pending_store.read().clone();
    let _ = pending_store;

    let _ = hooks.use_atom(&LANG_VERSION);
    let scroll = super::use_popup_scroll(&mut hooks, pending.as_ref().map(|p| p.owner.clone()));
    let guard = theme_def.read();
    let action_row = pending.as_ref().map(|_| {
        actions(
            &i18n::tr("popup-confirm-btn-confirm"),
            &i18n::tr("popup-hitl-btn-close"),
            &guard,
        )
    });
    let area = *POPUP_AREA.state().read();
    let buttons = action_row
        .as_ref()
        .and_then(|row| area.map(|area| row.layout(area)));
    let dialog = Dialog::for_frame(area);
    // 事件快照只需要认领身份，无需复制整份工具输入。
    let displayed = pending
        .as_ref()
        .map(|p| (p.owner.clone(), p.request_id_json.clone()));

    // High 优先级：先于 register_root_handlers 的 Normal Esc handler 执行，
    // 避免 root close_popup 后 Consumed 截断本 handler（详见模块注释「事件优先级」）。
    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::High,
        EventOptions { hit_test: true },
        move |event| {
            handle_hitl_event(
                &event,
                &dialog,
                buttons,
                displayed.as_ref(),
                HITL_RESPONSE_TX.get(),
            )
        },
    );

    let popup_tokens = &guard.component.popup;
    let semantic = &guard.semantic;
    let mut lines: Vec<Line<'_>> = Vec::new();

    match &pending {
        None => {
            // 理论上不会渲染此分支——POPUP_KIND=Hitl 暗示 HITL_PENDING 已写入
            lines.push(
                Line::from(i18n::tr("popup-hitl-empty"))
                    .fg(semantic.text.muted)
                    .italic(),
            );
            lines.push(Line::from(""));
            lines.push(Line::from(i18n::tr("common-esc-close")).fg(semantic.text.dim));
        }
        Some(pending) => {
            let hp = &pending.payload;
            // 工具名行
            lines.push(
                Line::from(i18n::tr_args(
                    "popup-hitl-tool-label",
                    &[("name".to_string(), FluentValue::from(hp.tool_name.as_str()))],
                ))
                .fg(popup_tokens.action_primary)
                .bold(),
            );
            lines.push(Line::from(""));

            // tool_input 字段渲染——序列化为 pretty JSON 后按行展示
            // 限制前 8 个字段避免超长 input 撑爆 popup 高度
            let input_str = serde_json::to_string_pretty(&hp.tool_input)
                .unwrap_or_else(|_| i18n::tr("popup-hitl-non-serializable"));
            let char_count = input_str.chars().count();
            let max_chars = 400;
            let truncated_str: String = input_str.chars().take(max_chars).collect();
            let display_str = if char_count > max_chars {
                format!("{}...", truncated_str)
            } else {
                truncated_str
            };

            {
                let iteration_items = display_str.lines().take(8);
                for line in iteration_items {
                    lines.push(Line::from(format!("  {}", line)).fg(semantic.text.primary));
                }
            }
            if display_str.lines().count() > 8 || char_count > max_chars {
                lines.push(
                    Line::from(i18n::tr_args(
                        "popup-hitl-truncated-info",
                        &[("chars".to_string(), FluentValue::from(char_count as i64))],
                    ))
                    .fg(semantic.text.dim),
                );
            }

            // 批次附加工具（如有）
            if let Some(batch) = &hp.batch
                && !batch.is_empty()
            {
                lines.push(Line::from(""));
                lines.push(
                    Line::from(i18n::tr_args(
                        "popup-hitl-batch-header",
                        &[("more".to_string(), FluentValue::from(batch.len() as i64))],
                    ))
                    .fg(semantic.status.warning),
                );
                {
                    let iteration_items = batch.iter().take(4);
                    for tp in iteration_items {
                        lines.push(
                            Line::from(i18n::tr_args(
                                "popup-hitl-batch-item",
                                &[
                                    ("name".to_string(), FluentValue::from(tp.tool_name.as_str())),
                                    ("input".to_string(), FluentValue::from(tp.tool_id.as_str())),
                                ],
                            ))
                            .fg(semantic.text.muted),
                        );
                    }
                }
                if batch.len() > 4 {
                    lines.push(
                        Line::from(i18n::tr_args(
                            "popup-hitl-batch-more",
                            &[(
                                "count".to_string(),
                                FluentValue::from((batch.len() - 4) as i64),
                            )],
                        ))
                        .fg(semantic.text.dim),
                    );
                }
            }
        }
    }

    let frame = super::OverlayFrame::warning(i18n::tr("popup-hitl-title"), &guard);
    super::action_popup(
        ActionPopup {
            scrollbar: peri_tui_components::scrollbar::ScrollbarStyles::from_theme(&guard),
            frame,
            body: lines,
            buttons: action_row,
            hint: Some(Line::from(i18n::tr("popup-hitl-action-hint")).fg(semantic.text.muted)),
        },
        scroll,
    )
}

use crate::kit::atoms::HITL_PENDING;

use crate::kit::atoms::HITL_RESPONSE_TX;

use crate::kit::atoms::LANG_VERSION;

#[cfg(test)]
#[path = "hitl_popup_test.rs"]
mod tests;
