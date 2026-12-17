//! Project Board. Its view is confined to the bound session, independent of the
//! transcript, the command palette and the composer.
mod data;
mod panel;
mod render;
#[cfg(test)]
#[path = "board/board_test.rs"]
mod tests;

use peri_acp_types::board::{Members, Messages, Summary, Tasks};
use ratatui_kit::prelude::Atom;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) use data::{refresh, reset};
pub(crate) use panel::BoardPanel;

pub(crate) static BOARD: Atom<View> = Atom::new(View::default);

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Tab {
    #[default]
    Tasks,
    Discussion,
    Members,
    Inbox,
}

const STATES: [&str; 8] = [
    "all",
    "failed",
    "blocked",
    "claimed",
    "ready",
    "waiting",
    "completed",
    "canceled",
];

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct Page {
    cursor: String,
    previous: Vec<String>,
    next: String,
    offset: usize,
}

impl Page {
    fn change(&mut self, forward: bool) -> bool {
        if forward {
            if self.next.is_empty() || self.next == self.cursor {
                return false;
            }
            self.previous.push(std::mem::take(&mut self.cursor));
            self.cursor = std::mem::take(&mut self.next);
        } else {
            let Some(cursor) = self.previous.pop() else {
                return false;
            };
            self.cursor = cursor;
            self.next.clear();
        }
        self.offset = 0;
        true
    }
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
struct Draft {
    task: String,
    request: String,
    text: String,
}

#[derive(Clone, Default)]
pub(crate) struct View {
    pub(crate) expanded: bool,
    tab: Tab,
    selected: Option<String>,
    by_id: bool,
    filter: usize,
    page: Page,
    thread: Page,
    member_page: Page,
    inbox_page: Page,
    task_selection: Option<String>,
    summary: Option<Summary>,
    tasks: Tasks,
    discussion: Messages,
    members: Members,
    inbox: Messages,
    loading: bool,
    error: Option<&'static str>,
    write_error: Option<&'static str>,
    saving: bool,
    more: bool,
    log: bool,
    reply: Option<Draft>,
    editing: bool,
    generation: u64,
    revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Toggle,
    Select(String),
    Jump(String),
    Tab(Tab),
    Sort,
    Filter,
    Next(bool),
    Refresh,
    More,
    Log,
    Write(&'static str, String),
    Reply(String),
    Send,
    Dismiss,
}

impl View {
    fn current_page(&self) -> &Page {
        match self.tab {
            Tab::Tasks => &self.page,
            Tab::Members => &self.member_page,
            Tab::Inbox => &self.inbox_page,
            Tab::Discussion => &self.thread,
        }
    }

    fn current_page_mut(&mut self) -> &mut Page {
        match self.tab {
            Tab::Tasks => &mut self.page,
            Tab::Members => &mut self.member_page,
            Tab::Inbox => &mut self.inbox_page,
            Tab::Discussion => &mut self.thread,
        }
    }

    fn change_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            // A dependency or Inbox jump may leave the filtered task page.
            // Keep the original task selection and every list's cursor.
            if self.tab == Tab::Tasks {
                self.task_selection = self.selected.clone();
            } else if tab == Tab::Tasks
                && let Some(id) = self.task_selection.take()
            {
                self.choose(id);
            }
            self.tab = tab;
        }
        self.more = false;
        self.log = false;
    }

    fn choose(&mut self, id: String) {
        if self.selected.as_ref() != Some(&id) {
            self.discussion = Messages::default();
            self.thread = Page::default();
            self.selected = Some(id);
            self.more = false;
            self.log = false;
        }
    }

    fn change(&mut self, action: Action) -> bool {
        if self.saving && action != Action::Toggle {
            return false;
        }
        if self.editing && !matches!(action, Action::Dismiss | Action::Send | Action::Toggle) {
            return false;
        }
        match action {
            Action::Toggle => {
                self.expanded = !self.expanded;
                self.editing = false;
            }
            Action::Select(id) => self.choose(id),
            Action::Jump(id) => {
                self.expanded = true;
                self.change_tab(Tab::Discussion);
                self.choose(id);
            }
            Action::Tab(tab) => self.change_tab(tab),
            Action::Sort | Action::Filter => {
                if action == Action::Sort {
                    self.by_id = !self.by_id;
                } else {
                    self.filter = (self.filter + 1) % STATES.len();
                }
                self.page = Page::default();
                self.tasks = Tasks::default();
                self.selected = None;
                self.discussion = Messages::default();
                self.thread = Page::default();
            }
            Action::Next(forward) => {
                let page = self.current_page_mut();
                if !page.change(forward) {
                    return false;
                }
                if self.tab == Tab::Tasks {
                    self.tasks = Tasks::default();
                    self.selected = None;
                    self.discussion = Messages::default();
                    self.thread = Page::default();
                }
            }
            Action::More => {
                self.more = !self.more;
                return false;
            }
            Action::Log => {
                self.log = !self.log;
                self.thread.offset = 0;
                return false;
            }
            Action::Reply(id) => {
                if self.reply.as_ref().is_none_or(|d| d.task != id) {
                    self.reply = Some(Draft {
                        task: id,
                        ..Default::default()
                    });
                }
                self.editing = true;
                self.write_error = None;
                return false;
            }
            Action::Dismiss => {
                self.editing = false;
                self.reply = None;
                self.write_error = None;
                return false;
            }
            Action::Send | Action::Write(..) => return false,
            Action::Refresh => self.write_error = None,
        }
        self.revision = self.revision.wrapping_add(1);
        self.loading = true;
        true
    }

    fn edit(&mut self, text: Option<&str>) {
        let Some(draft) = self.reply.as_mut() else {
            return;
        };
        if self.saving {
            return;
        }
        if let Some(add) = text {
            if draft.text.len().saturating_add(add.len()) > 16_384 {
                self.write_error = Some("board-long");
                return;
            }
            draft.text.push_str(add);
        } else if let Some((last, _)) = draft.text.grapheme_indices(true).next_back() {
            draft.text.truncate(last);
        }
        self.write_error = None;
        draft.request = uuid::Uuid::new_v4().to_string();
    }

    fn issue(&self) -> Option<&peri_acp_types::board::Task> {
        self.summary.as_ref()?.tasks.first()
    }
}

/// Keep the single-row header even in a 40×8 terminal. Status hints yield first.
pub(crate) fn height(view: &View, term: u16, available: u16) -> u16 {
    if view.expanded {
        available.min((term.saturating_mul(3) / 5).max(3)).min(26)
    } else {
        let extra = view.issue().is_some() && term >= 14;
        available.min(1 + u16::from(extra))
    }
}
