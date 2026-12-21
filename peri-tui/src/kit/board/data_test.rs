use super::*;
use peri_acp_types::board::Task;
#[test]
fn missing_cursor_reloads_first_page_and_preserves_filter() {
    let mut view = View {
        filter: 1,
        ..Default::default()
    };
    view.page.cursor = "gone".into();
    let old = view.clone();
    assert!(recover_missing_page(&mut view, &old));
    assert_eq!(view.filter, 1);
    assert!(view.current_page().cursor.is_empty());
    assert!(!recover_missing_page(&mut view, &old));
    let first = view.clone();
    assert!(!recover_missing_page(&mut view, &first));
}

#[test]
fn old_session_and_page_responses_cannot_replace_the_current_view() {
    let old = View::default();
    let mut new = View::default();
    new.change(Action::Toggle);
    publish(&mut new, &old, Err("old"));
    assert!(new.error.is_none());
    new.generation += 1;
    new.revision = old.revision;
    publish(&mut new, &old, Err("wrong workspace"));
    assert!(new.error.is_none());
    let current = new.clone();
    publish(&mut new, &current, Err("offline"));
    assert_eq!(new.error, Some("offline"));
}

#[test]
fn collapsed_summary_refresh_is_kept_and_bounded() {
    let old = View::default();
    let mut view = View::default();
    let tasks = (0..10)
        .map(|i| Task {
            id: i.to_string(),
            text: format!("task {i}"),
            state: match i % 4 {
                0 => "claimed",
                1 => "blocked",
                2 => "ready",
                _ => "failed",
            }
            .into(),
            ..Default::default()
        })
        .collect();
    publish(
        &mut view,
        &old,
        Ok(Refresh {
            tasks: Tasks {
                tasks,
                cursor: None,
                overview: None,
            },
            ..Default::default()
        }),
    );
    assert!(!view.expanded);
    assert!(!view.loading);
    let summary = view.summary.as_ref().unwrap();
    assert_eq!(summary.tasks.len(), 6);
    assert_eq!(summary.counts.total, 10);
    assert_eq!(summary.counts.ready, 2);
    assert_eq!(summary.counts.failed, 2);
    assert_eq!(summary.counts.claimed, 3);
    let collapsed = view.collapsed_tasks();
    assert_eq!(collapsed.len(), 6);
    assert_eq!(
        collapsed
            .iter()
            .map(|task| task.state.as_str())
            .collect::<Vec<_>>(),
        [
            "failed", "failed", "blocked", "blocked", "blocked", "claimed"
        ]
    );
    assert!(collapsed.iter().all(|task| task.state != "ready"));
}

#[test]
fn folded_badge_does_not_overwrite_paged_inbox() {
    let mut view = View::default();
    view.inbox_page.cursor = "next".into();
    view.inbox.messages.push(peri_acp_types::board::Message {
        id: "old".into(),
        ..Default::default()
    });
    let old = view.clone();
    publish(
        &mut view,
        &old,
        Ok(Refresh {
            inbox: Some(Messages {
                unread: Some(6),
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
    assert_eq!(view.inbox.unread, Some(6));
    assert_eq!(view.inbox.messages[0].id, "old");
    assert_eq!(view.inbox_page.cursor, "next");
}

#[test]
fn denied_or_late_history_never_leaves_private_text_in_view() {
    let mut view = View {
        expanded: true,
        tab: Tab::History,
        selected: Some("91".into()),
        ..Default::default()
    };
    let private = Messages {
        messages: vec![peri_acp_types::board::Message {
            text: "private".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    view.history = private.clone();
    let old = view.clone();
    publish(
        &mut view,
        &old,
        Ok(Refresh {
            tab_error: Some("board-denied"),
            ..Default::default()
        }),
    );
    assert!(view.history.messages.is_empty());
    view.change(Action::Tab(Tab::Thread));
    publish(
        &mut view,
        &old,
        Ok(Refresh {
            history: Some(private),
            ..Default::default()
        }),
    );
    assert!(view.history.messages.is_empty());
}

#[test]
fn losing_workspace_access_forgets_offscreen_tabs_and_click_targets() {
    let mut view = View {
        expanded: true,
        summary: Some(Summary::default()),
        selected: Some("private".into()),
        ..Default::default()
    };
    view.tasks.tasks.push(Task::default());
    view.thread
        .messages
        .push(peri_acp_types::board::Message::default());
    view.inbox = view.thread.clone();
    view.activity
        .events
        .push(peri_acp_types::board::ActivityEvent::default());
    let old = view.clone();
    publish(&mut view, &old, Err("board-denied"));
    assert_ne!(old.generation, view.generation);
    assert_eq!(view.error, Some("board-denied"));
    assert!(view.selected.is_none() && view.summary.is_none());
    assert!(view.tasks.tasks.is_empty() && view.thread.messages.is_empty());
    assert!(view.inbox.messages.is_empty() && view.activity.events.is_empty());
}

#[test]
fn expanding_an_otherwise_empty_board_still_shows_failed_alerts_only_on_default_first_page() {
    let mut tasks = Tasks {
        cursor: Some("more".into()),
        overview: Some(peri_acp_types::board::Overview {
            attention: vec![Task {
                id: "7".into(),
                state: "failed".into(),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut view = View {
        filter: 2,
        ..Default::default()
    };
    include_failures(&mut tasks, &view);
    assert!(tasks.tasks.is_empty());
    view.filter = 0;
    view.page.cursor = "later".into();
    include_failures(&mut tasks, &view);
    assert!(tasks.tasks.is_empty());
    view.page.cursor.clear();
    include_failures(&mut tasks, &view);
    include_failures(&mut tasks, &view);
    assert_eq!(tasks.tasks.len(), 1);
    assert_eq!(tasks.tasks[0].id, "7");
    assert_eq!(tasks.cursor.as_deref(), Some("more"));
}
