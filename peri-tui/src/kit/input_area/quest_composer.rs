//! Quest chooses a destination, not an input widget. Park complete drafts so
//! cursor, undo, attachments and plugin selections all follow their owner.
use super::{popup, submit};
use crate::i18n::tr;
use crate::kit::{atoms, focus_router, mouse_router, quest, steer_state};
use peri_acp_types::session::{PluginSelection, UserInput};
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::button::{
    ButtonChrome, ButtonSpec, ButtonState, ButtonTone, button_visual,
};
use peri_tui_components::history::HistoryCursor;
use peri_tui_components::markdown::sanitize_for_terminal;
use peri_tui_components::text::truncate_to_width;
use peri_tui_components::textarea::TextAreaState;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::{layout::Rect, style::Style, text::Line, widgets::Block};
use std::collections::VecDeque;
use std::mem;

#[derive(Default)]
struct Draft {
    editor: TextAreaState,
    history: HistoryCursor,
    attachments: Vec<atoms::PendingAttachment>,
    plugins: Vec<PluginSelection>,
}

impl Draft {
    fn is_empty(&self) -> bool {
        self.editor.is_empty() && self.attachments.is_empty() && self.plugins.is_empty()
    }

    fn recovered(input: UserInput) -> Self {
        let attachments = steer_state::attachments_from_content(&input.content);
        steer_state::retain_attachment_uploads(&attachments);
        let mut draft = Draft {
            attachments,
            plugins: input.plugin_selections,
            ..Default::default()
        };
        draft.editor.replace_all_no_undo(input.original_draft);
        draft
    }

    fn exchange(&mut self, editor: &mut TextAreaState) {
        mem::swap(editor, &mut self.editor);
        mem::swap(
            &mut *atoms::INPUT_HISTORY_CURSOR.state().write(),
            &mut self.history,
        );
        mem::swap(
            &mut *atoms::PENDING_ATTACHMENTS.state().write(),
            &mut self.attachments,
        );
        mem::swap(
            &mut *atoms::PENDING_PLUGIN_SELECTIONS.state().write(),
            &mut self.plugins,
        );
        clear_completions();
    }
}

fn clear_completions() {
    super::exit_entry_focus_on_edit();
    popup::reset_mention_popup();
    popup::reset_slash_popup();
    atoms::PREDICTION.set(atoms::PredictionState::default());
}

#[derive(Default)]
pub(super) struct Drafts {
    epoch: u64,
    pub(super) active: Option<quest::ReplyTarget>,
    normal: Draft,
    // Multiple takebacks for one task must not overwrite a newer draft.
    parked: VecDeque<(quest::Quote, Draft)>,
}

impl Drafts {
    fn publish(&self) {
        quest::DRAFTS.set(self.parked.iter().map(|(q, _)| q.id.clone()).collect());
    }

    fn switch(&mut self, editor: &mut TextAreaState, mut next: Option<quest::ReplyTarget>) {
        if self.active == next {
            return;
        }
        let mut draft = if let Some(target) = &mut next {
            let parked = self
                .parked
                .iter()
                .position(|(q, _)| q.id == target.quote.id)
                .and_then(|idx| self.parked.remove(idx));
            if let Some((quote, saved)) = parked {
                // Keep the quote that was visible when this draft was created.
                target.quote = quote;
                quest::REPLY.set(Some(target.clone()));
                saved
            } else {
                Draft::default()
            }
        } else {
            mem::take(&mut self.normal)
        };
        draft.exchange(editor);
        if let Some(previous) = self.active.take() {
            if !draft.is_empty() {
                self.parked.push_front((previous.quote, draft));
            }
        } else {
            self.normal = draft;
        }
        self.active = next;
        self.publish();
    }

    pub(super) fn normal_empty(&self, visible_empty: bool) -> bool {
        if self.active.is_some() {
            self.normal.is_empty()
        } else {
            visible_empty
        }
    }

    fn recover(
        &mut self,
        editor: &mut TextAreaState,
        quote: Option<quest::Quote>,
        mut draft: Draft,
    ) {
        if let Some(quote) = quote {
            if let Some(target) = &mut self.active
                && target.quote.id == quote.id
                && editor.is_empty()
                && atoms::PENDING_ATTACHMENTS.state().read().is_empty()
                && atoms::PENDING_PLUGIN_SELECTIONS.state().read().is_empty()
            {
                draft.exchange(editor);
                target.quote = quote;
                quest::REPLY.set(Some(target.clone()));
            } else {
                self.parked.push_back((quote, draft));
                self.publish();
            }
        } else if self.active.is_some() {
            self.normal = draft;
        } else {
            draft.exchange(editor);
        }
    }

    pub(super) fn recover_input(&mut self, editor: &mut TextAreaState, input: UserInput) {
        let wire = input.content.text_content();
        let quote = if quest::session_active() {
            quest::reply_quote(&wire)
        } else {
            None
        };
        if quote.is_none() {
            self.release_new_quest_for(&wire);
        }
        self.recover(editor, quote, Draft::recovered(input));
    }

    pub(super) fn rollback(&mut self, editor: &mut TextAreaState, wire: &str) {
        let text = submit::legacy_draft(wire).to_owned();
        if quest::session_active()
            && let Some(quote) = quest::reply_quote(wire)
        {
            let mut draft = Draft::default();
            draft.editor.replace_all_no_undo(text);
            self.recover(editor, Some(quote), draft);
        } else {
            if quest::session_active() {
                self.release_new_quest_for(wire);
            }
            if self.active.is_some() {
                self.normal.editor.replace_all_no_undo(text);
            } else {
                editor.replace_all_no_undo(text);
            }
        }
    }

    // A newly created Quest binds before delivery. If the same prompt comes
    // back (queue rejection/takeback/turn rollback), return to the normal
    // composer instead of leaving an invisible reply target behind.
    fn release_new_quest_for(&self, wire: &str) {
        let Some(active) = self.active.as_ref() else {
            return;
        };
        let Some((id, _)) = quest::parse_user(wire) else {
            return;
        };
        if active.quote.id == id && active.quote.answer.is_none() {
            quest::cancel_reply();
        }
    }
}

pub(super) fn mount(hooks: &mut Hooks, editor: State<TextAreaState>) -> State<Drafts> {
    let drafts = hooks.use_state(Drafts::default);
    let epoch = *hooks.use_atom(&atoms::BRIDGE_RESET_COUNTER).read();
    let _session_quest_mode = hooks.use_atom(&atoms::SESSION_QUEST_MODE);
    let target = hooks.use_atom(&quest::REPLY).read().clone();
    let switching = *hooks.use_atom(&quest::composer::SWITCHING).read();
    let pasting = *hooks.use_atom(&quest::composer::PASTING).read();
    let quest_mode = quest::session_active();
    hooks.use_effect(
        || {
            if pasting {
                return;
            }
            let mut slots = drafts.write_no_update();
            if !quest_mode {
                let has_quest_state = slots.active.is_some()
                    || !slots.parked.is_empty()
                    || quest::REPLY.state().read().is_some()
                    || !quest::DRAFTS.state().read().is_empty()
                    || *quest::REPLY_SENT.state().read() != (0, String::new());
                if slots.epoch != epoch || has_quest_state {
                    if slots.active.is_some() {
                        let mut draft = mem::take(&mut slots.normal);
                        draft.exchange(&mut editor.write());
                    }
                    slots.active = None;
                    slots.parked.clear();
                    slots.epoch = epoch;
                    slots.publish();
                    quest::reset();
                    quest::composer::SWITCHING.set(false);
                }
                return;
            }
            if slots.epoch != epoch {
                if slots.active.is_some() {
                    Draft::default().exchange(&mut editor.write());
                }
                *slots = Drafts {
                    epoch,
                    ..Default::default()
                };
            }
            if switching {
                slots.switch(&mut editor.write(), target.clone());
                quest::composer::SWITCHING.set(false);
            }
        },
        (epoch, quest_mode, target.clone(), switching, pasting),
    );
    drafts
}

fn cancel_event(event: &Event, hit: Option<Rect>) -> bool {
    match event {
        Event::Mouse(m) => {
            m.kind == MouseEventKind::Down(MouseButton::Left)
                && hit.is_some_and(|r| r.contains((m.column, m.row).into()))
                && !mouse_router::is_occluded()
        }
        Event::Key(k) => {
            k.kind == KeyEventKind::Press && k.code == KeyCode::Esc && k.modifiers.is_empty()
        }
        _ => false,
    }
}

pub(super) fn handle_cancel_event(
    event: &Event,
    hit: Option<Rect>,
    active: Option<&quest::ReplyTarget>,
) -> bool {
    if !cancel_event(event, hit)
        || active.is_none()
        || active != quest::REPLY.state().read().as_ref()
        || focus_router::active_layer() != focus_router::FocusLayer::Input
    {
        return false;
    }
    quest::cancel_reply();
    true
}

// Use the existing top border. The text and the clickable span share a
// width budget, including in compact layouts without the session title.
pub(super) fn decorate(
    hooks: &mut Hooks,
    mut block: Block<'static>,
    area: Option<Rect>,
    offset: u16,
    target: Option<&quest::ReplyTarget>,
) -> Block<'static> {
    let mut hit = None;
    if let (Some(area), Some(target)) = (area, target) {
        let theme = THEME_ATOM.state();
        let theme = theme.read();
        let label = if area.width >= 16 {
            format!(" × {} ", tr("quest-cancel"))
        } else {
            "×".into()
        };
        let visual = button_visual(
            ButtonSpec {
                label: &label,
                chrome: ButtonChrome::Plain,
                tone: ButtonTone::Secondary,
                state: ButtonState::Normal,
            },
            &theme,
        );
        let cancel = Line::styled(visual.text, visual.style).right_aligned();
        let width = area.width.saturating_sub(cancel.width() as u16);
        let title = format!(
            " {} · {} ",
            tr("quest-reply"),
            sanitize_for_terminal(&target.quote.original)
        );
        let title = truncate_to_width(&title, width as usize);
        block = block
            .title_top(Line::styled(
                title,
                Style::default().fg(theme.semantic.accent),
            ))
            .title_top(cancel);
        hit = Some(Rect::new(
            area.x + width,
            area.y.saturating_add(offset),
            area.width - width,
            1,
        ));
    }
    let active = target.cloned();
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        if handle_cancel_event(&event, hit, active.as_ref()) {
            EventResult::Consumed
        } else {
            EventResult::Ignored
        }
    });
    block
}

#[cfg(test)]
#[path = "quest_composer_test.rs"]
mod tests;
