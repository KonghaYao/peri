use super::*;
use ratatui::crossterm::event::KeyModifiers;
use ratatui::widgets::Paragraph;

fn click(x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        column: x,
        row: y,
        kind: MouseEventKind::Down(MouseButton::Left),
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn dialog_owns_background_before_draw_and_consumes_dismissal() {
    let mut dialog = Dialog::default();
    let area = Rect::new(2, 1, 8, 3);
    let mut buf = Buffer::empty(Rect::new(0, 0, 12, 6));
    Paragraph::new("underlay").render(Rect::new(2, 2, 8, 1), &mut buf);
    let frame = OverlayFrame::new("Demo");
    assert_eq!(dialog.render(&frame, area, &mut buf), None);
    assert_eq!(buf[(2, 2)].symbol(), "u");
    dialog.open();
    assert_eq!(dialog.mouse(click(2, 2)), DialogRoute::Consumed);
    assert_eq!(
        dialog.render(&frame, area, &mut buf),
        Some(Rect::new(2, 2, 8, 1))
    );
    assert_eq!(buf[(2, 2)].symbol(), " ");
    assert_eq!(dialog.mouse(click(2, 1)), DialogRoute::Consumed);
    assert_eq!(dialog.mouse(click(2, 2)), DialogRoute::Content);
    let mut wheel = click(0, 2);
    wheel.kind = MouseEventKind::ScrollDown;
    assert_eq!(dialog.mouse(wheel), DialogRoute::Consumed);
    assert_eq!(dialog.mouse(click(0, 2)), DialogRoute::Dismissed);
    assert_eq!(dialog.mouse(click(0, 2)), DialogRoute::Background);
}

#[test]
fn explicit_decisions_block_escape_and_outside_clicks() {
    let mut dialog = Dialog::default();
    let escape = KeyEvent::from(KeyCode::Esc);
    dialog.open();
    dialog.set_dismissible(false);
    let area = Rect::new(1, 1, 10, 5);
    let mut buf = Buffer::empty(area);
    assert!(
        dialog
            .render(&OverlayFrame::new("Decision"), area, &mut buf)
            .is_some()
    );
    assert_eq!(dialog.mouse(click(0, 0)), DialogRoute::Consumed);
    assert_eq!(dialog.key(escape), DialogRoute::Consumed);
    assert_eq!(dialog.key(KeyCode::Tab.into()), DialogRoute::Content);
    dialog.set_dismissible(true);
    assert_eq!(dialog.key(escape), DialogRoute::Dismissed);
    assert_eq!(dialog.key(escape), DialogRoute::Background);
}
