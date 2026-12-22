//! Read-only projections. The ACP host controls session access. Board contents
//! never become composer text and only the public task id is sent back.
use super::*;
use peri_acp_types::board::{ActivityEvent, Worker};

fn elapsed(ms: u64) -> String {
    let secs = ms / 1000;
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

fn activity(task: &Task, worker: &Worker) -> String {
    if task.state != "claimed" || !worker.active {
        return tr("board-idle");
    }
    match worker.activity.as_deref() {
        Some("loading") => tr("board-loading"),
        None | Some("running" | "") => tr("board-claimed"),
        Some(name) => name.to_owned(),
    }
}

fn attempt(task: &Task) -> u64 {
    task.worker
        .as_ref()
        .map_or(task.epoch, |w| task.epoch.max(w.attempt))
}

// A durable binding can outlive a lease. Never attribute a new remote claim
// to the last local worker, or report its old tool and elapsed time as live.
fn remote_claim(task: &Task) -> bool {
    task.state == "claimed"
        && !task
            .worker
            .as_ref()
            .is_some_and(|w| w.active && (task.epoch == 0 || w.attempt == task.epoch))
}

pub(super) fn actor(task: &Task) -> Option<&str> {
    if remote_claim(task) {
        return task.claimant.as_deref().or(task.actor.as_deref());
    }
    task.worker
        .as_ref()
        .map(|worker| worker.agent_id.as_str())
        .filter(|name| !name.is_empty())
        .or(task.actor.as_deref())
}

const WORKER_ID_WIDTH: usize = 8;

/// Worker ids are raw UUID suffixes. Keep a short tail so rows stay compact;
/// task details still show the full id.
fn short_worker_id(id: &str) -> String {
    let clean = id.replace(char::is_control, " ");
    if clean.width() <= WORKER_ID_WIDTH {
        return clean;
    }
    format!(
        "…{}",
        peri_tui_components::text::suffix_by_width(&clean, WORKER_ID_WIDTH - 1)
    )
}

pub(super) fn worker_label(task: &Task) -> Option<String> {
    if remote_claim(task) {
        if task.epoch == 0 && task.worker.is_none() {
            return None;
        }
        return Some(format!(
            "{} · {} {} · {}",
            actor_label(actor(task).unwrap_or("—")),
            tr("board-attempt"),
            attempt(task),
            tr("board-unknown-activity")
        ));
    }
    let worker = task.worker.as_ref()?;
    let mut parts = vec![short_worker_id(&worker.agent_id)];
    let status = activity(task, worker);
    if status != tr("board-claimed") {
        parts.push(status);
    }
    parts.push(format!("{} {}", tr("board-attempt"), attempt(task)));
    parts.push(elapsed(worker.elapsed_ms));
    Some(parts.join(" · "))
}

fn kind(name: &str) -> String {
    match name {
        "review" | "verification" | "implementation" | "investigation" | "research" => {
            tr(&format!("board-kind-{name}"))
        }
        _ => name.to_owned(),
    }
}

pub(super) fn task_label(task: &Task, width: usize) -> String {
    // Keep the assignment recognizable even when the worker changes tools.
    if let Some(worker) = task
        .worker
        .as_ref()
        .filter(|_| task.state == "claimed" && !remote_claim(task))
        && width >= 18
    {
        let live = format!(
            "{} · {} · ×{}",
            activity(task, worker),
            elapsed(worker.elapsed_ms),
            attempt(task)
        );
        let budget = width.saturating_sub(live.width() + 3).max(6);
        return format!("{} · {live}", fit(&task.text, budget));
    }
    if let Some(label) = task.kind.as_deref()
        && width >= 22
    {
        return format!("{} · {}", fit(&kind(label), width / 3), task.text);
    }
    task.text.clone()
}

pub(super) fn metadata(rows: &mut Vec<Row>, task: &Task, w: usize, c: SemanticTokens) {
    if let Some(worker) = &task.worker {
        let mut row = Row::new(w);
        row.text("  ", c.text.muted);
        row.text(&worker_label(task).unwrap_or_default(), c.accent);
        if !remote_claim(task)
            && let Some(stamp) = worker.started_at.as_deref().and_then(local_time)
        {
            row.text(
                &format!(" · {} {stamp}", tr("board-start")),
                c.text.secondary,
            );
        }
        rows.push(row);
    } else if task.epoch > 0 {
        let mut row = Row::new(w);
        row.text(
            &format!("  {} {}", tr("board-attempt"), task.epoch),
            c.accent,
        );
        rows.push(row);
    }
    if let Some(label) = task.kind.as_deref() {
        let mut row = Row::new(w);
        row.text(&format!("  {} ", tr("board-kind")), c.text.muted);
        row.text(&kind(label), c.text.primary);
        rows.push(row);
    }
    for (label, value) in [
        (
            "board-agent",
            task.worker
                .as_ref()
                .filter(|_| !remote_claim(task))
                .map(|worker| worker.agent_id.as_str()),
        ),
        ("board-creator", Some(task.creator.as_str())),
        ("board-owner", Some(task.owner.as_str())),
        ("board-assignee", task.assignee.as_deref()),
        ("board-claimant", task.claimant.as_deref()),
        (
            "board-session",
            task.worker
                .as_ref()
                .map(|worker| worker.session_id.as_str()),
        ),
    ] {
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            let mut row = Row::new(w);
            row.text(&format!("  {} ", tr(label)), c.text.muted);
            if label == "board-session" {
                row.button(value, c.syntax.path, Action::Tab(Tab::History));
            } else {
                row.text(value, c.accents.user);
            }
            rows.push(row);
        }
    }
}

pub(super) fn links(row: &mut Row, view: &View, task: Option<&Task>, c: SemanticTokens) {
    let Some(task) = task else { return };
    let reserve = if view.tab == Tab::Thread {
        tr("board-refresh").width() + 2
    } else if matches!(task.state.as_str(), "failed" | "blocked") {
        if view.more { 16 } else { 5 }
    } else {
        0
    };
    if task
        .worker
        .as_ref()
        .is_some_and(|worker| !worker.session_id.is_empty())
    {
        let text = format!(" {} › ", tr("board-session"));
        if row.remaining() >= text.width() + reserve {
            row.button(&text, c.syntax.path, Action::Tab(Tab::History));
        }
    }
    if view.tab == Tab::Tasks
        && (task.result.is_some()
            || task.reason.is_some()
            || task.revision_reason.is_some()
            || task.replies > 0)
    {
        let text = format!(" {} › ", tr("board-evidence"));
        if row.remaining() >= text.width() + reserve {
            row.button(&text, c.syntax.path, Action::OpenThread(task.id.clone()));
        }
    }
}

fn event_label(event: &ActivityEvent) -> String {
    match event.kind.as_str() {
        "task.created" | "task.assigned" | "task.needs_changed" | "task.ready" | "task.claimed"
        | "task.released" | "task.expired" | "task.completed" | "task.failed" | "task.blocked"
        | "task.unblocked" | "task.canceled" | "task.reopened" | "task.revised"
        | "task.invalidated" | "message.posted" | "message.edited" | "message.deleted" => tr(
            &format!("board-event-{}", event.kind.replace(['.', '_'], "-")),
        ),
        other => other.to_owned(),
    }
}

fn event_rows(
    event: &ActivityEvent,
    w: usize,
    c: SemanticTokens,
) -> impl Iterator<Item = Row> + '_ {
    let mut row = Row::new(w);
    if let Some(time) = local_time(&event.created_at) {
        row.text(&format!(" {time} "), c.text.muted);
    }
    row.text(&format!("#{} ", event.task_id), c.syntax.path);
    let color = match event.kind.as_str() {
        "task.failed" | "task.expired" => c.status.error,
        "task.blocked" | "task.invalidated" => c.status.warning,
        "task.completed" => c.status.success,
        _ => c.accent,
    };
    row.text(&event_label(event), color);
    if let Some(epoch) = event.epoch.filter(|n| *n > 0) {
        row.text(&format!(" ×{epoch}"), c.text.muted);
    }
    if let Some(actor) = &event.actor {
        row.text(&format!(" {}", actor_label(actor)), c.accents.user);
    }
    if !event.text.is_empty() {
        row.text(" · ", c.text.muted);
    }
    // A multi-page result must not bury the rest of the timeline. Open its
    // thread to read the full text, including evidence split across replies.
    let mut rows = wrapped(row, &event.text, w, c);
    let first = rows.next();
    let mut second = rows.next();
    if let Some(row) = &mut second
        && rows.next().is_some()
        && let Some(span) = row.line.spans.last_mut()
    {
        let width = w.saturating_sub(2);
        span.content = fit(&format!("{}…", span.content), width).into();
    }
    first.into_iter().chain(second).map(move |mut row| {
        if !event.task_id.is_empty() {
            row.all(Action::OpenThread(event.task_id.clone()));
        }
        row
    })
}

fn result_rows(task: &Task, w: usize, c: SemanticTokens) -> impl Iterator<Item = Row> + '_ {
    [
        ("board-revision", task.revision_reason.as_deref()),
        ("board-reason", task.reason.as_deref()),
        ("board-result", task.result.as_deref()),
    ]
    .into_iter()
    .filter_map(|(label, text)| text.map(|text| (label, text)))
    .flat_map(move |(label, text)| {
        let mut row = Row::new(w);
        row.text(&format!(" {} · ", tr(label)), c.accent);
        wrapped(row, text, w, c)
    })
}

pub(super) fn reading(frame: &mut Frame, view: &View, w: usize, count: usize, c: SemanticTokens) {
    let offset = view.current_page().offset;
    match view.tab {
        Tab::Activity => text_window(
            frame,
            offset,
            count,
            view.activity
                .events
                .iter()
                .flat_map(|e| event_rows(e, w, c)),
        ),
        Tab::History => text_window(
            frame,
            offset,
            count,
            view.history
                .messages
                .iter()
                .flat_map(|m| thread_rows(m, w, c)),
        ),
        Tab::Thread => {
            let evidence = view
                .thread
                .task
                .iter()
                .filter(|_| view.thread_page.cursor.is_empty())
                .flat_map(|task| result_rows(task, w, c));
            let mut messages = view.thread.messages.iter().peekable();
            let root = messages.next_if(|message| Some(&message.id) == view.selected.as_ref());
            let root = root.into_iter().flat_map(|m| thread_rows(m, w, c));
            let replies = messages.flat_map(|m| thread_rows(m, w, c));
            text_window(frame, offset, count, root.chain(evidence).chain(replies));
        }
        _ => {}
    }
}
