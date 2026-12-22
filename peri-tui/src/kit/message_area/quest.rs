//! Alternative message surface. The composer, pending queue, panels and
//! background tasks remain siblings in SessionColumn.
mod events;
mod view;
mod viewport;

use super::MessageArea;
use super::props::{MessageAreaProps, MsgAreaTracker, ScrollbarFields, ScrollbarHook};
use crate::kit::atoms;
use crate::kit::quest::{self, Quote, marks};
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::textarea::TextAreaState;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::{Constraint, Direction};
use ratatui_kit::ratatui::text::Line;
use std::collections::{HashMap, VecDeque};
use view::Action;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Starred,
    Archived,
}

struct Draft {
    quote: Quote,
    input: TextAreaState,
}

struct Reader {
    id: String,
    list: viewport::Position,
}

#[derive(Default)]
struct StateData {
    session: String,
    epoch: u64,
    // Local projection only. Both views share the same thread and protocol.
    chat: bool,
    filter: Filter,
    marks: marks::Marks,
    folded: HashMap<String, usize>,
    drafts: HashMap<String, Draft>,
    editing: Option<String>,
    pending: VecDeque<Draft>,
    scroll: viewport::Position,
    reading: Option<Reader>,
}

impl StateData {
    fn current(&self) -> bool {
        self.epoch == atoms::BRIDGE_RESET_COUNTER.get()
            && self.session == *atoms::ACTIVE_SESSION_ID.state().read()
    }

    fn bind(session: String, epoch: u64) -> Self {
        let marks = marks::load(&session).unwrap_or_else(|e| {
            quest::notify("quest-storage-error", &e);
            marks::Marks::new()
        });
        Self {
            session,
            epoch,
            marks,
            ..Self::default()
        }
    }

    fn close(&mut self) {
        if let Some(id) = self.editing.take()
            && self.drafts.get(&id).is_some_and(|d| d.input.is_empty())
        {
            self.sent(&id);
        }
    }

    fn editor_focused(&self) -> bool {
        !self.chat && self.editing.is_some()
    }

    fn back_to_list(&mut self) {
        if let Some(reader) = self.reading.take() {
            self.close();
            self.scroll = reader.list;
        }
    }

    fn open(&mut self, quote: Quote) {
        self.close();
        let id = quote.id.clone();
        self.folded.remove(&id);
        self.drafts.entry(id.clone()).or_insert_with(|| Draft {
            quote,
            input: TextAreaState::default(),
        });
        self.editing = Some(id);
        self.scroll.reveal = true;
    }

    fn recover(&mut self, quote: Quote, text: String) {
        let mut input = TextAreaState::default();
        input.replace_all_no_undo(text);
        let id = quote.id.clone();
        let draft = Draft { quote, input };
        // Retries may race typing a second follow-up. Never overwrite the
        // current draft or silently splice separate instructions together.
        if self.drafts.get(&id).is_some_and(|d| !d.input.is_empty()) {
            self.pending.push_back(draft);
        } else {
            self.drafts.insert(id, draft);
        }
    }

    fn sent(&mut self, id: &str) {
        self.drafts.remove(id);
        self.editing = None;
        if let Some(i) = self.pending.iter().position(|d| d.quote.id == id)
            && let Some(next) = self.pending.remove(i)
        {
            self.drafts.insert(id.to_owned(), next);
        }
    }

    fn mark(&mut self, id: String, archive: bool) {
        let old = self.marks.get(&id).copied().unwrap_or_default();
        let (field, value) = if archive {
            (marks::Field::Archive, !old.archived)
        } else {
            (marks::Field::Star, !old.starred)
        };
        let mark = match marks::save(&self.session, &id, field, value) {
            Ok(mark) => mark,
            Err(error) => {
                quest::notify("quest-storage-error", &error);
                return;
            }
        };
        if (archive || self.filter == Filter::Starred) && self.editing.as_ref() == Some(&id) {
            self.close();
        }
        if archive || (self.filter == Filter::Starred && !mark.starred) {
            self.back_to_list();
        }
        if mark == marks::Mark::default() {
            self.marks.remove(&id);
        } else {
            self.marks.insert(id, mark);
        }
    }

    fn action(&mut self, action: Action) {
        match action {
            Action::ShowChat(chat) => {
                self.chat = chat;
                self.scroll.grab = None;
            }
            Action::Read(id) => {
                self.close();
                self.scroll.stop_following();
                self.reading = Some(Reader {
                    id,
                    list: std::mem::replace(&mut self.scroll, viewport::Position::top()),
                });
            }
            Action::Back => self.back_to_list(),
            Action::Filter(filter) => {
                self.close();
                self.filter = filter;
                self.scroll = viewport::Position::top();
            }
            Action::Archive(id) => {
                self.scroll.stop_following();
                self.mark(id, true);
            }
            Action::Star(id) => self.mark(id, false),
            Action::Fold(id, answers) => {
                self.back_to_list();
                self.scroll.stop_following();
                if self.editing.as_ref() == Some(&id) {
                    self.close();
                }
                if self.folded.remove(&id).is_none() {
                    self.folded.insert(id, answers);
                }
            }
            Action::Reply(quote) => self.open(quote),
            Action::Cursor(pos) => {
                if let Some(id) = &self.editing
                    && let Some(draft) = self.drafts.get_mut(id)
                {
                    draft.input.cursor = pos.min(draft.input.len());
                    draft.input.selection_start = None;
                    draft.input.desired_col = None;
                }
            }
            Action::Copy(answer) => super::selection::copy_to_clipboard(answer.text.clone()),
            Action::Cancel => self.close(),
            Action::Send => {
                let Some(id) = self.editing.clone() else {
                    return;
                };
                let Some(draft) = self.drafts.get(&id) else {
                    return;
                };
                let text = draft.input.text.as_str();
                if text.trim().is_empty() {
                    return;
                }
                match crate::kit::input_area::submit_quest_reply(
                    (&self.session, self.epoch),
                    draft.quote.wire(text),
                    text.to_owned(),
                ) {
                    Ok(()) => {
                        self.sent(&id);
                        self.scroll.follow_quest(&id);
                    }
                    Err(error) => quest::notify("quest-send-error", &error),
                }
            }
        }
    }
}

#[component]
pub(crate) fn QuestArea(
    props: &MessageAreaProps,
    mut hooks: Hooks,
) -> impl Into<AnyElement<'static>> {
    hooks.use_atom(&atoms::VIEW_MODELS);
    hooks.use_atom(&atoms::LANG_VERSION);
    let theme = hooks.use_atom(&THEME_ATOM);
    let session = hooks.use_atom(&atoms::ACTIVE_SESSION_ID).read().clone();
    let epoch = *hooks.use_atom(&atoms::BRIDGE_RESET_COUNTER).read();
    let restoring = *hooks.use_atom(&atoms::SESSION_RESTORING).read();
    let new_prompt = *hooks.use_atom(&quest::NEW_PROMPT).read();
    let recoveries = hooks.use_atom(&quest::RECOVERED).read().revision;
    let (snapshot, _) = super::vm_cache::read_render_snapshot();
    let state = hooks.use_state(StateData::default);
    let cache = hooks.use_state(view::Cache::default);
    let grid = props.grid;
    let area = hooks.use_hook(MsgAreaTracker::new).rect;
    let (term_width, _) = hooks.use_terminal_size();
    let fields = hooks.use_state(ScrollbarFields::default);
    let outer = {
        let bar = hooks.use_hook(move || ScrollbarHook {
            fields,
            outer: None,
            term_width,
            grid,
        });
        bar.set_layout(term_width, grid);
        bar.outer
    };
    hooks.use_effect(
        || {
            *state.write() = StateData::bind(session.clone(), epoch);
            *cache.write() = view::Cache::default();
            quest::EDITING.set(false);
        },
        (session.clone(), epoch),
    );
    hooks.use_effect(
        || {
            if recoveries > 0 && state.read().current() {
                let mut local = state.write();
                for (quote, text) in std::mem::take(&mut quest::RECOVERED.state().write().drafts) {
                    local.recover(quote, text);
                }
            }
        },
        (recoveries, epoch),
    );
    hooks.use_effect(
        || {
            if restoring && !snapshot.items.is_empty() {
                atoms::SESSION_RESTORING.set(false);
            }
        },
        (restoring, snapshot.items.is_empty()),
    );

    hooks.use_effect(
        || {
            if new_prompt != 0 {
                let mut data = state.write();
                data.close();
                data.reading = None;
                data.filter = Filter::All;
                data.scroll = viewport::Position::default();
                quest::EDITING.set(false);
            }
        },
        new_prompt,
    );
    let width = area
        .map_or(grid.line_width(), |a| a.width.saturating_sub(1))
        .max(1);
    let height = area.map_or(0, |a| a.height);
    let chat = state.read().chat;
    // Keep the parent mounted to preserve the list, reader and draft. While
    // Chat owns the body, do not render or advance the hidden Quest viewport.
    let mut rows = if chat {
        Vec::new()
    } else {
        view::draw_grid(
            &snapshot,
            &state.read(),
            if grid.line_width() == width {
                grid
            } else {
                super::grid::GridSpec::grid_for(width.saturating_add(1))
            },
            std::sync::Arc::clone(&theme.read()),
            &mut cache.write_no_update(),
        )
    };
    if !chat && restoring && snapshot.items.is_empty() {
        rows.truncate(1);
        rows.push(view::Row {
            line: Line::from(crate::i18n::tr("session-restoring")).into(),
            ..Default::default()
        });
    }
    // Rewinds and window replacement can retire the active reply or reader.
    let lost = !chat && {
        let data = state.read();
        data.editing
            .as_ref()
            .or_else(|| data.reading.as_ref().map(|r| &r.id))
            .is_some_and(|id| !rows.iter().any(|r| r.owner.as_ref() == Some(id)))
    };
    hooks.use_effect(
        || {
            if lost {
                let mut data = state.write();
                data.close();
                data.back_to_list();
                quest::EDITING.set(false);
            }
        },
        (lost, epoch),
    );

    let (surface, hits, scroll_fields) = if chat {
        let bar = view::toolbar(&state.read(), usize::from(width), &theme.read());
        let line = std::sync::Arc::unwrap_or_clone(bar.line);
        // element! constructs MessageAreaProps with a default update.
        #[allow(clippy::needless_update)]
        let surface = element!(
            View(
                flex_direction: Direction::Vertical,
                width: Constraint::Fill(1),
                height: Constraint::Fill(1),
            ) {
                View(height: Constraint::Length(1)) {
                    Text(text: line)
                }
                MessageArea(grid: grid)
            }
        )
        .into_any();
        (surface, vec![bar.hits], ScrollbarFields::default())
    } else {
        let visible = state.write_no_update().scroll.frame(rows, height);
        let surface = super::message_area::render_viewport(visible.lines, 0, None);
        (surface, visible.hits, visible.fields)
    };
    *fields.write_no_update() = scroll_fields;
    let events = events::Frame {
        chat,
        area,
        outer,
        width,
        hits,
        fields: scroll_fields,
        epoch,
        session,
    };
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        events.handle(event, state)
    });
    surface
}

#[cfg(test)]
#[path = "quest/interaction_test.rs"]
mod interaction_tests;
