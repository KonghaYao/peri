//! Read-only projections. The ACP host controls session access. Board contents
//! never become composer text and only the public task id is sent back.
use super::*;
use peri_acp_types::board::Worker;

fn elapsed(ms: u64) -> String {
    let secs = ms / 1000;
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

fn status(task: &Task, worker: &Worker) -> Option<String> {
    if task.state != "claimed" || !worker.active {
        return Some(tr("board-idle"));
    }
    match worker.activity.as_deref() {
        Some("loading") => Some(tr("board-loading")),
        // Tool names stay hidden from task rows and tables; only elapsed time is shown.
        _ => None,
    }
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
            "{} · {}",
            actor_label(actor(task).unwrap_or("—")),
            tr("board-unknown-activity")
        ));
    }
    let worker = task.worker.as_ref()?;
    let mut parts = vec![short_worker_id(&worker.agent_id)];
    if let Some(status) = status(task, worker) {
        parts.push(status);
    }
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
    // Keep the assignment recognizable while showing live elapsed progress.
    if let Some(worker) = task
        .worker
        .as_ref()
        .filter(|_| task.state == "claimed" && !remote_claim(task))
        && width >= 18
    {
        let elapsed = elapsed(worker.elapsed_ms);
        let live = status(task, worker)
            .map(|status| format!("{status} · {elapsed}"))
            .unwrap_or(elapsed);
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
    let reserve = if matches!(task.state.as_str(), "failed" | "blocked") {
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
}

pub(super) fn reading(frame: &mut Frame, view: &View, w: usize, count: usize, c: SemanticTokens) {
    let offset = view.current_page().offset;
    text_window(
        frame,
        offset,
        count,
        view.history
            .messages
            .iter()
            .flat_map(|m| thread_rows(m, w, c)),
    );
}
