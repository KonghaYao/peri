use super::*;
use crate::acp_client::client::execution_targets::{Proposal, Targets};
use ratatui_kit::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent};
use std::sync::Arc;

fn data() -> workspace::ViewState {
    let targets = vec![
        Target {
            target_id: "local".into(),
            transport: "local".into(),
            root: "/home/project".into(),
            start_dir: ".".into(),
            host: None,
        },
        Target {
            target_id: "api".into(),
            transport: "ssh".into(),
            root: "/srv/项目".into(),
            start_dir: "a b".into(),
            host: Some("builder".into()),
        },
    ];
    let page = Targets {
        enabled: true,
        active_target: "local".into(),
        workspace_epoch: 3,
        cwd: "/home/project".into(),
        targets,
        proposal: Some(Proposal {
            target_id: "api".into(),
            request_id: "req".into(),
        }),
    };
    let mut view = workspace::ViewState::default();
    view.page = Some(Arc::new(page));
    view
}

fn click(x: u16, y: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn rows_only_select_and_the_visible_button_confirms_the_rendered_directory() {
    let theme = THEME_ATOM.state();
    let area = Rect::new(8, 5, 82, 15);
    let view = data();
    let drawn = layout(&theme.read(), area, &view, None, None);
    let n = drawn.rows.len();
    assert_eq!(drawn.selected, 1);
    assert!(
        drawn
            .rows
            .iter()
            .any(|l| l.to_string().contains("SSH · builder · /srv/项目/a b"))
    );
    assert_eq!(drawn.handle(&click(9, 7), area), Some(Action::Select(0)));
    assert_eq!(drawn.handle(&click(9, 8), area), Some(Action::Select(1)));
    assert_eq!(drawn.handle(&click(0, 0), area), Some(Action::Close));
    let bottom = area.y + n as u16;
    assert_eq!(
        drawn.handle(&click(area.x + drawn.controls.confirm.0, bottom), area),
        Some(Action::Switch)
    );
    assert_eq!(
        drawn.handle(&click(area.x + drawn.controls.back.0, bottom), area),
        Some(Action::Close)
    );
    assert_eq!(drawn.handle(&click(area.x, bottom), area), None);
    let active = layout(&theme.read(), area, &view, Some("local"), None);
    assert_eq!(active.primary, None);
}

#[test]
fn busy_or_clipped_destination_does_not_accept_enter_or_confirm() {
    let theme = THEME_ATOM.state();
    for (area, busy) in [
        (Rect::new(0, 0, 72, 10), true),
        (Rect::new(0, 0, 12, 5), false),
    ] {
        let drawn = layout(
            &theme.read(),
            area,
            &data(),
            None,
            busy.then_some("workspace-busy"),
        );
        let n = drawn.rows.len();
        assert_eq!(
            drawn.handle(
                &Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                area
            ),
            None
        );
        assert_eq!(
            drawn.handle(&click(drawn.controls.confirm.0, n as u16), area),
            None
        );
    }
}

#[test]
fn errors_expose_only_refresh_and_close() {
    let mut view = data();
    view.error = Some("diagnostic".into());
    let theme = THEME_ATOM.state();
    let drawn = layout(&theme.read(), Rect::new(0, 0, 60, 10), &view, None, None);
    assert_eq!(drawn.primary, Some(Action::Retry));
    assert!(
        drawn
            .rows
            .iter()
            .any(|line| line.to_string().contains("diagnostic"))
    );
}
