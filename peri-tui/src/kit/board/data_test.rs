use super::*;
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
