use serde::Serialize;

use super::{ItemOrder, ResourcePage, ResourceWindow};

#[derive(Serialize)]
struct Row {
    id: String,
}

#[test]
fn a_full_page_reports_more_and_the_last_id() {
    let rows: Vec<Row> = ["a", "b", "c"]
        .into_iter()
        .map(|id| Row { id: id.to_owned() })
        .collect();
    let page = ResourcePage::from_rows(rows, 2, |row| &row.id);
    assert_eq!(page.data.len(), 2);
    assert!(page.has_more);
    assert_eq!(page.next_cursor.as_deref(), Some("b"));
}

#[test]
fn a_short_page_is_complete_and_an_empty_page_has_no_cursor() {
    let rows = vec![Row {
        id: "only".to_owned(),
    }];
    let page = ResourcePage::from_rows(rows, 2, |row| &row.id);
    assert!(!page.has_more);
    assert_eq!(page.next_cursor.as_deref(), Some("only"));

    let empty: ResourcePage<Row> = ResourcePage::from_rows(Vec::new(), 2, |row| &row.id);
    assert!(!empty.has_more);
    assert!(empty.next_cursor.is_none());
}

#[test]
fn page_serialization_carries_both_has_more_spellings() {
    let page = ResourcePage::new(vec![Row { id: "a".to_owned() }], false, Some("a".into()));
    let value = serde_json::to_value(&page).expect("page json");
    assert_eq!(value["object"], "list");
    assert_eq!(value["has_more"], false);
    assert_eq!(value["hasMore"], false);
    assert_eq!(value["nextCursor"], "a");
}

#[test]
fn the_window_fetch_limit_is_the_truncation_probe() {
    let window = ResourceWindow::desc(20);
    assert_eq!(window.order, ItemOrder::Desc);
    assert_eq!(window.fetch_limit(), 21);
    assert_eq!(ResourceWindow::desc(u32::MAX).fetch_limit(), u32::MAX);
}
