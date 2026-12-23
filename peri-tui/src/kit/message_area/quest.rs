//! Alternative message surface. The composer, pending queue, panels and
//! background tasks remain siblings in SessionColumn.
mod activity;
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
    new_prompt: u64,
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
    let acp_state = hooks.use_atom(&atoms::ACP_STATE);
    let is_loading = acp_state.read().is_loading;
    hooks.use_atom(&atoms::LANG_VERSION);
    let heartbeat = hooks.use_atom(&atoms::RENDER_HEARTBEAT);
    let frame = *heartbeat.read();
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
    let activity_cache = hooks.use_state(activity::Cache::default);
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
            *activity_cache.write() = activity::Cache::default();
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

    #[cfg(test)]
    probe::visit(state, probe::Phase::Before);
    // A new Quest is the only task the user asked to see; leave any browsing
    // filter before computing rows so the arriving row cannot look lost.
    {
        let mut data = state.write_no_update();
        if data.new_prompt != new_prompt {
            data.new_prompt = new_prompt;
            if new_prompt != 0 {
                data.expansion = Expansion::Latest;
                data.filter = Filter::All;
                data.scroll = viewport::Position::default();
            }
        }
    }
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
    let reply_target = reply.read().clone();
    let reply_present = !chat
        && reply_target.as_ref().is_some_and(|target| {
            target.session == session
                && target.epoch == epoch
                && rows
                    .iter()
                    .any(|row| row.owner.as_deref() == Some(target.quote.id.as_str()))
        });
    let observed = reply_present
        .then(|| reply_target.as_ref().map(|target| target.quote.id.clone()))
        .flatten();
    // A rewind can remove the task while its reply is being edited. A newly
    // created task has not arrived in the snapshot yet: keep its binding until
    // its row is observed once, then a missing row still cancels it. The
    // new-task filter reset above runs before rows; if the task is still
    // hidden (for example archived), target loss applies immediately.
    let awaiting_new_row = !chat
        && reply_target.as_ref().is_some_and(|target| {
            target.session == session
                && target.epoch == epoch
                && quest::is_pending_new(target)
                && !view::contains_quest(&snapshot, &target.quote.id)
        });
    let lost = !chat
        && reply_target.as_ref().is_some_and(|target| {
            target.session == session
                && target.epoch == epoch
                && !awaiting_new_row
                && !rows
                    .iter()
                    .any(|row| row.owner.as_deref() == Some(&target.quote.id))
        });
    let effect_observed = observed.clone();
    hooks.use_effect(
        move || {
            if let Some(id) = &effect_observed {
                quest::observe_quest(epoch, id);
            }
            if lost {
                quest::cancel_reply();
            }
        },
        (lost, epoch, observed),
    );
    #[cfg(test)]
    probe::visit(state, probe::Phase::After);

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
        let loading = is_loading.then(|| {
            let mut cache = activity_cache.write_no_update();
            activity::loading_line(cache.activity(&snapshot), &theme.read(), frame, width)
        });
        let viewport_height = height.saturating_sub(u16::from(loading.is_some()));
        let visible = viewport::frame_with_header_gap_and_footer(
            &mut state.write_no_update().scroll,
            rows,
            viewport_height,
            loading.is_some(),
        );
        let surface = super::message_area::render_viewport(visible.lines, 0, loading);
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
mod probe {
    use super::*;
    use std::cell::RefCell;

    #[derive(Clone, Copy)]
    pub(super) enum Phase {
        Before,
        After,
    }

    type Visitor = Box<dyn FnMut(State<StateData>, Phase)>;

    thread_local! {
        static VISITOR: RefCell<Option<Visitor>> = const { RefCell::new(None) };
    }

    pub(super) fn install(visitor: Visitor) {
        VISITOR.with(|slot| *slot.borrow_mut() = Some(visitor));
    }

    pub(super) fn clear() {
        VISITOR.with(|slot| *slot.borrow_mut() = None);
    }

    pub(super) fn visit(state: State<StateData>, phase: Phase) {
        VISITOR.with(|slot| {
            if let Some(visitor) = slot.borrow_mut().as_mut() {
                visitor(state, phase);
            }
        });
    }
}

#[cfg(test)]
#[path = "quest/interaction_test.rs"]
mod interaction_tests;

#[cfg(test)]
#[path = "quest/resume_test.rs"]
mod resume_tests;

#[cfg(test)]
#[path = "quest/loading_test.rs"]
mod loading_tests;
