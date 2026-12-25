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
    let screen = Rect::new(0, 0, 108, 25);
    let view = data();
    let drawn = layout(&theme.read(), screen, &view, None, None);
    let area = drawn.area;
    assert_eq!(drawn.selected, 1);
    assert_eq!(drawn.table[1].connection, "SSH · builder");
    assert_eq!(drawn.table[1].directory, "/srv/项目/a b");
    assert!(drawn.table[0].status.contains('✓'));
    assert!(drawn.table[1].target.contains('›'));
    assert!(area.height < screen.height - 4);
    let x = area.x + INSET;
    let first = area.y + 1 + GRID_HEAD;
    assert_eq!(drawn.handle(&click(x + 1, first - 1)), None);
    assert_eq!(drawn.handle(&click(x, first)), None);
    assert_eq!(drawn.handle(&click(x + 1, first)), Some(Action::Select(0)));
    assert_eq!(
        drawn.handle(&click(x + 1, first + 1)),
        Some(Action::Select(1))
    );
    assert_eq!(drawn.handle(&click(x + 1, first + 2)), None);
    assert_eq!(drawn.handle(&click(0, 0)), Some(Action::Close));
    let bottom = area.bottom() - 2;
    assert_eq!(
        drawn.handle(&click(x + drawn.controls.confirm.0, bottom)),
        Some(Action::Switch)
    );
    assert_eq!(
        drawn.handle(&click(x + drawn.controls.back.0, bottom)),
        Some(Action::Close)
    );
    assert_eq!(drawn.handle(&click(area.x, bottom)), None);
    let active = layout(&theme.read(), screen, &view, Some("local"), None);
    assert_eq!(active.primary, None);
}

#[test]
fn busy_or_clipped_destination_does_not_accept_enter_or_confirm() {
    let theme = THEME_ATOM.state();
    for (screen, busy) in [
        (Rect::new(0, 0, 88, 20), true),
        (Rect::new(0, 0, 12, 5), false),
        (Rect::new(0, 0, 80, 8), false),
    ] {
        let drawn = layout(
            &theme.read(),
            screen,
            &data(),
            None,
            busy.then_some("workspace-busy"),
        );
        assert_eq!(
            drawn.handle(&Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE
            ))),
            None
        );
        assert_eq!(drawn.primary, None);
        assert_eq!(drawn.controls.confirm, (0, 0));
        if busy {
            assert_eq!(drawn.table.len(), 2);
            assert!(
                drawn
                    .footer
                    .iter()
                    .any(|l| l.to_string().contains(&i18n::tr("workspace-busy")))
            );
        }
    }
}

#[test]
fn errors_expose_only_refresh_and_close() {
    let mut view = data();
    view.error = Some("diagnostic".into());
    let theme = THEME_ATOM.state();
    let drawn = layout(&theme.read(), Rect::new(0, 0, 60, 10), &view, None, None);
    assert!(drawn.table.is_empty());
    assert_eq!(drawn.primary, Some(Action::Retry));
    assert!(
        drawn
            .footer
            .iter()
            .any(|l| l.to_string().contains("diagnostic"))
    );
}

#[test]
fn height_follows_rows_until_scrolling_and_hits_follow_the_viewport() {
    let theme = THEME_ATOM.state();
    let mut view = data();
    let screen = Rect::new(0, 0, 108, 25);
    let before = layout(&theme.read(), screen, &view, None, None);
    let page = Arc::make_mut(view.page.as_mut().unwrap());
    page.targets.push(Target {
        target_id: "node0".into(),
        ..page.targets[1].clone()
    });
    let after = layout(&theme.read(), screen, &view, None, None);
    assert_eq!(after.area.height, before.area.height + 1);
    let page = Arc::make_mut(view.page.as_mut().unwrap());
    for i in 1..30 {
        page.targets.push(Target {
            target_id: format!("node{i}"),
            ..page.targets[1].clone()
        });
    }
    let end = layout(&theme.read(), screen, &view, Some("node29"), None);
    assert!(end.list.scroll_start > 0);
    assert!(end.table.last().unwrap().target.contains("node29"));
    assert_eq!(
        end.handle(&click(end.area.x + 5, end.area.y + GRID_HEAD + 1)),
        Some(Action::Select(end.list.scroll_start))
    );
    assert_eq!(end.area.bottom() - 2, end.area.y + end.action_row);
    assert!(end.area.bottom() <= screen.height);
}

#[test]
fn narrow_grid_preserves_the_entire_selected_directory_before_confirming() {
    let theme = THEME_ATOM.state();
    let screen = Rect::new(0, 0, 55, 24);
    let mut view = data();
    let path = "/srv/项目/another-directory/long-directory/服务端";
    Arc::make_mut(view.page.as_mut().unwrap()).targets[1].root = path.into();
    let wide = layout(&theme.read(), Rect::new(0, 0, 106, 24), &view, None, None);
    assert!(wide.table[1].directory.ends_with("服务端/a b"));
    assert!(wide.table[1].directory.contains('…'));
    let drawn = layout(&theme.read(), screen, &view, None, None);
    assert_eq!(drawn.primary, Some(Action::Switch));
    assert!(drawn.table[1].directory.is_empty());
    let text = drawn
        .footer
        .iter()
        .map(ToString::to_string)
        .collect::<String>();
    assert!(text.contains(&format!("{path}/a b")));
    assert!(
        drawn
            .footer
            .iter()
            .all(|l| l.width() <= usize::from(drawn.area.width - INSET * 2))
    );
}

#[test]
fn rendered_grid_clears_background_and_matches_click_coordinates() {
    let theme = THEME_ATOM.state();
    let screen = Rect::new(0, 0, 108, 25);
    let mut drawn = layout(&theme.read(), screen, &data(), None, None);
    let popup = dialog(screen, &mut drawn, &theme.read());
    let background = Paragraph::new(vec![Line::from("~".repeat(108)); 25]);
    let buffer = ratatui_kit::test_util::render_frames(
        element!(View(width: Constraint::Fill(1), height: Constraint::Fill(1)) {
            View(width: Constraint::Fill(1), height: Constraint::Fill(1)) { Text(text: background) }
            { popup }
        }),
        screen.width,
        screen.height,
        2,
    );
    let line = |y| {
        (0..screen.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
    };
    assert!((0..screen.height).all(|y| !line(y).contains('~')));
    let first = drawn.area.y + 1 + GRID_HEAD;
    assert!(line(first).contains("local"));
    assert!(line(first + 1).contains("builder"));
    // Five grid edges for four columns, plus the two dialog borders.
    assert_eq!(line(first).matches('│').count(), 7);
    let button = drawn.area.y + drawn.action_row;
    assert!(line(button).contains(&i18n::tr("workspace-confirm")));
    assert!(line(button).contains(&i18n::tr("workspace-cancel")));
}
