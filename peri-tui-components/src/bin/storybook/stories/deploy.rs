//! Interactive adaptation of vercel-labs/tui's examples/components.ts (908ff8e).
//! The variants replace its autoplay script so every frame is reproducible.

mod fixtures;

use peri_tui_components::choice::Listbox;
use peri_tui_components::dialog::{Dialog, DialogRoute};
use peri_tui_components::input::TextField;
use peri_tui_components::overlay::OverlayFrame;
use peri_tui_components::table::{Table, TableColumn, TableEvent};
use peri_tui_components::tabs::{TabLayout, TabStyles, tab_layout};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{
    Constraint::{Length, Min},
    Layout, Margin, Rect,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Tabs, Widget};

use self::fixtures::{Fixtures, projects};
use super::{StoryState, Variant, accent_style, muted_style, theme};

pub(crate) const VARIANTS: &[Variant] = &[
    Variant {
        key: "projects",
        note: "Pick a project and environment. Click a build for local actions.",
        initial: || Preview::new(0, 0, "", Focus::Projects).story(),
    },
    Variant {
        key: "preview",
        note: "Filter by branch or status. Try fix, Ready or Error.",
        initial: || Preview::new(2, 1, "", Focus::Table).story(),
    },
    Variant {
        key: "dialog",
        note: "Choose an action or click outside to cancel. No build is changed.",
        initial: || {
            let mut preview = Preview::new(2, 1, "fix", Focus::Table);
            preview.table.highlight(1);
            preview.dialog.open();
            preview.actions.highlight(1);
            preview.story()
        },
    },
    Variant {
        key: "empty",
        note: "Edit the filter or press Esc to clear it.",
        initial: || Preview::new(0, 1, "not-found", Focus::Filter).story(),
    },
];

const ACTIONS: [&str; 3] = ["Promote to production", "Redeploy", "Roll back to this"];
const RESULTS: [&str; 3] = ["Promoted", "Redeployed", "Rolled back to"];
const COLUMNS: [TableColumn<'static>; 4] = [
    TableColumn::new("Build", Some(7)),
    TableColumn::new("Branch", None),
    TableColumn::new("Status", Some(10)),
    TableColumn::new("Age", Some(3)).right(),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Projects,
    Environment,
    Filter,
    Table,
}

impl Focus {
    fn next(self, reverse: bool) -> Self {
        use Focus::*;
        match (self, reverse) {
            (Projects, false) | (Filter, true) => Environment,
            (Environment, false) | (Table, true) => Filter,
            (Filter, false) | (Projects, true) => Table,
            (Table, false) | (Environment, true) => Projects,
        }
    }
}

pub(crate) struct Preview {
    projects: Listbox,
    env: usize,
    filter: TextField,
    fixtures: Fixtures,
    table: Table,
    dialog: Dialog,
    actions: Listbox,
    focus: Focus,
    feedback: Option<String>,
    tabs: TabLayout,
    filter_area: Rect,
    wide: bool,
}

impl Preview {
    fn new(project: usize, env: usize, query: &str, focus: Focus) -> Self {
        let mut fixtures = Fixtures::new();
        fixtures.filter(project, env, query);
        Self {
            projects: Listbox::automatic(project),
            env,
            filter: TextField::new(query),
            fixtures,
            table: Table::default(),
            dialog: Dialog::default(),
            actions: Listbox::default(),
            focus,
            feedback: None,
            tabs: TabLayout::default(),
            filter_area: Rect::default(),
            wide: false,
        }
    }

    fn story(self) -> StoryState {
        StoryState::Deploy(Box::new(self))
    }

    pub(crate) fn modal(&self) -> bool {
        self.dialog.is_open()
    }

    fn refresh(&mut self) {
        self.fixtures
            .filter(self.projects.highlighted(), self.env, self.filter.value());
        self.table = Table::default();
        self.feedback = None;
    }

    fn table_event(&mut self, event: TableEvent) -> bool {
        if event == TableEvent::Ignored {
            return false;
        }
        self.focus = Focus::Table;
        self.feedback = None;
        if matches!(event, TableEvent::Activated(_)) {
            self.dialog.open();
            self.actions = Listbox::default();
        }
        true
    }

    fn finish_action(&mut self) {
        if let Some(index) = self.actions.selected()
            && let Some(build) = self.fixtures.get(self.table.highlighted())
        {
            self.feedback = Some(format!("✓ {} {} · demo only", RESULTS[index], build.id));
            self.dialog.close();
        }
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> bool {
        match self.dialog.key(key) {
            DialogRoute::Content => {
                if self.actions.key(&ACTIONS, key) {
                    self.finish_action();
                }
                return true;
            }
            DialogRoute::Dismissed | DialogRoute::Consumed => return true,
            DialogRoute::Background => {}
        }

        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = self.focus.next(key.code == KeyCode::BackTab);
                return true;
            }
            KeyCode::Char('/') if self.focus != Focus::Filter => {
                self.focus = Focus::Filter;
                return true;
            }
            KeyCode::Esc if self.focus == Focus::Filter => {
                self.filter.clear();
                self.refresh();
                self.focus = Focus::Table;
                return true;
            }
            KeyCode::Esc => return false,
            _ => {}
        }
        match self.focus {
            Focus::Projects => {
                let before = self.projects.highlighted();
                let handled = self.projects.key(&projects(), key);
                if before != self.projects.highlighted() {
                    self.refresh();
                }
                handled
            }
            Focus::Environment => {
                match key.code {
                    KeyCode::Left | KeyCode::Right => self.env = 1 - self.env,
                    KeyCode::Home => self.env = 0,
                    KeyCode::End => self.env = 1,
                    _ => return false,
                }
                self.refresh();
                true
            }
            Focus::Filter => {
                if key.code == KeyCode::Enter || key.code == KeyCode::Down {
                    self.focus = Focus::Table;
                    return true;
                }
                let before = self.filter.value().to_owned();
                let handled = self.filter.key(key);
                if self.filter.value() != before {
                    self.refresh();
                }
                handled
            }
            Focus::Table => {
                let event = self.table.key(&self.fixtures.rows(self.wide), key);
                self.table_event(event)
            }
        }
    }

    pub(crate) fn mouse(&mut self, event: MouseEvent) -> bool {
        let click = event.kind == MouseEventKind::Down(MouseButton::Left);
        match self.dialog.mouse(event) {
            DialogRoute::Content => {
                if self.actions.mouse(&ACTIONS, event) && click {
                    self.finish_action();
                }
                return true;
            }
            DialogRoute::Dismissed | DialogRoute::Consumed => return true,
            DialogRoute::Background => {}
        }

        if self.projects.mouse(&projects(), event) {
            if click {
                self.focus = Focus::Projects;
                self.refresh();
            }
            return true;
        }
        let pos = (event.column, event.row).into();
        if click && let Some(index) = self.tabs.rects.iter().position(|rect| rect.contains(pos)) {
            self.env = index;
            self.focus = Focus::Environment;
            self.refresh();
            return true;
        }
        if click && self.filter_area.contains(pos) {
            self.focus = Focus::Filter;
            self.filter.caret_from_column(
                event
                    .column
                    .saturating_sub(self.filter_area.x)
                    .saturating_sub(2),
                self.filter_area.width.saturating_sub(2),
                false,
            );
            return true;
        }
        let event = self.table.mouse(self.fixtures.len(), event);
        // Wheel scrolling preserves keyboard focus, including a live filter.
        event == TableEvent::Handled || self.table_event(event)
    }

    pub(crate) fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let compact = area.width < 40;
        let spacious = area.height >= 11;
        let [body, footer] = Layout::vertical([
            Min(0),
            Length(u16::from(area.height >= 7 || self.feedback.is_some())),
        ])
        .areas(area);
        let (list, right) = if compact {
            let [list, right] = Layout::vertical([Length(1), Min(0)]).areas(body);
            (list, right)
        } else {
            let [left, _, right] = Layout::horizontal([Length(14), Length(2), Min(0)]).areas(body);
            let [title, rule, list] =
                Layout::vertical([Length(1), Length(u16::from(spacious)), Min(0)]).areas(left);
            Line::styled(" Projects", muted_style()).render(title, buf);
            separator(rule, buf);
            (list, right)
        };
        self.projects.render(
            &projects(),
            list,
            buf,
            theme(),
            self.focus == Focus::Projects,
        );
        let gap = u16::from(spacious);
        let [tabs, rule, filter, _, table] =
            Layout::vertical([Length(1), Length(gap), Length(1), Length(gap), Min(0)]).areas(right);
        self.render_tabs(tabs, buf);
        separator(rule, buf);
        self.filter_area = filter;
        let [icon, field] = Layout::horizontal([Length(2), Min(0)]).areas(filter);
        let editing = self.focus == Focus::Filter;
        Line::styled(
            "/",
            if editing {
                accent_style()
            } else {
                muted_style()
            },
        )
        .render(icon, buf);
        self.filter.render(
            field,
            buf,
            theme(),
            editing,
            if field.width >= 26 {
                "Filter by branch or status"
            } else {
                "Filter"
            },
        );
        self.wide = table.width >= 34;
        let columns = if self.wide {
            &COLUMNS[..]
        } else {
            &COLUMNS[1..3]
        };
        self.table.render(
            columns,
            &self.fixtures.rows(self.wide),
            table,
            buf,
            theme(),
            self.focus == Focus::Table && !self.modal(),
        );
        if self.fixtures.len() == 0
            && let Some(row) = table.rows().nth(1)
        {
            Line::styled("No deployments match.", muted_style()).render(row, buf);
        }
        if self.modal() {
            self.render_dialog(area, buf);
        } else if let Some(text) = &self.feedback {
            Line::styled(
                text.as_str(),
                Style::new().fg(theme().semantic.status.success),
            )
            .render(footer, buf);
        } else {
            let hint = if area.width >= 52 {
                "Tab move · ↑↓ ←→ choose · / filter · Enter open"
            } else {
                "Tab move · Enter open"
            };
            Line::styled(hint, muted_style()).render(footer, buf);
        }
    }

    fn render_tabs(&mut self, area: Rect, buf: &mut Buffer) {
        let labels = if area.width >= 25 {
            ["Production", "Preview"]
        } else {
            ["Prod", "Prev"]
        };
        self.tabs = tab_layout(area, &labels, self.env);
        let styles = TabStyles::panel(theme());
        let selected = if self.focus == Focus::Environment {
            styles.active.add_modifier(Modifier::UNDERLINED)
        } else {
            styles.active
        };
        Tabs::new(labels)
            .select(self.env)
            .divider(" │ ")
            .style(styles.inactive)
            .highlight_style(selected)
            .render(area, buf);
    }

    fn render_dialog(&mut self, area: Rect, buf: &mut Buffer) {
        let Some(build) = self.fixtures.get(self.table.highlighted()) else {
            return;
        };
        let sem = theme().semantic;
        buf.set_style(
            area,
            Style::new()
                .fg(sem.text.dim)
                .bg(sem.surface.default)
                .remove_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        );
        let frame = OverlayFrame::themed(format!(" {} ", build.id), theme());
        let bounds = area.centered(Length(area.width.min(42)), Length(area.height.min(11)));
        let Some(inner) = self.dialog.render(&frame, bounds, buf) else {
            return;
        };
        let pad_x = u16::from(inner.width >= 25);
        let pad_y = u16::from(inner.height >= 8);
        let inner = inner.inner(Margin::new(pad_x, pad_y));
        let [status, _, actions, _, hint] = Layout::vertical([
            Length(u16::from(inner.height >= 4)),
            Length(u16::from(inner.height >= 6)),
            Min(0),
            Length(u16::from(inner.height >= 7)),
            Length(u16::from(inner.height >= 5)),
        ])
        .areas(inner);
        let details = if inner.width >= 35 {
            format!(" · {} · {} ago", build.branch, build.age)
        } else {
            format!(" · {}", build.age)
        };
        Line::from(vec![
            Span::raw(" "),
            build.badge(),
            Span::styled(details, muted_style()),
        ])
        .render(status, buf);
        let actions = actions.inner(Margin::new(1, 0));
        let (items, keys) = if actions.width >= 21 {
            (ACTIONS, " Enter run · Esc close")
        } else {
            (["Promote", "Redeploy", "Roll back"], " Enter · Esc")
        };
        self.actions.render(&items, actions, buf, theme(), true);
        Line::styled(keys, muted_style()).render(hint, buf);
    }
}

fn separator(area: Rect, buf: &mut Buffer) {
    Line::styled(
        "─".repeat(usize::from(area.width)),
        Style::new().fg(theme().semantic.border.default),
    )
    .render(area, buf);
}

#[cfg(test)]
#[path = "deploy/deploy_test.rs"]
mod tests;
