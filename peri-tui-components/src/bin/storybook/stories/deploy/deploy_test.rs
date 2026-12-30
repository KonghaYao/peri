use super::*;
use ratatui::crossterm::event::KeyModifiers;

fn draw(preview: &mut Preview, width: u16, height: u16) -> Buffer {
    let area = Rect::new(5, 3, width, height);
    let mut buf = Buffer::empty(area);
    preview.render(area, &mut buf);
    buf
}

fn find(buf: &Buffer, label: &str) -> MouseEvent {
    for row in buf.area.rows() {
        let text: String = row.positions().map(|pos| buf[pos].symbol()).collect();
        if let Some(start) = text.find(label) {
            let column = row.x + text[..start].chars().count() as u16;
            return MouseEvent {
                column,
                row: row.y,
                kind: MouseEventKind::Down(MouseButton::Left),
                modifiers: KeyModifiers::NONE,
            };
        }
    }
    panic!("missing {label:?} in {buf:?}");
}

#[test]
fn replay_keys_across_all_five_controls() {
    use KeyCode::*;
    let mut preview = Preview::new(0, 0, "", Focus::Projects);
    draw(&mut preview, 76, 20);
    for key in [
        Down,
        Down,
        Tab,
        Right,
        Tab,
        Char('f'),
        Char('i'),
        Char('x'),
        Tab,
        Down,
        Enter,
    ] {
        assert!(preview.key(key.into()), "{key:?}");
        draw(&mut preview, 76, 20);
    }
    assert_eq!(preview.projects.highlighted(), 2);
    assert_eq!(preview.env, 1);
    assert_eq!(preview.filter.value(), "fix");
    assert!(preview.modal());
    let selected = preview.fixtures.get(preview.table.highlighted()).unwrap();
    assert_eq!(selected.branch, "fix/retries");
    let feedback = format!("Redeployed {}", selected.id);
    assert!(preview.key(Tab.into()));
    assert!(preview.key(Down.into()));
    assert!(preview.key(Enter.into()));
    assert!(!preview.modal());
    assert!(matches!(preview.focus, Focus::Table));
    find(&draw(&mut preview, 76, 20), &feedback);
    assert!(!preview.key(Esc.into()));
}

#[test]
fn clicks_use_painted_tabs_rows_and_modal_actions() {
    let mut preview = Preview::new(0, 0, "", Focus::Projects);
    let buf = draw(&mut preview, 70, 19);
    let other_project = find(&buf, "dashboard");
    assert!(preview.mouse(find(&buf, "checkout")));
    let buf = draw(&mut preview, 70, 19);
    assert!(preview.mouse(find(&buf, "Preview")));
    let buf = draw(&mut preview, 70, 19);
    let target = find(&buf, "fix/retries");
    assert!(preview.mouse(target));
    assert!(preview.modal());
    draw(&mut preview, 70, 19);
    assert!(preview.mouse(other_project));
    assert!(!preview.modal());
    assert_eq!(
        preview.projects.highlighted(),
        2,
        "backdrop click must not leak"
    );
    let buf = draw(&mut preview, 70, 19);
    assert!(preview.mouse(find(&buf, "fix/retries")));
    let buf = draw(&mut preview, 70, 19);
    assert!(preview.mouse(find(&buf, "Redeploy")));
    assert!(!preview.modal());
    find(&draw(&mut preview, 70, 19), "Redeployed");
}

#[test]
fn empty_filter_and_resize_cannot_activate_a_stale_build() {
    let mut preview = Preview::new(0, 1, "", Focus::Projects);
    let buf = draw(&mut preview, 65, 16);
    assert!(preview.mouse(find(&buf, "Filter")));
    assert!(preview.key(KeyCode::Char('q').into()));
    let buf = draw(&mut preview, 65, 16);
    assert!(!preview.mouse(find(&buf, "No deployments match.")));
    assert!(!preview.modal());
    assert!(preview.key(KeyCode::Esc.into()));
    assert_eq!(preview.filter.value(), "");
    let old_target = find(&draw(&mut preview, 65, 16), "fix/cart-total");
    draw(&mut preview, 18, 5);
    assert!(!preview.mouse(old_target));
    assert!(!preview.modal());
    assert!(preview.key(KeyCode::Enter.into()));
    for (width, height) in [(18, 5), (26, 8), (40, 10), (89, 24)] {
        draw(&mut preview, width, height);
    }
    assert!(preview.key(KeyCode::Esc.into()));
    assert!(!preview.modal());
}
