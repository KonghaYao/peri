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

#[test]
fn only_explicit_clicks_on_the_displayed_buttons_make_a_decision() {
    use OverlayAction::{Back, Confirm};
    let area = Rect::new(10, 5, 40, 10);
    let buttons =
        crate::overlay::actions("确认", "返回", &peri_theme::builtin::dark_theme()).layout(area);
    let dialog = Dialog::for_frame(Some(area));
    let action = |event| dialog.decision(&Event::Mouse(event), Some(buttons));
    assert_eq!(action(click(9, 7)), None);
    assert_eq!(action(click(50, 7)), None);
    assert_eq!(action(click(11, 5)), None);
    assert_eq!(action(click(11, 14)), None);
    assert_eq!(action(click(12, 12)), Some(Confirm));
    assert_eq!(action(click(17, 12)), Some(Confirm));
    assert_eq!(action(click(19, 12)), None);
    assert_eq!(action(click(20, 12)), Some(Back));
    assert_eq!(action(click(25, 12)), Some(Back));
    assert_eq!(action(click(26, 12)), None);
    assert_eq!(action(click(20, 8)), None);
    assert!(dialog.owns_click(&Event::Mouse(click(11, 5))));
    assert!(!dialog.owns_click(&Event::Mouse(click(9, 7))));
    for kind in [
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::Down(MouseButton::Right),
        MouseEventKind::ScrollDown,
        MouseEventKind::Moved,
    ] {
        assert_eq!(
            action(MouseEvent {
                kind,
                ..click(20, 12)
            }),
            None
        );
    }
    assert!(
        dialog.is_open(),
        "the host must validate the snapshot before closing"
    );
}

#[test]
fn decisions_require_explicit_keypresses_and_clicks_require_a_measured_frame() {
    let mut dialog = Dialog::for_frame(None);
    let enter = KeyEvent::from(KeyCode::Enter);
    let esc = KeyEvent::from(KeyCode::Esc);
    assert_eq!(dialog.decision(&Event::Mouse(click(0, 0)), None), None);
    assert_eq!(
        dialog.decision(&Event::Key(enter), None),
        Some(OverlayAction::Confirm)
    );
    assert_eq!(
        dialog.decision(&Event::Key(esc), None),
        Some(OverlayAction::Back)
    );
    for key in [enter, esc] {
        for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
            assert_eq!(
                dialog.decision(&Event::Key(KeyEvent { kind, ..key }), None),
                None
            );
        }
        assert_eq!(
            dialog.decision(
                &Event::Key(KeyEvent {
                    modifiers: KeyModifiers::CONTROL,
                    ..key
                }),
                None
            ),
            None
        );
    }
    dialog.set_dismissible(false);
    assert_eq!(dialog.decision(&Event::Key(esc), None), None);
    dialog.close();
    assert_eq!(dialog.decision(&Event::Key(enter), None), None);
}
