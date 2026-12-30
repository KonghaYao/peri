use super::*;
use ratatui::crossterm::event::KeyModifiers;

fn click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        column,
        row,
        kind: MouseEventKind::Down(MouseButton::Left),
        modifiers: KeyModifiers::NONE,
    }
}

fn draw(view: &mut Preview, area: Rect) -> String {
    let mut buf = Buffer::empty(area);
    view.render(area, &mut buf);
    buf.content.iter().map(|cell| cell.symbol()).collect()
}

#[test]
fn outside_press_cancels_the_menu_before_toggling_a_target() {
    let area = Rect::new(0, 0, 60, 22);
    let mut view = Preview::new(true);
    assert!(draw(&mut view, area).contains("Tokyo"));
    let production = click(21, 5);
    assert!(view.mouse(production));
    assert!(!view.modal());
    assert!(draw(&mut view, area).contains("tui-web-production.example"));
    assert!(view.mouse(production));
    assert!(!draw(&mut view, area).contains("tui-web-production.example"));
    assert!(view.mouse(click(21, 6)));
    assert!(draw(&mut view, area).contains("Choose at least one environment"));
}

#[test]
fn compact_header_and_tab_reach_controls_outside_the_old_viewport() {
    let area = Rect::new(1, 2, 18, 5);
    let mut view = Preview::new(false);
    assert!(draw(&mut view, area).contains("Environments"));
    assert!(view.mouse(click(16, 2)));
    assert!(draw(&mut view, area).contains("Strategy"));
    assert!(view.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)));
    assert!(draw(&mut view, area).contains("Region"));
    assert!(view.mouse(click(8, 3)));
    assert!(draw(&mut view, area).contains("Tokyo"));
    assert!(view.mouse(click(8, 6)));
    assert!(draw(&mut view, Rect::new(0, 0, 62, 22)).contains("Canary  ·  hnd1"));
}
