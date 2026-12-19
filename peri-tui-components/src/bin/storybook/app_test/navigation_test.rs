use super::super::handle_app_key;
use super::*;

/// 默认 100x32 下 mermaid 侧栏溢出：必须有滚动指示，滚轮能到达并选中 gitGraph。
#[test]
fn mermaid_matrix_sidebar_indicates_overflow_and_wheel_selects_git_graph() {
    let story = story_index("mermaid");
    let git = variant_index(story, "gitGraph");
    let mut app = App::new(story);
    let _ = dump_screen(&mut app, 100, 32);
    assert!(
        app.metrics.nav_max_scroll > 0,
        "长变体列表应溢出 100x32 侧栏"
    );
    assert!(app.metrics.nav_scrollbar, "溢出时必须显示滚动指示");

    let nav = app.metrics.nav_area;
    let buffer = dump_buffer(&mut app, 100, 32);
    let scroll_x = nav.right() - 2;
    assert_eq!(buffer[(scroll_x, nav.y + 1)].symbol(), "▲");
    assert_eq!(buffer[(scroll_x, nav.bottom() - 2)].symbol(), "▼");
    // 文字区让出的滚动列不得覆盖右边框与 variant 计数。
    assert_eq!(buffer[(nav.right() - 1, nav.y + 1)].symbol(), "│");

    assert!(
        git >= app.metrics.variant_first + usize::from(app.metrics.variant_rows.height),
        "gitGraph 初始应在首屏之外"
    );
    let mut wheel_steps = 0;
    while !(git >= app.metrics.variant_first
        && git < app.metrics.variant_first + usize::from(app.metrics.variant_rows.height))
    {
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::ScrollDown, nav.x + 1, nav.y + 1),
        );
        let _ = dump_buffer(&mut app, 100, 32);
        wheel_steps += 1;
        assert!(
            wheel_steps <= app.current().variants.len(),
            "滚轮应能滚动到 gitGraph"
        );
    }
    assert!(wheel_steps > 0);
    assert!(dump_screen(&mut app, 100, 32).contains("gitGraph"));

    let rows = app.metrics.variant_rows;
    let y = rows.y + (git - app.metrics.variant_first) as u16;
    handle_mouse(
        &mut app,
        mouse(MouseEventKind::Down(MouseButton::Left), rows.x + 1, y),
    );
    assert_eq!(app.variant, git);
    assert_selected_git_graph(&mut app);
}

fn assert_selected_git_graph(app: &mut App) {
    let buffer = dump_buffer(app, 100, 32);
    let rows = app.metrics.variant_rows;
    let y = rows.y + (app.variant - app.metrics.variant_first) as u16;
    let text: String = (rows.x..rows.right())
        .map(|x| buffer[(x, y)].symbol())
        .collect();
    assert_eq!(text.trim(), "> gitGraph");
    assert_eq!(
        buffer[(rows.x + 1, y)].bg,
        theme().semantic.surface.selection
    );
}

/// 侧栏能容纳全部条目时不显示滚动指示。
#[test]
fn tall_sidebar_hides_scroll_indicator() {
    let story = story_index("mermaid");
    let mut app = App::new(story);
    let _ = dump_screen(&mut app, 100, 80);
    assert_eq!(app.metrics.nav_max_scroll, 0);
    assert!(!app.metrics.nav_scrollbar);

    let buffer = dump_buffer(&mut app, 100, 80);
    let nav = app.metrics.nav_area;
    let scroll_x = nav.right() - 2;
    for y in (nav.y + 1)..(nav.bottom() - 1) {
        let symbol = buffer[(scroll_x, y)].symbol();
        assert!(
            symbol != "▲" && symbol != "▼",
            "无溢出时不得绘制滚动箭头 (y={y}, symbol={symbol:?})"
        );
    }
}

fn assert_variant_visible(app: &App, variant: usize) {
    let rows = app.metrics.variant_rows;
    assert!(
        variant >= app.metrics.variant_first
            && variant < app.metrics.variant_first + usize::from(rows.height),
        "variant {variant} 不在可见范围 {}..{}",
        app.metrics.variant_first,
        app.metrics.variant_first + usize::from(rows.height)
    );
}

/// Down 逐项移动、PageDown 按视口翻页，都能把 gitGraph 滚入视口并选中。
#[test]
fn keyboard_navigation_reaches_git_graph() {
    let story = story_index("mermaid");
    let git = variant_index(story, "gitGraph");

    let mut app = App::new(story);
    let _ = dump_screen(&mut app, 100, 32);
    for _ in 0..app.current().variants.len() {
        if app.variant == git {
            break;
        }
        assert!(!handle_app_key(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
        ));
        let _ = dump_screen(&mut app, 100, 32);
    }
    assert_eq!(app.variant, git, "Down 应能到达 gitGraph");
    assert_variant_visible(&app, git);
    assert_selected_git_graph(&mut app);

    let mut app = App::new(story);
    let _ = dump_screen(&mut app, 100, 32);
    assert!(!handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)
    ));
    let _ = dump_screen(&mut app, 100, 32);
    assert!(app.variant > 0, "PageDown 必须翻过首屏");
    for _ in 0..app.current().variants.len() {
        if app.variant == git {
            break;
        }
        let code = if app.variant < git {
            KeyCode::Down
        } else {
            KeyCode::Up
        };
        assert!(!handle_app_key(
            &mut app,
            KeyEvent::new(code, KeyModifiers::NONE)
        ));
        let _ = dump_screen(&mut app, 100, 32);
    }
    assert_eq!(app.variant, git, "PageDown 后应能到达 gitGraph");
    assert_variant_visible(&app, git);
    assert_selected_git_graph(&mut app);
}

/// Tab 在 story 列表与当前 story 的 variant 列表之间切换方向键焦点。
#[test]
fn tab_switches_focus_between_stories_and_variants() {
    let list = story_index("list");
    let mut app = App::new(list);
    let _ = dump_screen(&mut app, 100, 32);
    assert!(!handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
    ));
    assert_eq!(
        (app.story, app.variant),
        (list, 1),
        "默认焦点在 variant 列表"
    );

    assert!(!handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)
    ));
    assert!(!handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
    ));
    let _ = dump_screen(&mut app, 100, 32);
    assert_eq!(
        (app.story, app.variant),
        (list + 1, 0),
        "story 焦点下 Down 切换 story"
    );

    assert!(!handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)
    ));
    assert!(!handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
    ));
    assert_eq!((app.story, app.variant), (list + 1, 1));
}

/// TextArea 聚焦时方向键、翻页键与 Tab 都归编辑器，不移动侧栏或切换视图。
#[test]
fn focused_textarea_keeps_editing_keys_over_sidebar_navigation() {
    let mut app = App::start(0, 1);
    let _ = dump_buffer(&mut app, 100, 32);
    let before = (app.story, app.variant, app.nav_scroll);
    for key in [
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
    ] {
        assert!(
            !handle_app_key(&mut app, key),
            "{key:?} 在聚焦 TextArea 中不得退出或切换侧栏"
        );
    }
    assert_eq!(
        (app.story, app.variant, app.nav_scroll),
        before,
        "聚焦 TextArea 时侧栏状态不得变化"
    );
    let StoryState::TextArea {
        editor, focused, ..
    } = &app.state
    else {
        panic!("expected textarea state");
    };
    assert!(*focused);
    assert_eq!(editor.text, "a\nb    q");

    assert!(handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    ));
    assert!(handle_app_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
    ));
}
