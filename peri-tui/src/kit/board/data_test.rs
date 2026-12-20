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
