//! Project Board. Its view is confined to the bound session, independent of the
//! transcript, the command palette and the composer.
mod data;
#[cfg(test)]
#[path = "board/layout_test.rs"]
mod layout_tests;
mod panel;
mod render;
#[cfg(test)]
#[path = "board/board_test.rs"]
mod tests;

use peri_acp_types::board::{Activity, Counts, Messages, Task, Tasks};
use peri_theme::semantic::SemanticTokens;
use ratatui_kit::prelude::Atom;

pub(crate) use data::{refresh, reset};
pub(crate) use panel::BoardPanel;

pub(crate) static BOARD: Atom<View> = Atom::new(View::default);

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Tab {
    #[default]
    Tasks,
    Activity,
    Thread,
    Inbox,
    History,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum TaskSort {
    #[default]
    State,
    Id,
}

const STATES: [&str; 9] = [
    "open",
    "failed",
    "blocked",
    "claimed",
    "ready",
    "waiting",
    "completed",
    "canceled",
    "all",
];

const SUMMARY_TASK_LIMIT: usize = 6;

#[derive(Clone, Default)]
struct Summary {
    channel: String,
    counts: Counts,
    global: bool,
    tasks: Vec<Task>,
}

impl Summary {
    fn from_page(page: &Tasks) -> Self {
        if let Some(overview) = &page.overview {
            return Self {
                channel: peri_acp_types::board::CHANNEL.to_owned(),
                counts: overview.counts.clone(),
                global: true,
                tasks: overview
                    .attention
                    .iter()
                    .take(SUMMARY_TASK_LIMIT)
                    .cloned()
                    .collect(),
            };
        }
        // Older vb installations only provide the filtered page.
        let mut counts = Counts {
            total: page.tasks.len() as u64,
            ..Default::default()
        };
        for task in &page.tasks {
            match task.state.as_str() {
                "waiting" => counts.waiting += 1,
                "ready" => counts.ready += 1,
                "claimed" => counts.claimed += 1,
                "blocked" => counts.blocked += 1,
                "completed" => counts.completed += 1,
                "failed" => counts.failed += 1,
                "canceled" => counts.canceled += 1,
                _ => {}
            }
        }
        let mut tasks: Vec<_> = page
            .tasks
            .iter()
            .filter(|t| collapsed_rank(&t.state).is_some())
            .collect();
        tasks.sort_by_key(|t| collapsed_rank(&t.state));
        Self {
            channel: peri_acp_types::board::CHANNEL.to_owned(),
            counts,
            global: false,
            tasks: tasks
                .into_iter()
                .take(SUMMARY_TASK_LIMIT)
                .cloned()
                .collect(),
        }
    }
}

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

#[derive(Clone, Default)]
pub(crate) struct View {
    pub(crate) expanded: bool,
    tab: Tab,
    selected: Option<String>,
    sort: TaskSort,
    filter: usize,
    page: Page,
    detail_page: Page,
    thread_page: Page,
    inbox_page: Page,
    activity_page: Page,
    history_page: Page,
    task_selection: Option<String>,
    summary: Option<Summary>,
    tasks: Tasks,
    thread: Messages,
    inbox: Messages,
    activity: Activity,
    history: Messages,
    inbox_error: Option<&'static str>,
    loading: bool,
    error: Option<&'static str>,
    write_error: Option<&'static str>,
    saving: bool,
    more: bool,
    generation: u64,
    revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Toggle,
    Select(String),
    Jump(String),
    OpenThread(String),
    Tab(Tab),
    Sort(TaskSort),
    Filter,
    Next(bool),
    Refresh,
    More,
    Write(&'static str, String),
}

fn collapsed_rank(state: &str) -> Option<u8> {
    // Keep the same severity order in the page and the collapsed header.
    match state {
        "failed" => Some(0),
        "blocked" => Some(1),
        "claimed" => Some(2),
        _ => None,
    }
}

impl View {
    fn current_page(&self) -> &Page {
        match self.tab {
            Tab::Tasks => &self.page,
            Tab::Thread => &self.thread_page,
            Tab::Inbox => &self.inbox_page,
            Tab::Activity => &self.activity_page,
            Tab::History => &self.history_page,
        }
    }

    fn current_page_mut(&mut self) -> &mut Page {
        match self.tab {
            Tab::Tasks => &mut self.page,
            Tab::Thread => &mut self.thread_page,
            Tab::Inbox => &mut self.inbox_page,
            Tab::Activity => &mut self.activity_page,
            Tab::History => &mut self.history_page,
        }
    }

    fn task(&self, id: &str) -> Option<&Task> {
        self.tasks
            .tasks
            .iter()
            .find(|task| task.id == id)
            .or_else(|| {
                self.summary
                    .as_ref()?
                    .tasks
                    .iter()
                    .find(|task| task.id == id)
            })
    }

    fn change_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            if self.tab == Tab::History {
                self.history = Messages::default();
                self.history_page = Page::default();
            }
            // Keep the task selection and every list's cursor while switching tabs.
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
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.detail_page = Page::default();
        self.thread_page = Page::default();
        self.thread = Messages::default();
        self.history_page = Page::default();
        self.history = Messages::default();
        self.more = false;
    }

    fn choose(&mut self, id: String) {
        if self.selected.as_ref() != Some(&id) {
            self.clear_selection();
            self.selected = Some(id);
        }
    }

    fn change(&mut self, action: Action) -> bool {
        if self.saving && action != Action::Toggle {
            return false;
        }
        match action {
            Action::Toggle => {
                self.expanded = !self.expanded;
                if !self.expanded {
                    self.history = Messages::default();
                }
            }
            Action::Select(id) => self.choose(id),
            Action::OpenThread(id) => {
                self.change_tab(Tab::Thread);
                self.choose(id);
            }
            Action::Jump(id) => {
                self.expanded = true;
                self.change_tab(Tab::Tasks);
                self.page.offset = 0;
                self.detail_page = Page::default();
                self.choose(id);
            }
            Action::Tab(tab) => self.change_tab(tab),
            Action::Sort(order) => {
                if self.sort == order {
                    return false;
                }
                self.sort = order;
                self.page.offset = 0;
            }
            Action::Filter => {
                self.filter = (self.filter + 1) % STATES.len();
                self.page = Page::default();
                self.tasks = Tasks::default();
                self.clear_selection();
            }
            Action::Next(forward) => {
                if !self.current_page_mut().change(forward) {
                    return false;
                }
                match self.tab {
                    Tab::Activity => self.activity = Activity::default(),
                    Tab::History => self.history = Messages::default(),
                    Tab::Inbox => self.inbox = Messages::default(),
                    Tab::Thread => self.thread = Messages::default(),
                    Tab::Tasks => {
                        self.tasks = Tasks::default();
                        self.clear_selection();
                    }
                }
            }
            Action::More => {
                self.more = !self.more;
                return false;
            }
            Action::Write(..) => return false,
            Action::Refresh => self.write_error = None,
        }
        self.revision = self.revision.wrapping_add(1);
        self.loading = true;
        true
    }

    /// Exception rows shown while collapsed: failed, blocked and claimed only,
    /// ordered like the task page and bounded by [`SUMMARY_TASK_LIMIT`].
    fn collapsed_tasks(&self) -> Vec<&peri_acp_types::board::Task> {
        let Some(summary) = &self.summary else {
            return Vec::new();
        };
        let mut tasks: Vec<_> = summary
            .tasks
            .iter()
            .filter(|task| collapsed_rank(&task.state).is_some())
            .collect();
        tasks.sort_by_key(|task| collapsed_rank(&task.state));
        tasks.truncate(SUMMARY_TASK_LIMIT);
        tasks
    }
}

/// Collapsed height is header plus bounded exception rows, capped by the
/// available budget. Short terminals (<14 rows) and empty/finished boards keep
/// only the header when the budget allows it; if `available` cannot fit even
/// the header the height is 0, yielding space to the transcript and composer
/// reserved rows.
pub(crate) fn height(view: &View, term: u16, available: u16) -> u16 {
    if view.expanded {
        available.min((term.saturating_mul(3) / 5).max(3)).min(26)
    } else {
        let rows = if term >= 14 {
            view.collapsed_tasks().len() as u16
        } else {
            0
        };
        available.min(1 + rows)
    }
}

/// 本帧实际渲染的行数：预算 `rows` 是上限，展开态内容不足或空列表时会更少。
/// 布局把 Board 放进输入区总高度后需要精确高度，避免为未使用预算留下空白行；
/// 与 `BoardPanel` 使用同一份 `render::frame`，命中坐标仍由组件自身区域推导。
pub(crate) fn rendered_height(view: &View, columns: u16, rows: u16, c: SemanticTokens) -> u16 {
    if rows == 0 || columns == 0 {
        return 0;
    }
    render::frame(view, usize::from(columns), usize::from(rows), c)
        .lines
        .len() as u16
}
