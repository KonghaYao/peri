use super::super::handle_app_key;
use super::*;

fn start(story: &str, variant: &str) -> App {
    let index = story_index(story);
    App::start(index, variant_index(index, variant))
}

fn press(app: &mut App, code: KeyCode) {
    assert!(!handle_app_key(app, code.into()));
}

#[test]
fn modal_clicks_and_keys_do_not_reach_the_sidebar() {
    for (story, variant) in [("components", "dialog"), ("controls", "select-open")] {
        let mut app = start(story, variant);
        dump_buffer(&mut app, 110, 30);
        assert!(app.state.modal());
        let click = mouse(MouseEventKind::Down(MouseButton::Left), 3, 3);
        handle_mouse(&mut app, click);
        assert!(!app.state.modal());
        assert_eq!(app.current().key, story);
        dump_buffer(&mut app, 110, 30);
        handle_mouse(&mut app, click);
        assert_eq!(app.current().key, "list");

        let mut app = start(story, variant);
        dump_buffer(&mut app, 110, 30);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Esc);
        assert!(!app.state.modal());
        assert_eq!(app.current_variant().key, variant);
        press(&mut app, KeyCode::Esc);
        assert!(!app.in_preview());
    }
}

#[test]
fn preview_owns_typing_tabs_and_arrows_until_escape() {
    let mut app = start("profile", "required");
    dump_buffer(&mut app, 100, 30);
    for code in [
        KeyCode::Char('q'),
        KeyCode::Char('界'),
        KeyCode::Tab,
        KeyCode::Up,
        KeyCode::Char('!'),
    ] {
        press(&mut app, code);
    }
    let screen = dump_screen(&mut app, 100, 30);
    assert!(screen.contains("q界"));
    assert!(!screen.contains("is required."));
    assert_eq!(app.current_variant().key, "required");
    press(&mut app, KeyCode::Esc);
    assert!(!app.in_preview());
    assert!(dump_screen(&mut app, 100, 30).contains("Enter preview"));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.current_variant().key, "saved");
    press(&mut app, KeyCode::Enter);
    assert!(app.in_preview());
    assert!(handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
    ));
}

#[test]
fn compact_previews_report_success_and_keep_the_sidebar_intact() {
    let mut app = start("components", "dialog");
    dump_buffer(&mut app, 40, 10);
    press(&mut app, KeyCode::Enter);
    assert!(dump_screen(&mut app, 40, 10).contains("Redeployed"));
    let mut app = start("profile", "required");
    dump_buffer(&mut app, 40, 10);
    press(&mut app, KeyCode::Char('名'));
    press(&mut app, KeyCode::Enter);
    assert!(dump_screen(&mut app, 40, 10).contains("✓ Saved"));
    for key in ["components", "controls", "explorer", "profile"] {
        let story = story_index(key);
        for variant in 0..STORIES[story].variants.len() {
            let mut app = App::start(story, variant);
            for (width, height) in [(40, 10), (76, 18), (112, 28)] {
                let buffer = dump_buffer(&mut app, width, height);
                for y in 2..height - 2 {
                    assert_eq!(
                        buffer[(app.metrics.nav_area.right() - 1, y)].symbol(),
                        "│",
                        "{key}"
                    );
                    assert_eq!(buffer[(width - 1, y)].symbol(), "│", "{key}");
                }
            }
        }
    }
}
