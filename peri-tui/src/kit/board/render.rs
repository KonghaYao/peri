//! Pure, cell-based layout. Truncation and click intervals use the same widths.
mod insight;
mod overview;
use super::{Action, Page, STATES, Tab, TaskSort, View};
use crate::i18n::tr;
use overview::{collapsed_task_row, header, tabs};
use peri_acp_types::board::{Message, Task};
use peri_theme::semantic::SemanticTokens;
use ratatui_kit::ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default, Clone)]
pub(super) struct Targets {
    pub generation: u64,
    clicks: Vec<(usize, Range<usize>, Action)>,
    scroll: Vec<(Range<usize>, bool, usize, usize)>,
}

impl Targets {
    pub fn click(&self, x: usize, y: usize) -> Option<Action> {
        self.clicks
            .iter()
            .rev()
            .find(|(row, range, _)| *row == y && range.contains(&x))
            .map(|(_, _, a)| a.clone())
    }

    pub fn scroll(&self, view: &mut View, y: usize, down: bool) {
        let Some((_, detail, max, step)) =
            self.scroll.iter().find(|(range, ..)| range.contains(&y))
        else {
            return;
        };
        let page = if *detail {
            &mut view.detail_page
        } else {
            view.current_page_mut()
        };
        let bounded = page.offset.min(*max);
        page.offset = if down {
            bounded.saturating_add(*step).min(*max)
        } else {
            bounded.saturating_sub(*step)
        };
    }
}

#[derive(Default)]
pub(super) struct Frame {
    pub lines: Vec<Line<'static>>,
    pub targets: Targets,
}

struct Row {
    full: usize,
    line: Line<'static>,
    actions: Vec<(Range<usize>, Action)>,
}

fn fit(text: &str, n: usize) -> String {
    let clean = text.replace(char::is_control, " ");
    if clean.width() <= n {
        return clean;
    }
    if n == 0 {
        return String::new();
    }
    let mut left = n - 1;
    let mut out = String::new();
    for g in clean.graphemes(true) {
        let size = g.width();
        if size > left {
            break;
        }
        out.push_str(g);
        left -= size;
    }
    out.push('…');
    out
}

impl Row {
    fn new(width: usize) -> Self {
        Self {
            full: width,
            line: Line::default(),
            actions: Vec::new(),
        }
    }

    fn remaining(&self) -> usize {
        self.full.saturating_sub(self.line.width())
    }

    fn add(&mut self, text: &str, color: Color, n: usize, action: Option<Action>) {
        let start = self.line.width();
        let width = n.min(self.remaining());
        let mut label = fit(text, width);
        label.push_str(&" ".repeat(width.saturating_sub(label.width())));
        self.line
            .spans
            .push(Span::styled(label, Style::default().fg(color)));
        if let Some(action) = action {
            self.actions.push((start..start + width, action))
        }
    }

    fn text(&mut self, text: &str, color: Color) {
        self.add(text, color, text.width(), None);
    }

    fn button(&mut self, text: &str, color: Color, action: Action) {
        self.add(text, color, text.width(), Some(action));
    }

    fn right(&mut self, text: &str, color: Color, action: Action) {
        self.add(
            "",
            color,
            self.remaining().saturating_sub(text.width()),
            None,
        );
        self.button(text, color, action);
    }

    fn all(&mut self, action: Action) {
        self.actions.insert(0, (0..self.full, action));
    }

    fn push(self, frame: &mut Frame) {
        let row = frame.lines.len();
        frame
            .targets
            .clicks
            .extend(self.actions.into_iter().map(|(x, a)| (row, x, a)));
        frame.lines.push(self.line);
    }
}

fn state_name(state: &str) -> String {
    match state {
        "waiting" | "claimed" | "ready" | "failed" | "completed" | "blocked" | "canceled"
        | "all" | "open" => tr(&format!("board-{state}")),
        _ => state.to_owned(),
    }
}

fn state_marker(state: &str, c: SemanticTokens) -> (&'static str, Color) {
    match state {
        "failed" => ("×", c.status.error),
        "claimed" => ("◐", c.accent),
        "blocked" => ("!", c.status.warning),
        "completed" => ("✓", c.text.muted),
        "canceled" => ("–", c.text.dim),
        "ready" => ("●", c.status.success),
        _ => ("○", c.text.secondary),
    }
}

fn state_color(state: &str, c: SemanticTokens) -> Color {
    state_marker(state, c).1
}

fn state_label(state: &str, icon: &'static str, full: bool) -> String {
    if full {
        format!(" {icon} {}", state_name(state))
    } else {
        format!(" {icon}")
    }
}

fn task_title_color(state: &str, c: SemanticTokens) -> Color {
    if matches!(state, "completed" | "canceled") {
        c.text.muted
    } else {
        c.text.primary
    }
}

// Native local actor IDs share a long account prefix. Put the profile
// first in narrow columns; retain the full actor in task details.
fn actor_label(actor: &str) -> &str {
    actor
        .strip_prefix("local:user:")
        .map(|local| local.split_once('+').map_or(local, |(_, profile)| profile))
        .unwrap_or(actor)
}

fn task_row(
    task: Option<&Task>,
    selected: bool,
    sort: TaskSort,
    w: usize,
    c: SemanticTokens,
) -> Row {
    let mut row = Row::new(w);
    if selected {
        row.line = row.line.style(
            Style::default()
                .bg(c.surface.selection)
                .add_modifier(Modifier::BOLD),
        );
    }
    let status = if w < 50 { 3 } else { 11 };
    let id = if w < 50 { 6 } else { 8 };
    let actor = if w >= 90 {
        18
    } else if w >= 62 {
        12
    } else {
        0
    };
    let deps = if w >= 85 {
        16
    } else if w >= 72 {
        9
    } else {
        0
    };
    let replies = if w >= 100 { 8 } else { 0 };
    let title = w.saturating_sub(status + id + actor + deps + replies);
    if let Some(t) = task {
        row.all(Action::Select(t.id.clone()));
        let (icon, fg) = state_marker(&t.state, c);
        let label = state_label(&t.state, icon, status != 3);
        row.add(&label, fg, status, None);
        row.add(&format!("#{}", t.id), fg, id, None);
        let label = insight::task_label(t, title);
        row.add(&label, task_title_color(&t.state, c), title, None);
        if actor > 0 {
            let name = insight::actor(t)
                .map(actor_label)
                .filter(|actor| !actor.is_empty())
                .unwrap_or("—");
            row.add(&format!(" {name}"), c.accents.user, actor, None);
        }
        let after_deps = row.line.width() + deps;
        for dep in &t.needs {
            let display = format!(" #{dep}");
            if row.line.width() + display.width() > after_deps {
                break;
            }
            row.button(&display, c.syntax.path, Action::OpenThread(dep.clone()));
        }
        row.add("", fg, after_deps.saturating_sub(row.line.width()), None);
        if replies > 0 {
            row.add(&format!(" {}", t.replies), c.text.secondary, replies, None);
        }
    } else {
        let cells = [
            ("state", status, Some(Action::Sort(TaskSort::State))),
            ("id", id, Some(Action::Sort(TaskSort::Id))),
            ("title", title, None),
            ("actor", actor, None),
            ("needs", deps, None),
            ("replies", replies, None),
        ];
        for (label, n, action) in cells {
            if n == 0 {
                continue;
            }
            let mut text = tr(&format!("board-{label}"));
            let active = matches!(&action, Some(Action::Sort(order)) if *order == sort);
            if active {
                text.push_str(" ▾");
            } else if action.is_some() {
                text.push_str(" ↕");
            }
            let color = if active { c.accent } else { c.text.muted };
            row.add(&text, color, n, action);
        }
    }
    row
}

pub(super) fn local_time(stamp: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(stamp)
        .ok()
        .map(|stamp| {
            stamp
                .with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string()
        })
}

fn message_header(message: &Message, w: usize, c: SemanticTokens) -> Row {
    let mut row = Row::new(w);
    if let Some(id) = message.thread_id.as_ref() {
        row.text(&format!(" #{id} "), c.syntax.path);
        row.all(Action::OpenThread(id.clone()));
    }
    if let Some(time) = message
        .created_at
        .as_deref()
        .filter(|_| w >= 72)
        .and_then(local_time)
    {
        row.text(&format!(" {time} "), c.text.muted);
    }
    row.add(
        actor_label(&message.actor),
        c.accents.user,
        if w >= 64 { 17 } else { 9 },
        None,
    );
    row
}

fn wrapped(header: Row, text: &str, w: usize, c: SemanticTokens) -> impl Iterator<Item = Row> + '_ {
    let mut header = Some(header);
    let mut graphemes = text.graphemes(true).peekable();
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let first = header.is_some();
        let mut row = header.take().unwrap_or_else(|| {
            let mut row = Row::new(w);
            row.text("  ", c.text.muted);
            row
        });
        let mut left = row.remaining();
        let mut chunk = String::new();
        loop {
            let Some(g) = graphemes.peek() else {
                done = true;
                break;
            };
            if g.contains('\n') {
                graphemes.next();
                break;
            }
            // If even a continuation row is too narrow, consume one whole
            // grapheme so a 1-column panel cannot loop on a wide character.
            if g.width() > left && (first || !chunk.is_empty()) {
                break;
            }
            left = left.saturating_sub(g.width());
            chunk.push_str(g);
            graphemes.next();
        }
        row.text(&chunk, c.text.primary);
        Some(row)
    })
}

fn thread_rows(message: &Message, w: usize, c: SemanticTokens) -> impl Iterator<Item = Row> + '_ {
    wrapped(message_header(message, w, c), &message.text, w, c)
}

fn text_window(frame: &mut Frame, offset: usize, count: usize, rows: impl Iterator<Item = Row>) {
    if count == 0 {
        return;
    }
    let step = count.min(2);
    let mut visible = std::collections::VecDeque::with_capacity(count + step);
    let mut total = 0usize;
    // Stop once one scroll step is known to be available. Keep a bounded
    // trailing window so a resize can still clamp an old offset at the end.
    for row in rows.take(offset.saturating_add(count + step)) {
        if visible.len() == count + step {
            visible.pop_front();
        }
        visible.push_back(row);
        total += 1;
    }
    let max = total.saturating_sub(count);
    let start = frame.lines.len();
    let skip = offset.min(max).saturating_sub(total - visible.len());
    for row in visible.into_iter().skip(skip).take(count) {
        row.push(frame);
    }
    if frame.lines.len() > start {
        frame
            .targets
            .scroll
            .push((start..frame.lines.len(), false, max, step));
    }
}

/// One-line task preview for task bodies. `Row::text` truncates with an
/// ellipsis at the remaining display width instead of wrapping into more rows.
fn summary_row(text: &str, w: usize, c: SemanticTokens) -> Option<Row> {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        return None;
    }
    let mut row = Row::new(w);
    row.text("  ", c.text.secondary);
    row.text(&compact, c.text.primary);
    Some(row)
}

fn window(frame: &mut Frame, rows: Vec<Row>, count: usize, offset: usize, detail: bool) {
    let start = frame.lines.len();
    let max = rows.len().saturating_sub(count);
    for row in rows.into_iter().skip(offset.min(max)).take(count) {
        row.push(frame)
    }
    if frame.lines.len() > start {
        frame
            .targets
            .scroll
            .push((start..frame.lines.len(), detail, max, count.clamp(1, 2)));
    }
}

fn paging(row: &mut Row, page: &Page, c: SemanticTokens) {
    if !page.previous.is_empty() {
        row.button(" ‹ ", c.syntax.path, Action::Next(false));
    }
    if !page.next.is_empty() {
        row.button(" › ", c.syntax.path, Action::Next(true));
    }
}

fn actions(view: &View, w: usize, c: SemanticTokens) -> Row {
    let mut row = Row::new(w);
    if view.saving {
        row.text(&tr("board-saving"), c.accent);
        return row;
    }
    if let Some(error) = view.write_error.or(view.error) {
        let retry = format!(" {} ", tr("board-refresh"));
        row.add(
            &tr(error),
            c.status.error,
            w.saturating_sub(retry.width()),
            None,
        );
        row.right(&retry, c.accent, Action::Refresh);
        return row;
    }
    paging(&mut row, view.current_page(), c);
    if view.tab == Tab::Tasks
        && let Some(id) = &view.selected
    {
        let active = view.task(id);
        insight::links(&mut row, view, active, c);
        let op = active.and_then(|t| match t.state.as_str() {
            "failed" => Some(("board-reopen", "board/reopen")),
            "blocked" => Some(("board-unblock", "board/unblock")),
            _ => None,
        });
        if let Some((label, method)) = op {
            if view.more {
                row.right(
                    &format!(" {} ", tr(label)),
                    c.accent,
                    Action::Write(method, id.clone()),
                );
            } else {
                let label = if row.remaining() >= 18 {
                    format!(" … {} ", tr("board-more"))
                } else {
                    " … ".into()
                };
                row.right(&label, c.text.secondary, Action::More);
            }
        }
    } else {
        if view.tab == Tab::Thread {
            insight::links(&mut row, view, view.thread.task.as_ref(), c);
        } else if view.tab == Tab::History {
            row.button(
                &format!(" ‹ {} ", tr("board-thread")),
                c.syntax.path,
                Action::Tab(Tab::Thread),
            );
            row.text(
                &format!(
                    " #{} · {} ",
                    view.selected.as_deref().unwrap_or_default(),
                    tr("board-readonly")
                ),
                c.text.secondary,
            );
        }
        row.right(
            &format!(" {} ", tr("board-refresh")),
            c.syntax.path,
            Action::Refresh,
        );
    }
    row
}

fn detail(view: &View, w: usize, available: usize, c: SemanticTokens, frame: &mut Frame) {
    let Some(id) = &view.selected else { return };
    if available == 0 {
        return;
    }
    // Keep the detail preview visually separated from the task list above.
    let separator = usize::from(available >= 2);
    if separator > 0 {
        frame.lines.push(Line::default());
    }
    let mut row = Row::new(w);
    row.text(&format!(" ▾ #{id} "), c.accent);
    row.text(&tr("board-details"), c.text.primary);
    let deps: Vec<_> = view
        .tasks
        .tasks
        .iter()
        .filter(|t| t.needs.contains(id))
        .collect();
    if !deps.is_empty() && row.remaining() > 20 {
        row.text(&format!("   {} ", tr("board-affects")), c.text.muted);
        for dep in deps {
            let label = format!(" #{}", dep.id);
            if row.remaining() < label.width() {
                break;
            }
            row.button(&label, c.syntax.path, Action::Jump(dep.id.clone()));
        }
    }
    row.push(frame);
    let mut rows = Vec::new();
    if let Some(task) = view.task(id) {
        let mut row = Row::new(w);
        if let Some(time) = task.created_at.as_deref().and_then(local_time) {
            row.text(&format!(" {time} "), c.text.muted);
        }
        row.text(&format!(" {} ", state_name(&task.state)), c.text.primary);
        if let Some(actor) = &task.actor {
            row.text(actor, c.accents.user);
        }
        rows.push(row);
        for text in [
            Some(task.text.as_str()),
            task.reason.as_deref(),
            task.result.as_deref(),
            task.revision_reason.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(row) = summary_row(text, w, c) {
                rows.push(row);
            }
        }
        insight::metadata(&mut rows, task, w, c);
        if !task.needs.is_empty() {
            let mut row = Row::new(w);
            row.text(&format!("  {} ", tr("board-needs")), c.text.muted);
            for need in &task.needs {
                row.button(
                    &format!(" #{need}"),
                    c.syntax.path,
                    Action::OpenThread(need.clone()),
                );
            }
            rows.push(row);
        }
    }
    if rows.is_empty() {
        let mut row = Row::new(w);
        row.text(
            &tr(if view.loading {
                "board-loading"
            } else {
                "board-empty"
            }),
            c.text.muted,
        );
        rows.push(row);
    }
    window(
        frame,
        rows,
        available.saturating_sub(1 + separator),
        view.detail_page.offset,
        true,
    );
}

pub(super) fn frame(view: &View, w: usize, height: usize, c: SemanticTokens) -> Frame {
    let mut frame = Frame::default();
    frame.targets.generation = view.generation;
    if height == 0 || w == 0 {
        return frame;
    }
    header(view, w, c).push(&mut frame);
    if height < 2 {
        return frame;
    }
    if !view.expanded {
        for task in view.collapsed_tasks() {
            if frame.lines.len() >= height {
                break;
            }
            collapsed_task_row(task, w, c).push(&mut frame);
        }
        return frame;
    }
    if height >= 3 {
        tabs(view, w, c).push(&mut frame);
    }
    let content_start = frame.lines.len();
    let available = height - content_start;
    let footer = usize::from(available >= 2);
    let count = available.saturating_sub(footer);
    match view.tab {
        Tab::Tasks => {
            let columns = usize::from(count >= 4 && w >= 50 && !view.tasks.tasks.is_empty());
            if columns > 0 {
                task_row(None, false, view.sort, w, c).push(&mut frame)
            }
            let left = count - columns;
            let details = if left >= 5 && view.selected.is_some() {
                // Reserve the separator row so the task preview keeps its body budget.
                (left / 3).clamp(2, 6) + 1
            } else {
                0
            };
            let list = left.saturating_sub(details);
            let mut rows = Vec::new();
            for task in &view.tasks.tasks {
                rows.push(task_row(
                    Some(task),
                    view.selected.as_ref() == Some(&task.id),
                    view.sort,
                    w,
                    c,
                ));
            }
            let visible = list.min(rows.len());
            window(&mut frame, rows, list, view.page.offset, false);
            if details > 0 {
                detail(view, w, left - visible, c, &mut frame)
            }
        }
        Tab::Thread | Tab::Activity | Tab::History => {
            insight::reading(&mut frame, view, w, count, c)
        }
        Tab::Inbox => {
            let rows = view
                .inbox
                .messages
                .iter()
                .map(|m| {
                    let mut row = message_header(m, w, c);
                    row.add(&m.text, c.text.primary, row.remaining(), None);
                    row
                })
                .collect();
            window(&mut frame, rows, count, view.current_page().offset, false)
        }
    }
    if count > 0 && frame.lines.len() == content_start {
        let mut row = Row::new(w);
        let empty = if view.loading {
            "board-loading"
        } else {
            "board-empty"
        };
        row.text(&tr(view.error.unwrap_or(empty)), c.text.muted);
        row.all(Action::Refresh);
        row.push(&mut frame);
    }
    if footer > 0 {
        actions(view, w, c).push(&mut frame);
    }
    frame
}
