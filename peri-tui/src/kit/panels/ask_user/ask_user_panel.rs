//! ratatui-kit AskUserPanel component.
//!
//! 用户问答面板——当 agent 调用 AskUserQuestion 工具时，自动作为 Panel 内联渲染
//! 在 MessageArea 和 InputArea 之间（替代弹窗形式）。
//!
//! 面板逻辑沿用列表导航（Tab 切换问题、↑/↓ 移动高亮）与提交/拒绝路径，
//! 通过 panel_shell! 渲染。

use super::form;
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::choice::ChoiceKind;
use peri_tui_components::textarea::{TextAreaRenderOptions, TextAreaStyles};
use std::ops::Range;

use crate::app::panel_types::PanelKind;

use crate::i18n;

use ratatui_kit::crossterm::event::Event;
use ratatui_kit::crossterm::event::KeyEventKind;
use ratatui_kit::crossterm::event::MouseButton;
use ratatui_kit::crossterm::event::MouseEventKind;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::style::Modifier;
use ratatui_kit::ratatui::style::Stylize;
use ratatui_kit::ratatui::text::Line;

use crate::kit::acp_types::PendingInteraction;
use crate::kit::ask_user_action::AskUserResponseAction;

use crate::kit::panel_registry;
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::panel_mouse::AreaTracker;
use unicode_width::UnicodeWidthChar;
use unicode_width::UnicodeWidthStr;

/// 自定义文本输入的视口行数上限
pub(super) const TYPING_VIEWPORT_ROWS: usize = 3;

use form::{FormOutcome, FormState};

/// The scroll owner stays with the panel; reset it only alongside a new form owner.
pub(super) fn reset_for_owner_change(
    form: &mut FormState,
    interaction: Option<&PendingInteraction<AskUser>>,
    scroll: &mut ScrollViewState,
) -> bool {
    if !form.reset_for_owner_change(interaction) {
        return false;
    }
    *scroll = ScrollViewState::default();
    true
}

#[component]
pub fn AskUserPanel(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let pending_store = hooks.use_atom(&ASK_USER_PENDING);
    // 外部滚动状态——面板滚轮仲裁（panel_scroll.rs）驱动，统一 3 行/格
    let sv = hooks.use_state(ScrollViewState::default);
    let interaction = pending_store.read().clone();
    let _ = pending_store;
    let _ = hooks.use_atom(&LANG_VERSION);
    // 动态换行宽度：跟随终端实际宽度，避免宽终端下内容被压缩在 80 列内
    let (term_w, _) = hooks.use_terminal_size();
    let wrap_width = if term_w > 0 {
        (term_w as usize).saturating_sub(2).max(40)
    } else {
        80
    };

    let form = hooks.use_state(FormState::default);
    // Derived local state is reset without publishing from render.
    reset_for_owner_change(
        &mut form.write_no_update(),
        interaction.as_ref(),
        &mut sv.write_no_update(),
    );

    // 面板绘制区域（上一帧）——鼠标点击行号反推
    let previous_size = hooks.use_previous_size();
    let area;
    {
        let tracker = hooks.use_hook(AreaTracker::new);
        area = tracker.rect;
    }

    let (lines, hits) = build_lines(
        interaction.as_ref().map(|snapshot| &snapshot.payload),
        &form.read(),
        &theme_def.read(),
        wrap_width,
    );

    // ── 事件处理 ────────────────────────────────────────────────────────────
    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::High,
        EventOptions { hit_test: true },
        move |event| {
            // 鼠标：区域内左键点击 = 激活对应行（选项=选中，自定义输入=进入 typing）。
            // 命中范围来自绘制时的折行结果，包含说明行和自定义答案。
            if let Event::Mouse(mouse) = event {
                if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                    return EventResult::Ignored;
                }
                let Some(area) = area else {
                    return EventResult::Ignored;
                };
                // 如果当前有 popup 打开（如确认弹窗），让 popup 的 handler 处理事件
                if crate::kit::atoms::POPUP_KIND.state().read().is_some() {
                    return EventResult::Ignored;
                }
                // 顶部/底部边框行与滚动条列不命中
                let row = mouse.row;
                if row <= area.y || row >= area.bottom().saturating_sub(1) {
                    return EventResult::Consumed;
                }
                if peri_tui_components::panel_mouse::is_scrollbar_column(&mouse, area) {
                    return EventResult::Consumed;
                }
                // Typing 模式：点击仅消费（光标定位不在本次范围）
                if form.read().is_typing {
                    return EventResult::Consumed;
                }
                let visual = row - area.y - 1;
                let hit = hits.at(visual, sv.read().offset().y);
                match hit {
                    Some(AskHit::Preset(index)) => {
                        form.write()
                            .toggle_option(hits.question, index, hits.multi_select);
                    }
                    Some(AskHit::Custom) => form.write().begin_custom_input(hits.question),
                    Some(action @ (AskHit::Cancel | AskHit::Reject)) => {
                        if let Some(snapshot) = interaction.as_ref() {
                            if let Some(tx) = ASK_USER_RESPONSE_TX.get() {
                                let owner = snapshot.owner.clone();
                                let request_id_str = snapshot.request_id_json.clone();
                                let response = if action == AskHit::Cancel {
                                    AskUserResponseAction::Cancel {
                                        owner,
                                        request_id_str,
                                    }
                                } else {
                                    AskUserResponseAction::Reject {
                                        owner,
                                        request_id_str,
                                    }
                                };
                                let _ = tx.send(response);
                            }
                            panel_registry::close_ask_user_panel_for_owner(&snapshot.owner);
                        }
                    }
                    None => {}
                }
                // 区域内点击（未命中行）也消费，防止穿透
                return EventResult::Consumed;
            }
            let Event::Key(key) = event else {
                return EventResult::Ignored;
            };
            if key.kind != KeyEventKind::Press {
                return EventResult::Ignored;
            }

            // 如果当前有 popup 打开（如确认弹窗），让 popup 的 handler 处理事件
            if crate::kit::atoms::POPUP_KIND.state().read().is_some() {
                return EventResult::Ignored;
            }

            let pending = interaction.as_ref().map(|snapshot| &snapshot.payload);
            if !form.read().accepts_key(&key, pending) {
                return EventResult::Ignored;
            }
            let outcome = form.write().handle_key(&key, pending, wrap_width);
            match outcome {
                FormOutcome::Ignored => EventResult::Ignored,
                FormOutcome::Consumed => EventResult::Consumed,
                FormOutcome::Submit(answers) => {
                    if let Some(snapshot) = interaction.as_ref()
                        && let Some(tx) = ASK_USER_RESPONSE_TX.get()
                    {
                        let open_url = match snapshot.payload.elicitation.as_ref() {
                            Some(peri_acp_types::event_data::ElicitationPresentation::Url {
                                url,
                                ..
                            }) => Some(url.clone()),
                            _ => None,
                        };
                        let _ = tx.send(AskUserResponseAction::Submit {
                            owner: snapshot.owner.clone(),
                            request_id_str: snapshot.request_id_json.clone(),
                            answers,
                            first_question_id: snapshot
                                .payload
                                .questions
                                .first()
                                .map(|q| q.id.clone()),
                            open_url,
                        });
                        panel_registry::close_ask_user_panel_for_owner(&snapshot.owner);
                    }
                    EventResult::Consumed
                }
                FormOutcome::RequestCancel => {
                    // ESC requests confirmation; the popup retains the request owner.
                    let Some(snapshot) = interaction.as_ref() else {
                        return EventResult::Consumed;
                    };
                    let payload = crate::kit::atoms::ConfirmPayload::new(
                        i18n::tr("popup-confirm-reject-title"),
                        i18n::tr("popup-confirm-reject-message"),
                        vec![],
                        crate::kit::atoms::ConfirmAction::RejectAskUser {
                            owner: snapshot.owner.clone(),
                            request_id_json: snapshot.request_id_json.clone(),
                        },
                    );
                    *crate::kit::atoms::CONFIRM_PAYLOAD.state().write() = Some(payload);
                    crate::kit::popup_overlay::open_popup(crate::kit::atoms::PopupKind::Confirm);
                    EventResult::Consumed
                }
            }
        },
    );

    // 面板滚轮仲裁注册（每帧覆盖写入，area 用上一帧组件区域）
    crate::kit::panel_scroll::register_panel_scroll(PanelKind::AskUser, previous_size, sv);

    // Text alone fills the viewport, so the scroll view would never see
    // overflow. Use the same wrapped rows that produced the hit ranges.
    let content_height = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    panel_shell!(PanelKind::AskUser, {
        element!(
            ScrollView(
                scrollbars: panel_registry::clean_scrollbars(),
                state: Some(sv),
                width: Constraint::Fill(1),
                height: Constraint::Fill(1),
            ) {
                View(height: Constraint::Length(content_height), width: Constraint::Fill(1)) {
                    Text(text: ratatui_kit::ratatui::text::Text::from(lines))
                }
            }
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AskHit {
    Preset(usize),
    Custom,
    Cancel,
    Reject,
}

#[derive(Default)]
pub(super) struct FormHits {
    question: usize,
    multi_select: bool,
    rows: Vec<(Range<usize>, AskHit)>,
}

impl FormHits {
    pub(super) fn at(&self, visual_row: u16, scroll: u16) -> Option<AskHit> {
        let row = usize::from(visual_row) + usize::from(scroll);
        self.rows
            .iter()
            .find_map(|(range, hit)| range.contains(&row).then_some(*hit))
    }
}

/// Keep one hit range per choice, independent of the number of wrapped lines.
pub(super) fn build_lines(
    pending: Option<&AskUser>,
    form_read: &FormState,
    guard: &ThemeDefinition,
    wrap_width: usize,
) -> (Vec<Line<'static>>, FormHits) {
    let mut hits = FormHits::default();
    let popup_tokens = &guard.component.popup;
    let semantic = &guard.semantic;
    let mut lines: Vec<Line<'_>> = Vec::new();

    match pending {
        None => {
            lines.push(Line::from(""));
            lines.push(
                Line::from(i18n::tr("panel-ask-user-empty"))
                    .fg(semantic.text.muted)
                    .italic(),
            );
        }
        Some(au) if au.questions.is_empty() => {
            lines.push(Line::from(""));
            lines
                .push(Line::from(i18n::tr("panel-ask-user-malformed")).fg(semantic.status.warning));
        }
        Some(au) => {
            let focused_idx = (form_read.focused).min(au.questions.len() - 1);
            let answers_read = &form_read.answers;
            let typing = form_read.is_typing;

            // 外部 MCP 来源/URL 确认：先展示 server 与目标域名，再展示字段。
            if let Some(elicitation) = &au.elicitation {
                match elicitation {
                    peri_acp_types::event_data::ElicitationPresentation::Form { server, tool } => {
                        lines.push(Line::from(""));
                        lines.push(
                            Line::from(format!("  MCP {} · {}", server, tool))
                                .fg(semantic.text.dim),
                        );
                    }
                    peri_acp_types::event_data::ElicitationPresentation::Url {
                        server,
                        tool,
                        message,
                        url,
                        ..
                    } => {
                        lines.push(Line::from(""));
                        lines.push(
                            Line::from(format!("  MCP {} · {}", server, tool))
                                .fg(semantic.text.dim),
                        );
                        lines.push(
                            Line::from(format!("  {}", i18n::tr("panel-ask-user-url-title")))
                                .fg(semantic.status.warning)
                                .add_modifier(Modifier::BOLD),
                        );
                        if !message.is_empty() {
                            for wrapped in wrap_text(&format!("  {message}"), wrap_width) {
                                lines.push(Line::from(wrapped).fg(semantic.text.primary));
                            }
                        }
                        lines.push(
                            Line::from(format!(
                                "  {}: {}",
                                i18n::tr("panel-ask-user-url-host"),
                                url_host(url)
                            ))
                            .fg(popup_tokens.action_primary)
                            .add_modifier(Modifier::BOLD),
                        );
                        lines.push(
                            Line::from(format!("  {}", displayable_url(url))).fg(semantic.text.dim),
                        );
                    }
                }
            }

            // 与其他面板共用选中底色，已回答标记仍由表单提供。
            lines.push(Line::from(""));
            let tabs = peri_tui_components::tabs::TabStyles::panel(guard);
            let tab_spans: Vec<ratatui::text::Span> = au
                .questions
                .iter()
                .enumerate()
                .flat_map(|(i, q)| {
                    let answered = answers_read.get(i).map(|v| !v.is_empty()).unwrap_or(false)
                        || form_read
                            .custom_answers
                            .get(i)
                            .map(|ca| ca.is_some())
                            .unwrap_or(false);
                    let mark = if answered {
                        i18n::tr("panel-ask-user-answered-mark")
                    } else {
                        String::new()
                    };
                    let tab_key = format!("{}{}", q.header, mark);
                    let styled = tabs.chip(&tab_key, i == focused_idx);
                    vec![styled, ratatui::text::Span::from(" ")]
                })
                .collect();
            lines.push(Line::from(tab_spans));
            lines.push(Line::from("─".repeat(wrap_width)).fg(semantic.border.default));

            if let Some(q) = au.questions.get(focused_idx) {
                lines.push(Line::from(""));
                let question_text = if q.question.is_empty() {
                    q.header.clone()
                } else {
                    format!("  {}", q.question)
                };
                for wrapped in wrap_text(&question_text, wrap_width) {
                    lines.push(Line::from(wrapped).fg(semantic.text.primary));
                }
                lines.push(Line::from(""));

                let has_custom_answer_current = form_read
                    .custom_answers
                    .get(focused_idx)
                    .map(|ca| ca.is_some())
                    .unwrap_or(false);

                // 问答允许取消单选，并按点击次序提交多选。只借用标准选项外观。
                hits.question = focused_idx;
                hits.multi_select = q.multi_select;
                let kind = if q.multi_select {
                    ChoiceKind::CheckboxGroup
                } else {
                    ChoiceKind::RadioGroup
                };
                let selected_indices = answers_read.get(focused_idx);
                let fopt = form_read.focused_option;
                let options = peri_tui_components::list::ListRowStyles::panel(guard);
                for (index, opt) in q.options.iter().enumerate() {
                    let start = lines.len();
                    let selected = !typing
                        && !has_custom_answer_current
                        && selected_indices.is_some_and(|selected| selected.contains(&index));
                    let focused = !typing && index == fopt;
                    let style = options.choice(selected, focused);
                    let cursor = options.row(focused).compact_prefix();
                    let label = format!("{cursor}{}{}", kind.prefix(selected), opt.label);
                    for wrapped in wrap_text(&label, wrap_width) {
                        lines.push(Line::from(wrapped).style(style));
                    }
                    if !opt.description.is_empty() {
                        for wrapped in wrap_text(&format!("    {}", opt.description), wrap_width) {
                            lines.push(Line::from(wrapped).fg(semantic.text.dim));
                        }
                    }
                    hits.rows.push((start..lines.len(), AskHit::Preset(index)));
                }

                // ── 自定义输入入口（MCP 布尔/枚举字段不提供自由文本） ──
                if q.allows_custom_text() {
                    let start = lines.len();
                    let custom_option_index = q.options.len();
                    let is_custom_focused = !typing && fopt == custom_option_index;
                    let cursor = options.row(is_custom_focused).compact_prefix();

                    if typing {
                        // Typing 模式：使用 TextArea 渲染
                        let st_read = &form_read.typing_state;
                        let wrap = peri_tui_components::textarea::wrap_text(
                            &st_read.text,
                            st_read.cursor,
                            wrap_width,
                        );
                        let total_rows = wrap.total_visual_rows.max(1);
                        let viewport = total_rows.min(TYPING_VIEWPORT_ROWS);

                        let typed_lines =
                            peri_tui_components::textarea::render_multiline_with_cursor(
                                TextAreaRenderOptions {
                                    text: &st_read.text,
                                    cursor: st_read.cursor,
                                    selection_range: None,
                                    placeholder: Some(&i18n::tr("ask-user-placeholder")),
                                    styles: TextAreaStyles::from_theme(guard),
                                    max_width: wrap_width,
                                    viewport_height: viewport,
                                    show_cursor: true,
                                },
                            );
                        for line in typed_lines {
                            // 保留 textarea 返回的 Span 级样式（含光标高亮），仅前置缩进
                            let indent = ratatui::text::Span::from("    ");
                            let mut spans = vec![indent];
                            spans.extend(line.spans.iter().cloned());
                            lines.push(Line::from(spans));
                        }
                    } else if has_custom_answer_current {
                        // 已有自定义答案：显示为选中状态
                        let existing = form_read
                            .custom_answers
                            .get(focused_idx)
                            .cloned()
                            .flatten()
                            .unwrap_or_default();
                        let prefix = format!("{cursor}  {}", kind.prefix(true));
                        let custom_style = options.choice(true, is_custom_focused);
                        let indent = " ".repeat(prefix.width());
                        for (line, wrapped) in
                            wrap_text(&existing, wrap_width.saturating_sub(prefix.width()))
                                .into_iter()
                                .enumerate()
                        {
                            let prefix = if line == 0 { &prefix } else { &indent };
                            lines
                                .push(Line::from(format!("{prefix}{wrapped}")).style(custom_style));
                        }
                    } else {
                        // 未输入：显示占位提示
                        let custom_style = if is_custom_focused {
                            options.choice(false, true)
                        } else {
                            options.row(false).detail
                        };
                        lines.push(
                            Line::from(format!("{cursor}  {}", i18n::tr("ask-user-placeholder")))
                                .style(custom_style),
                        );
                    }
                    hits.rows.push((start..lines.len(), AskHit::Custom));
                }

                if q.options.is_empty() && q.allows_custom_text() {
                    lines.push(
                        Line::from(i18n::tr("panel-ask-user-no-options")).fg(semantic.text.dim),
                    );
                }
            }

            // 外部 MCP elicitation：保留明确的取消与拒绝操作（Esc 仍走 decline 确认）。
            if au.elicitation.is_some() {
                lines.push(Line::from(""));
                hits.rows
                    .push((lines.len()..lines.len() + 1, AskHit::Cancel));
                lines.push(
                    Line::from(format!("  [{}]", i18n::tr("panel-ask-user-cancel")))
                        .fg(semantic.status.warning)
                        .add_modifier(Modifier::BOLD),
                );
                hits.rows
                    .push((lines.len()..lines.len() + 1, AskHit::Reject));
                lines.push(
                    Line::from(format!("  [{}]", i18n::tr("panel-ask-user-decline")))
                        .fg(semantic.status.warning)
                        .add_modifier(Modifier::BOLD),
                );
            }

            lines.push(Line::from(""));
            // 提示行：根据当前模式选择文本
            if typing {
                lines
                    .push(Line::from(i18n::tr("panel-ask-user-hint-typing")).fg(semantic.text.dim));
            } else {
                let is_multi_select = au
                    .questions
                    .get(focused_idx)
                    .map(|q| q.multi_select)
                    .unwrap_or(false);
                if au.questions.len() > 1 {
                    let all_answered = answers_read.iter().enumerate().all(|(i, a)| {
                        !a.is_empty()
                            || form_read
                                .custom_answers
                                .get(i)
                                .map(|ca| ca.is_some())
                                .unwrap_or(false)
                            || au
                                .questions
                                .get(i)
                                .map(|q| q.options.is_empty())
                                .unwrap_or(true)
                    });
                    let key = if all_answered {
                        if is_multi_select {
                            "panel-ask-user-hint-tab-multi-select-answered"
                        } else {
                            "panel-ask-user-hint-tab-multi-answered"
                        }
                    } else {
                        if is_multi_select {
                            "panel-ask-user-hint-tab-multi-select-unanswered"
                        } else {
                            "panel-ask-user-hint-tab-multi-unanswered"
                        }
                    };
                    lines.push(Line::from(i18n::tr(key)).fg(semantic.text.dim));
                } else {
                    let is_answered = answers_read.first().map(|v| !v.is_empty()).unwrap_or(false)
                        || form_read
                            .custom_answers
                            .first()
                            .map(|ca| ca.is_some())
                            .unwrap_or(false)
                        || au
                            .questions
                            .first()
                            .map(|q| q.options.is_empty())
                            .unwrap_or(true);
                    let key = if is_answered {
                        if is_multi_select {
                            "panel-ask-user-hint-single-multi-select-answered"
                        } else {
                            "panel-ask-user-hint-single-answered"
                        }
                    } else {
                        if is_multi_select {
                            "panel-ask-user-hint-single-multi-select-unanswered"
                        } else {
                            "panel-ask-user-hint-single-unanswered"
                        }
                    };
                    lines.push(Line::from(i18n::tr(key)).fg(semantic.text.dim));
                }
            }
        }
    }

    (lines, hits)
}

/// CJK 安全的文本折行：按 max_width 列宽拆分文本为多行。
/// 优先在空白字符处断行，其次在字符边界处断开。
pub(super) fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![text.to_string()];
    }
    if text.width() <= max_width {
        return vec![text.to_string()];
    }
    let mut lines = Vec::new();
    let mut byte_pos = 0;
    while byte_pos < text.len() {
        let mut cur_width = 0usize;
        let mut content_end = byte_pos;
        for (i, c) in text[byte_pos..].char_indices() {
            let cw = c.width().unwrap_or(0);
            if content_end > byte_pos && cur_width + cw > max_width {
                break;
            }
            cur_width += cw;
            content_end = byte_pos + i + c.len_utf8();
        }
        // 优先在空白字符处断行
        let mut break_at = content_end;
        {
            let iteration_items = text[byte_pos..content_end].char_indices().rev();
            for (i, c) in iteration_items {
                if c.is_whitespace() {
                    break_at = byte_pos + i;
                    break;
                }
            }
        }
        if break_at <= byte_pos {
            break_at = content_end;
        }
        let segment = text[byte_pos..break_at].trim();
        if !segment.is_empty() {
            lines.push(segment.to_string());
        }
        byte_pos = break_at;
        // 跳过连续空白
        while byte_pos < text.len()
            && text[byte_pos..]
                .chars()
                .next()
                .map(|c| c.is_whitespace())
                .unwrap_or(false)
        {
            byte_pos += text[byte_pos..]
                .chars()
                .next()
                .map(|c| c.len_utf8())
                .unwrap_or(0);
        }
    }
    if lines.is_empty() {
        vec![text.to_string()]
    } else {
        lines
    }
}

use peri_acp_types::event_data::AskUser;

use crate::kit::atoms::ASK_USER_PENDING;

use crate::kit::atoms::ASK_USER_RESPONSE_TX;

use crate::kit::atoms::LANG_VERSION;

/// URL 的目标主机（用于用户确认域名；不解析 query）。
fn url_host(url: &str) -> String {
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme)
        .to_string()
}

/// 展示时不带 query/fragment：server 可能把一次性 token 放进 query，避免泄漏。
fn displayable_url(url: &str) -> String {
    url.split(['?', '#']).next().unwrap_or(url).to_string()
}
