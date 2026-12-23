//! Alternative message surface. The composer, pending queue, panels and
//! background tasks remain siblings in SessionColumn.
mod events;
mod view;
mod viewport;

use super::MessageArea;
use super::props::{MessageAreaProps, MsgAreaTracker, ScrollbarFields, ScrollbarHook};
use crate::kit::atoms;
use crate::kit::quest::{self, marks};
use peri_theme::atoms::THEME_ATOM;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::{Constraint, Direction};
use ratatui_kit::ratatui::text::Line;
use view::Action;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Starred,
    Archived,
}

#[derive(Default, Debug, PartialEq, Eq)]
enum Expansion {
    #[default]
    Latest,
    Selected(String),
    Closed,
}

#[derive(Default)]
struct StateData {
    session: String,
    epoch: u64,
    // Local projection only. Both views share the same thread and protocol.
    chat: bool,
    filter: Filter,
    marks: marks::Marks,
    expansion: Expansion,
    scroll: viewport::Position,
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
        if archive || (self.filter == Filter::Starred && !mark.starred) {
            self.cancel_if_target(&id);
            if matches!(&self.expansion, Expansion::Selected(selected) if *selected == id) {
                self.expansion = Expansion::Latest;
            }
        }
        if mark == marks::Mark::default() {
            self.marks.remove(&id);
        } else {
            self.marks.insert(id, mark);
        }
    }

    fn cancel_if_target(&self, id: &str) {
        if quest::REPLY
            .state()
            .read()
            .as_ref()
            .is_some_and(|r| r.quote.id == id)
        {
            quest::cancel_reply();
        }
    }

    fn action(&mut self, action: Action) {
        match action {
            Action::ShowChat(chat) => {
                quest::cancel_reply();
                self.chat = chat;
                self.scroll.grab = None;
            }
            Action::Filter(filter) => {
                self.filter = filter;
                self.expansion = Expansion::Latest;
                self.scroll = viewport::Position::top();
            }
            Action::Archive(id) => {
                self.scroll.stop_following();
                self.mark(id, true);
            }
            Action::Star(id) => self.mark(id, false),
            Action::Fold(id) => {
                self.expansion = Expansion::Closed;
                self.scroll = viewport::Position::at_title(&id);
            }
            Action::Expand(id) => {
                self.scroll = viewport::Position::at_title(&id);
                self.expansion = Expansion::Selected(id);
            }
            Action::Reply(quote) => {
                quest::select_reply(&self.session, self.epoch, quote);
            }
            Action::Copy(answer) => super::selection::copy_to_clipboard(answer.text.clone()),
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
    hooks.use_atom(&quest::DRAFTS);
    let sent = hooks.use_atom(&quest::REPLY_SENT).read().clone();
    let reply = hooks.use_atom(&quest::REPLY);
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
        },
        (session.clone(), epoch),
    );
    hooks.use_effect(
        || {
            if sent.0 != 0 {
                let mut data = state.write();
                data.expansion = Expansion::Selected(sent.1.clone());
                data.scroll.follow_quest(&sent.1);
            }
        },
        sent.0,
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
                data.expansion = Expansion::Latest;
                data.filter = Filter::All;
                data.scroll = viewport::Position::default();
            }
        },
        new_prompt,
    );
    let width = area
        .map_or(grid.line_width(), |a| a.width.saturating_sub(1))
        .max(1);
    let height = area.map_or(0, |a| a.height);
    let chat = state.read().chat;
    // Keep the parent mounted to preserve the open task and reading position. While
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
    // A rewind can remove the task while its reply is being edited.
    let lost = !chat
        && reply.read().as_ref().is_some_and(|target| {
            target.session == session
                && target.epoch == epoch
                && !rows
                    .iter()
                    .any(|row| row.owner.as_deref() == Some(&target.quote.id))
        });
    hooks.use_effect(
        || {
            if lost {
                quest::cancel_reply();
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
        let visible =
            viewport::frame_with_header_gap(&mut state.write_no_update().scroll, rows, height);
        let surface = super::message_area::render_viewport(visible.lines, 0, None);
        (surface, visible.hits, visible.fields)
    };
    *fields.write_no_update() = scroll_fields;
    let restoring_empty = restoring && snapshot.items.is_empty();
    let fill_empty = view::needs_older_history(&snapshot);
    let paging_session = session.clone();
    hooks.use_effect(
        move || {
            if !chat && !restoring_empty && fill_empty {
                crate::kit::history_paging::request_older_page_for_fill();
            }
        },
        (
            snapshot.generation,
            chat,
            fill_empty,
            paging_session,
            epoch,
            restoring_empty,
        ),
    );
    let events = events::Frame {
        chat,
        area,
        outer,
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

#[cfg(test)]
#[path = "quest/resume_test.rs"]
mod resume_tests;
