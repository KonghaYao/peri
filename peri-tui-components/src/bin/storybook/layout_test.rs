use super::*;
use peri_tui_components::style::strip_buffer_colors;

fn click(app: &mut App, column: u16, row: u16) {
    handle_mouse(
        app,
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    );
}

fn toggle(app: &mut App) {
    let target = app.metrics.toggle;
    click(app, target.right() - 1, target.y);
}

#[test]
fn compact_start_reveals_the_story_without_stealing_the_next_scroll() {
    let mut app = App::start(0, 0);
    let screen = dump_screen(&mut app, 40, 10);
    assert!(screen.contains("> TextArea"));
    assert!(screen.contains("[expand]"));
    let charts = STORIES.iter().position(|s| s.key == "charts").unwrap();
    let mut app = App::start(charts, 0);
    dump_buffer(&mut app, 40, 10);
    assert_eq!(
        app.metrics.story_first + usize::from(app.metrics.story_rows.height),
        charts + 1
    );
    app.nav_scroll = 0;
    dump_buffer(&mut app, 40, 10);
    assert_eq!(app.metrics.story_first, 0);
    let mut app = App::start(0, 1);
    let screen = dump_screen(&mut app, 40, 10);
    assert!(screen.contains(&format!(
        "{} · {}",
        app.current().title,
        app.current().variants.len()
    )));
    assert!(screen.contains("> focused"));
    let mut app = App::start(charts, 30);
    dump_buffer(&mut app, 40, 10);
    assert_eq!(
        app.metrics.variant_first + usize::from(app.metrics.variant_rows.height),
        31
    );
}

#[test]
fn compact_variant_heading_keeps_the_count_after_a_long_title() {
    // The unified Mermaid story has a short title. Exercise both the
    // truncated form heading and Mermaid's full title with a two-digit count.
    for (key, heading) in [("form", "Provider fo… · 3"), ("mermaid", "Mermaid · 33")] {
        let story = STORIES.iter().position(|s| s.key == key).unwrap();
        let mut app = App::start(story, 1);
        let buffer = dump_buffer(&mut app, 40, 10);
        let rows = app.metrics.variant_rows;
        let y = rows.y - 1;
        let text: String = (rows.x..rows.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        assert_eq!(text.trim(), heading, "{key} variant heading");
        assert!(app.metrics.nav_scrollbar);
        assert_eq!(buffer[(rows.right() + 1, y)].symbol(), "│");
    }
}

#[test]
fn expanding_preserves_the_draft_and_invalidates_hidden_mouse_targets() {
    let mut app = App::start(0, 0);
    dump_buffer(&mut app, 100, 32);
    let editor = app.metrics.story_area;
    click(&mut app, editor.x, editor.y - 1);
    assert!(matches!(
        app.state,
        StoryState::TextArea { focused: false, .. }
    ));
    click(&mut app, editor.x, editor.y);
    assert!(!handle_key(
        &mut app.state,
        KeyEvent::new(KeyCode::Char('你'), KeyModifiers::NONE)
    ));
    let old_nav = app.metrics.story_rows;
    toggle(&mut app);
    let expanded = dump_screen(&mut app, 100, 32);
    assert!(expanded.contains("[split]") && expanded.contains('你'));
    assert!(app.metrics.nav_area.is_empty());
    assert!(app.metrics.story_area.width > editor.width);
    click(&mut app, old_nav.x, old_nav.y + 1);
    assert_eq!(app.story, 0);
    toggle(&mut app);
    let restored = dump_screen(&mut app, 100, 32);
    assert!(restored.contains('你') && restored.contains("Esc quit"));
    assert_eq!(editor, app.metrics.story_area);
}

#[test]
fn monochrome_keeps_editor_cursor_selection_marker_and_scrollbar() {
    let mut app = App::start(0, 1);
    // 预留故事列表、变体标题、两个变体和外框，以免新增示例后首行滚出视口。
    let height = STORIES.len() as u16 + 7;
    let mut buffer = dump_buffer(&mut app, 80, height);
    let editor = app.metrics.story_area;
    strip_buffer_colors(&mut buffer);
    let cursor = &buffer[(editor.x, editor.y)];
    assert!(cursor.modifier.contains(Modifier::REVERSED));
    assert_eq!(
        buffer[(app.metrics.story_rows.x + 1, app.metrics.story_rows.y)].symbol(),
        ">"
    );
    let mut app = App::start(1, 0);
    let mut buffer = dump_buffer(&mut app, 80, 24);
    let area = app.metrics.story_area;
    strip_buffer_colors(&mut buffer);
    assert!((area.y..area.bottom()).any(|y| {
        buffer[(area.right() - 1, y)]
            .modifier
            .contains(Modifier::REVERSED)
    }));
}

#[test]
fn expanded_preview_preserves_review_fold_across_resize() {
    let review = STORIES.iter().position(|s| s.key == "review").unwrap();
    let mut app = App::start(review, 0);
    dump_buffer(&mut app, 40, 10);
    let file = app.metrics.story_area;
    click(&mut app, file.x, file.y);
    toggle(&mut app);
    assert!(dump_screen(&mut app, 90, 24).contains("▸ src/title.rs"));
    dump_buffer(&mut app, 25, 7);
    assert!(app.metrics.toggle.is_empty());
    assert!(app.metrics.story_area.is_empty());
    assert!(dump_screen(&mut app, 90, 24).contains("▸ src/title.rs"));
}
