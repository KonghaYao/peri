//! Scoped counts, progress, unread status and the folded attention list.
use super::insight::worker_label;
use super::*;

fn count_entry(n: u64, key: &str) -> String {
    format!(" · {n} {}", state_name(key))
}

fn push_count(row: &mut Row, n: u64, key: &str, color: Color, end_width: usize) {
    let entry = count_entry(n, key);
    if entry.width() <= row.remaining().saturating_sub(end_width) {
        row.text(&entry, color);
    }
}

/// Collapsed bar keeps blocked and claimed visible; narrow widths fall back to
/// the same icons and colors as expanded task rows instead of dropping them.
fn compact_counts(
    row: &mut Row,
    mut labels: Vec<(u64, &'static str, Color)>,
    end_width: usize,
    c: SemanticTokens,
    global: bool,
) {
    labels.sort_by_key(|(_, key, _)| match *key {
        "failed" if global => 0,
        "blocked" => 1,
        "claimed" => 2,
        _ => 3,
    });
    let critical = |key: &str| matches!(key, "blocked" | "claimed") || (global && key == "failed");
    let live: Vec<_> = labels
        .iter()
        .filter(|(_, key, _)| global || critical(key))
        .copied()
        .collect();
    let full: usize = live
        .iter()
        .map(|(n, key, _)| count_entry(*n, key).width())
        .sum();
    if full <= row.remaining().saturating_sub(end_width) {
        for (n, key, color) in labels {
            push_count(row, n, key, color, end_width);
        }
        return;
    }
    for (n, key, _) in live {
        let (icon, color) = state_marker(key, c);
        let entry = format!(" {icon} {n}");
        if entry.width() <= row.remaining().saturating_sub(end_width) {
            row.text(&entry, color);
        }
    }
    for (n, key, color) in labels {
        if !global && !critical(key) {
            push_count(row, n, key, color, end_width);
        }
    }
}

pub(super) fn header(view: &View, w: usize, c: SemanticTokens) -> Row {
    let mut row = Row::new(w);
    row.line = row.line.style(Style::default().bg(c.surface.raised));
    let action = if view.expanded {
        "board-collapse"
    } else {
        "board-expand"
    };
    let end = if w < 52 && view.summary.as_ref().is_some_and(|s| s.global) {
        String::new()
    } else {
        format!(" {} ", tr(action))
    };
    let end_width = end.width();
    row.text(
        if view.expanded {
            " ▾ Board "
        } else {
            " ▸ Board "
        },
        c.accent,
    );
    let available = |row: &Row| row.remaining().saturating_sub(end_width);
    if let Some(data) = &view.summary {
        let counts = &data.counts;
        if w >= 80 && !data.channel.is_empty() {
            let channel = fit(&data.channel, 16);
            row.text(&format!("/ {channel}  │ "), c.text.muted);
        }
        let total = if data.global {
            let percent = (u128::from(counts.completed) * 100)
                .checked_div(u128::from(counts.total))
                .unwrap_or(0);
            if w >= 58 && counts.total > 0 {
                format!("✓ {}/{} {percent}%", counts.completed, counts.total)
            } else {
                format!("✓ {}/{}", counts.completed, counts.total)
            }
        } else if w >= 64 {
            format!("{} {}", counts.total, tr("board-page"))
        } else {
            format!("{}{}", counts.total, tr("board-page-short"))
        };
        row.add(
            &total,
            c.text.primary,
            total.width().min(available(&row)),
            None,
        );
        let badge = if view.inbox_error.is_some() {
            Some((" ✉ !".to_owned(), c.status.warning))
        } else {
            view.inbox
                .unread
                .filter(|n| *n > 0)
                .map(|n| (format!(" ✉ {n}"), c.accent))
        };
        if let Some((badge, color)) = badge
            && available(&row) >= badge.width()
        {
            row.text(&badge, color);
        }
        let cells = [
            (counts.completed, "completed"),
            (counts.claimed, "claimed"),
            (counts.waiting, "waiting"),
            (counts.ready, "ready"),
            (counts.blocked, "blocked"),
            (counts.failed, "failed"),
            (counts.canceled, "canceled"),
        ];
        let mut labels: Vec<_> = cells
            .into_iter()
            .filter(|(n, state)| *n > 0 && (*state != "completed" || (!data.global && w >= 64)))
            .map(|(n, state)| (n, state, state_color(state, c)))
            .collect();
        if view.expanded && !data.global {
            let needed: usize = labels
                .iter()
                .map(|(n, key, _)| count_entry(*n, key).width())
                .sum();
            if needed > available(&row) {
                labels.sort_by_key(|(_, key, _)| match *key {
                    "failed" => 0,
                    "blocked" => 1,
                    "claimed" => 2,
                    _ => 3,
                });
            }
            for (n, key, color) in labels {
                push_count(&mut row, n, key, color, end_width);
            }
        } else {
            compact_counts(&mut row, labels, end_width, c, data.global);
        }
    }
    if let Some(error) = view.error {
        let label = format!(" {}", tr(error));
        if available(&row) > 1 {
            row.add(&label, c.status.error, available(&row), None)
        }
    } else if view.summary.is_none() || view.loading {
        let label = format!(" {}", tr("board-loading"));
        if label.width() <= available(&row) {
            row.text(&label, c.text.muted)
        }
    }
    row.right(&end, c.accent, Action::Toggle);
    row.all(Action::Toggle);
    row
}

pub(super) fn tabs(view: &View, w: usize, c: SemanticTokens) -> Row {
    let mut row = Row::new(w);
    let tab_defs = [
        (Tab::Tasks, "board-tasks"),
        (Tab::Activity, "board-activity"),
        (Tab::Thread, "board-thread"),
        (Tab::Inbox, "board-inbox"),
    ];
    for (tab, key) in tab_defs {
        if tab == Tab::Inbox && w >= 64 {
            row.text("│", c.text.muted);
        }
        let mut label = format!(" {} ", tr(key));
        if tab == Tab::Inbox
            && let Some(n) = view.inbox.unread
            && n > 0
            && w >= 64
        {
            label.push_str(&n.to_string())
        }
        let active = view.tab == tab || (tab == Tab::Thread && view.tab == Tab::History);
        let color = if active { c.accent } else { c.text.secondary };
        row.button(&label, color, Action::Tab(tab));
        if active && let Some(span) = row.line.spans.last_mut() {
            span.style = span
                .style
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        }
        if w >= 80 {
            row.text("  ", c.text.muted)
        }
    }
    if matches!(view.tab, Tab::History | Tab::Thread)
        && let Some(id) = &view.selected
    {
        row.text(&format!(" #{id} "), c.syntax.path);
        if view.tab == Tab::History {
            row.text(&tr("board-readonly"), c.accent);
        }
    }
    if view.tab == Tab::Tasks {
        let filter = if view.filter == 0 {
            format!("{} ▾", tr("board-open"))
        } else {
            state_name(STATES[view.filter])
        };
        let filter = if row.remaining() < filter.width() + 2 {
            if view.filter == 0 {
                "▽ ".to_owned()
            } else {
                "▼ ".to_owned()
            }
        } else {
            format!("{filter} ")
        };
        row.add(
            "",
            c.text.muted,
            row.remaining().saturating_sub(filter.width()),
            None,
        );
        row.button(&filter, c.accent, Action::Filter);
    }
    row
}

pub(super) fn collapsed_task_row(task: &Task, w: usize, c: SemanticTokens) -> Row {
    let mut row = Row::new(w);
    let (icon, fg) = state_marker(&task.state, c);
    row.all(Action::Jump(task.id.clone()));
    row.text(" └ ", fg);
    row.text(&state_label(&task.state, icon, w >= 50), fg);
    row.text(&format!(" #{} ", task.id), fg);
    let action = if w >= 50 {
        format!(" {} › ", tr("board-view-task"))
    } else {
        " › ".to_owned()
    };
    let budget = row.remaining().saturating_sub(action.width());
    let live = if task.state == "claimed" {
        worker_label(task)
    } else {
        None
    };
    let hint = live
        .as_deref()
        .or(task.reason.as_deref())
        .or(task.revision_reason.as_deref())
        .unwrap_or("")
        .trim();
    let text = if hint.is_empty() || budget < 12 {
        task.text.clone()
    } else {
        let title = fit(
            &task.text,
            budget.saturating_sub(hint.width() + 5).max(budget / 3),
        );
        format!("{title}  ·  {hint}")
    };
    row.add(
        &text,
        task_title_color(&task.state, c),
        row.remaining().saturating_sub(action.width()),
        None,
    );
    row.right(&action, c.syntax.path, Action::Jump(task.id.clone()));
    row
}
