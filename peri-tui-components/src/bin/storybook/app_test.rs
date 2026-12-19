use std::time::{Duration, Instant};

use super::{App, dump_buffer, dump_screen, handle_mouse};
use crate::stories::{
    DocumentContent, STORIES, StoryState, document_h_scroll_max, document_line_count,
    document_lines, document_max_scroll, handle_story_mouse, place_caret, theme,
};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use crate::stories::story_policy;

#[path = "app_test/controls_test.rs"]
mod controls;
#[path = "app_test/document_test.rs"]
mod document;
#[path = "app_test/streaming_test.rs"]
mod streaming;

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn every_story_variant_renders() {
    for (story_index, story) in STORIES.iter().enumerate() {
        for (variant_index, variant) in story.variants.iter().enumerate() {
            let mut app = App::new(story_index);
            app.select_variant(variant_index);
            let screen = dump_screen(&mut app, 100, 32);
            assert!(screen.contains("peri-tui storybook"));
            assert!(screen.contains(story.title));
            assert!(screen.contains(variant.key));
            assert!(screen.lines().count() >= 10);
        }
    }
}

#[test]
fn minimum_size_renders_help_instead_of_panicking() {
    let mut app = App::new(0);
    assert!(dump_screen(&mut app, 30, 8).contains("Terminal too small"));
    assert!(dump_screen(&mut app, 40, 10).contains("peri-tui storybook"));
}

#[test]
fn wide_characters_are_not_padded_in_dumps() {
    let mut app = App::new(0);
    app.select_variant(2);
    assert!(dump_screen(&mut app, 100, 32).contains("你好，世界"));
}

#[test]
fn textarea_click_focuses_and_maps_display_column_to_char() {
    let mut app = App::new(0);
    app.select_variant(0);
    let area = Rect::new(0, 10, 40, 10);
    let click = mouse(MouseEventKind::Down(MouseButton::Left), 2, 10);
    assert!(handle_story_mouse(&mut app.state, &click, area));
    let StoryState::TextArea { focused, .. } = &app.state else {
        panic!("expected textarea state");
    };
    assert!(*focused);

    app.select_variant(2);
    let click = mouse(MouseEventKind::Down(MouseButton::Left), 4, 10);
    assert!(handle_story_mouse(&mut app.state, &click, area));
    let StoryState::TextArea { editor, .. } = &app.state else {
        panic!("expected textarea state");
    };
    // "你好，世界": display column 4 lands after the second CJK character.
    assert_eq!(editor.cursor, 2);
}

#[test]
fn list_click_selects_item_and_excludes_scrollbar_column() {
    let mut app = App::new(1);
    app.select_variant(0);
    let area = Rect::new(0, 10, 40, 12);
    let click = mouse(MouseEventKind::Down(MouseButton::Left), 5, 14);
    assert!(handle_story_mouse(&mut app.state, &click, area));
    let StoryState::List { selected, .. } = &app.state else {
        panic!("expected list state");
    };
    assert_eq!(*selected, 3);

    // 换一个可见条目行点滚动条列：若未排除，这里会选中第 2 项。
    let bar_click = mouse(MouseEventKind::Down(MouseButton::Left), 39, 12);
    assert!(handle_story_mouse(&mut app.state, &bar_click, area));
    let StoryState::List { selected, .. } = &app.state else {
        panic!("expected list state");
    };
    assert_eq!(*selected, 3);
}

#[test]
fn list_wheel_scrolls_view_without_moving_selection() {
    let mut app = App::new(1);
    app.select_variant(0);
    // 12 rows − header − footer → 10 item rows; 60 items → max scroll 50.
    let area = Rect::new(0, 10, 40, 12);
    let wheel = mouse(MouseEventKind::ScrollDown, 5, 10);
    assert!(handle_story_mouse(&mut app.state, &wheel, area));
    let StoryState::List {
        selected, scroll, ..
    } = &app.state
    else {
        panic!("expected list state");
    };
    assert_eq!((*selected, *scroll), (0, 3));

    // Clicks map through the scrolled viewport.
    let click = mouse(MouseEventKind::Down(MouseButton::Left), 5, 11);
    assert!(handle_story_mouse(&mut app.state, &click, area));
    let StoryState::List {
        selected, scroll, ..
    } = &app.state
    else {
        panic!("expected list state");
    };
    assert_eq!((*selected, *scroll), (3, 3));

    // Header and footer rows stay inert.
    for row in [area.y, area.bottom() - 1] {
        let inert = mouse(MouseEventKind::Down(MouseButton::Left), 5, row);
        assert!(handle_story_mouse(&mut app.state, &inert, area));
        let StoryState::List { selected, .. } = &app.state else {
            panic!("expected list state");
        };
        assert_eq!(*selected, 3);
    }

    // The wheel clamps at the last page and at the top.
    for _ in 0..40 {
        handle_story_mouse(&mut app.state, &wheel, area);
    }
    let StoryState::List { scroll, .. } = &app.state else {
        panic!("expected list state");
    };
    assert_eq!(*scroll, 50);
    let wheel_up = mouse(MouseEventKind::ScrollUp, 5, 10);
    for _ in 0..40 {
        handle_story_mouse(&mut app.state, &wheel_up, area);
    }
    let StoryState::List { scroll, .. } = &app.state else {
        panic!("expected list state");
    };
    assert_eq!(*scroll, 0);
}

#[test]
fn list_last_variant_reveals_the_selection_at_the_real_viewport() {
    let mut app = App::new(1);
    app.select_variant(2); // last
    let screen = dump_screen(&mut app, 40, 10);
    let StoryState::List {
        selected,
        scroll,
        reveal_last,
        ..
    } = &app.state
    else {
        panic!("expected list state");
    };
    // 40x10 的预览只有 3 个条目行：60 - 3 = 57 才是真正的底部偏移。
    assert_eq!(*selected, 59);
    assert_eq!(*scroll, 57, "初始偏移按真实视口计算");
    assert!(!*reveal_last, "贴底只应用一次");
    assert!(
        screen.contains("tests/panel_"),
        "选中项必须在 18 列预览内可见: {screen}"
    );

    // 之后滚轮可以离开底部，重绘不会把它拉回来。
    let area = app.metrics.story_area;
    let wheel_up = mouse(MouseEventKind::ScrollUp, area.x, area.y);
    assert!(handle_story_mouse(&mut app.state, &wheel_up, area));
    let _ = dump_screen(&mut app, 40, 10);
    let StoryState::List { scroll, .. } = &app.state else {
        panic!("expected list state");
    };
    assert_eq!(*scroll, 54, "首帧之后滚轮自由移动");
}

#[test]
fn list_scrollbar_thumb_reaches_the_track_end_only_at_max_scroll() {
    let mut app = App::new(1);
    app.select_variant(0);
    let _ = dump_screen(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let bar_x = area.right() - 1;
    let thumb_bottom = |app: &mut App| -> u16 {
        let buffer = dump_buffer(app, 100, 32);
        (area.y..area.bottom())
            .rev()
            .find(|&y| buffer[(bar_x, y)].bg == theme().component.scrollbar.thumb)
            .expect("滚动条 thumb 可见")
    };

    // 100x32 有 25 个条目行：max_scroll = 35。offset 33 仍有 2 行可滚。
    let wheel = mouse(MouseEventKind::ScrollDown, area.x, area.y);
    for _ in 0..11 {
        assert!(handle_story_mouse(&mut app.state, &wheel, area));
    }
    let _ = dump_screen(&mut app, 100, 32);
    let StoryState::List { scroll, .. } = &app.state else {
        panic!("expected list state");
    };
    assert_eq!(*scroll, 33);
    assert!(
        thumb_bottom(&mut app) < area.bottom() - 2,
        "offset 33 时 thumb 不应贴到轨道底"
    );

    assert!(handle_story_mouse(&mut app.state, &wheel, area));
    let _ = dump_screen(&mut app, 100, 32);
    let StoryState::List { scroll, .. } = &app.state else {
        panic!("expected list state");
    };
    assert_eq!(*scroll, 35, "列表滚到最后一页");
    assert_eq!(
        thumb_bottom(&mut app),
        area.bottom() - 2,
        "max_scroll 时 thumb 贴到轨道底"
    );
}

#[test]
fn scrollbar_wheel_moves_position() {
    let mut app = App::new(2);
    app.select_variant(1);
    let area = Rect::new(0, 10, 40, 10);
    let wheel = mouse(MouseEventKind::ScrollDown, 1, 10);
    assert!(handle_story_mouse(&mut app.state, &wheel, area));
    let StoryState::Scrollbar {
        position, total, ..
    } = &app.state
    else {
        panic!("expected scrollbar state");
    };
    assert_eq!(*position, 53);
    assert_eq!(*total, 100);

    // Pressing empty track jumps to the centred offset and starts a drag.
    let click = mouse(MouseEventKind::Down(MouseButton::Left), 0, 12);
    assert!(handle_story_mouse(&mut app.state, &click, area));
    let StoryState::Scrollbar { position, grab, .. } = &app.state else {
        panic!("expected scrollbar state");
    };
    assert_eq!(*position, 13, "track cell 1 of 7 maps to 13/90");
    assert_eq!(*grab, Some(0), "track press grabs the thumb centre");
}

#[test]
fn scrollbar_thumb_press_keeps_offset_and_drag_reaches_bottom() {
    let mut app = App::new(2);
    app.select_variant(1); // offset 50 / content 100 / viewport 10 → thumb at track cell 4
    let area = Rect::new(0, 10, 40, 10);
    let press = mouse(MouseEventKind::Down(MouseButton::Left), 0, 15);
    assert!(handle_story_mouse(&mut app.state, &press, area));
    let StoryState::Scrollbar { position, grab, .. } = &app.state else {
        panic!("expected scrollbar state");
    };
    assert_eq!(*position, 50, "grabbing the thumb must not jump");
    assert_eq!(*grab, Some(0));

    let drag = mouse(MouseEventKind::Drag(MouseButton::Left), 30, 18);
    assert!(handle_story_mouse(&mut app.state, &drag, area));
    let StoryState::Scrollbar { position, .. } = &app.state else {
        panic!("expected scrollbar state");
    };
    assert_eq!(*position, 90, "last movable cell is the real bottom");
}

#[test]
fn scrollbar_release_outside_preview_clears_grab() {
    let mut app = App::new(2);
    app.select_variant(1);
    let area = Rect::new(0, 10, 40, 10);
    let press = mouse(MouseEventKind::Down(MouseButton::Left), 0, 15);
    assert!(handle_story_mouse(&mut app.state, &press, area));
    let StoryState::Scrollbar { grab, .. } = &app.state else {
        panic!("expected scrollbar state");
    };
    assert_eq!(*grab, Some(0), "press inside the thumb starts the drag");

    let release = mouse(MouseEventKind::Up(MouseButton::Left), 90, 2);
    assert!(
        handle_story_mouse(&mut app.state, &release, area),
        "outside release must be handled while grabbing"
    );
    let StoryState::Scrollbar { grab, .. } = &app.state else {
        panic!("expected scrollbar state");
    };
    assert_eq!(*grab, None, "release outside the preview clears the grab");

    // 普通的外部点击仍然忽略，避免误吞其他区域的事件。
    let outside_click = mouse(MouseEventKind::Down(MouseButton::Left), 90, 2);
    assert!(!handle_story_mouse(&mut app.state, &outside_click, area));
}

#[test]
fn textarea_click_past_last_visual_row_keeps_cursor() {
    let mut app = App::new(0);
    app.select_variant(2);
    let area = Rect::new(0, 10, 40, 10);
    let StoryState::TextArea { editor, .. } = &app.state else {
        panic!("expected textarea state");
    };
    let before = editor.cursor;

    let click = mouse(MouseEventKind::Down(MouseButton::Left), 4, 18);
    assert!(handle_story_mouse(&mut app.state, &click, area));
    let StoryState::TextArea { editor, .. } = &app.state else {
        panic!("expected textarea state");
    };
    assert_eq!(editor.cursor, before);
}

#[test]
fn textarea_click_outside_narrow_viewport_is_ignored() {
    let mut app = App::new(0);
    app.select_variant(4);
    // The narrow variant reserves 14 columns; clicks to its right are not its input.
    let area = Rect::new(0, 10, 40, 10);
    let click = mouse(MouseEventKind::Down(MouseButton::Left), 30, 10);
    assert!(!handle_story_mouse(&mut app.state, &click, area));
}

#[test]
fn nav_click_switches_story_and_variant() {
    let mut app = App::new(0);
    let _ = dump_screen(&mut app, 100, 32);
    let story_rows = app.metrics.story_rows;
    assert!(story_rows.height >= 2);
    handle_mouse(
        &mut app,
        mouse(
            MouseEventKind::Down(MouseButton::Left),
            story_rows.x + 1,
            story_rows.y + 1,
        ),
    );
    assert_eq!(app.story, 1);
    assert_eq!(app.variant, 0);

    let _ = dump_screen(&mut app, 100, 32);
    let variant_rows = app.metrics.variant_rows;
    assert!(variant_rows.height >= 2);
    handle_mouse(
        &mut app,
        mouse(
            MouseEventKind::Down(MouseButton::Left),
            variant_rows.x + 1,
            variant_rows.y + 1,
        ),
    );
    assert_eq!(app.variant, 1);
}

#[test]
fn header_keeps_the_story_count_when_the_right_label_does_not_fit() {
    let mut app = App::new(0);
    let count = format!("1 / {}", STORIES.len());

    let narrow = dump_screen(&mut app, 40, 10);
    let first = narrow.lines().next().expect("header row");
    assert!(first.contains(&count), "窄终端计数被覆盖: {first:?}");
    assert!(
        !first.contains("peri-tui-components"),
        "40 列放不下右侧标签: {first:?}"
    );

    let wide = dump_screen(&mut app, 100, 32);
    let first = wide.lines().next().expect("header row");
    assert!(first.contains(&count), "100 列计数可见: {first:?}");
    assert!(
        first.contains("peri-tui-components"),
        "100 列两段都放得下: {first:?}"
    );
}

#[test]
fn narrow_sidebar_rows_stay_inside_the_border_and_keep_the_variant_count() {
    let mut app = App::new(0);
    let buffer = dump_buffer(&mut app, 40, 10);
    let rows = app.metrics.story_rows;
    let border_x = app.metrics.nav_area.right() - 1;
    assert!(rows.height > 0, "40x10 仍显示 story 行");
    for y in rows.y..rows.bottom() {
        let story = &STORIES[app.metrics.story_first + (y - rows.y) as usize];
        assert_eq!(
            buffer[(border_x, y)].symbol(),
            "│",
            "story 行不得写到右边框 ({y})"
        );
        let text: String = (rows.x..rows.right())
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        assert!(
            text.trim_end()
                .ends_with(&format!("{:>2}", story.variants.len())),
            "{} variant 计数必须可见: {text:?}",
            story.key
        );
    }

    // 滚轮滚出 variant 行后，这些行同样截断在边框内。
    // story 数量随 Storybook 增长，滚到 variant 段为止而不是固定次数。
    let nav = app.metrics.nav_area;
    for _ in 0..STORIES.len() {
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::ScrollDown, nav.x + 1, nav.y + 1),
        );
        let _ = dump_screen(&mut app, 40, 10);
        if app.metrics.variant_rows.height > 0 {
            break;
        }
    }
    let rows = app.metrics.variant_rows;
    assert!(rows.height > 0, "滚轮后显示 variant 行");
    let buffer = dump_buffer(&mut app, 40, 10);
    for y in rows.y..rows.bottom() {
        assert_eq!(
            buffer[(border_x, y)].symbol(),
            "│",
            "variant 行不得写到右边框 ({y})"
        );
    }
}

fn story_index(key: &str) -> usize {
    STORIES
        .iter()
        .position(|story| story.key == key)
        .expect("story registered")
}

fn variant_index(story: usize, key: &str) -> usize {
    STORIES[story]
        .variants
        .iter()
        .position(|variant| variant.key == key)
        .expect("variant registered")
}

fn streaming_cursor(app: &App) -> (usize, &'static str) {
    let StoryState::Streaming(document) = &app.state else {
        panic!("expected streaming state");
    };
    (document.cursor(), document.source())
}

#[test]
fn typing_edits_the_focused_textarea() {
    let mut state = (STORIES[0].variants[1].initial)();
    let before = match &state {
        StoryState::TextArea { editor, .. } => editor.text.clone(),
        other => panic!(
            "expected textarea state, got {}",
            std::any::type_name_of_val(other)
        ),
    };
    for key in [
        KeyEvent::new(KeyCode::Char('你'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
    ] {
        assert!(
            !super::handle_key(&mut state, key),
            "typing must not quit the storybook"
        );
    }
    // `q` is text inside the text area, never a quit key.
    assert!(!super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)
    ));
    let StoryState::TextArea { editor, .. } = &state else {
        panic!("expected textarea state");
    };
    assert!(editor.text.ends_with("你hiq"), "text: {:?}", editor.text);
    assert!(editor.text.len() > before.len());

    // Editing keys keep working through the same path.
    assert!(!super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)
    ));
    assert!(!super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
    ));
    let StoryState::TextArea { editor, .. } = &state else {
        panic!("expected textarea state");
    };
    assert!(editor.text.ends_with("你hi\n"), "text: {:?}", editor.text);

    // Exit keys still work while the text area owns the keyboard.
    assert!(super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    ));
}

#[test]
fn unfocused_textarea_does_not_swallow_the_quit_key() {
    let mut state = (STORIES[0].variants[0].initial)();
    assert!(matches!(state, StoryState::TextArea { focused: false, .. }));
    assert!(
        super::handle_key(
            &mut state,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)
        ),
        "未聚焦的 TextArea 不得吞掉 q"
    );
    let StoryState::TextArea { editor, .. } = &state else {
        panic!("expected textarea state");
    };
    assert!(editor.text.is_empty(), "未聚焦时 q 不应插入文本");

    assert!(super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    ));
    assert!(super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
    ));

    // 聚焦时 q 仍是文本；Esc/Ctrl-C 之外只有编辑键。
    let mut focused = (STORIES[0].variants[1].initial)();
    assert!(
        !super::handle_key(
            &mut focused,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)
        ),
        "聚焦的 TextArea 中 q 是文本"
    );
    let StoryState::TextArea { editor, .. } = &focused else {
        panic!("expected textarea state");
    };
    assert!(editor.text.ends_with('q'));
}

#[test]
fn navigation_keys_do_not_switch_stories() {
    let mut state = (STORIES[1].variants[1].initial)();
    for key in [
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Char('1'),
        KeyCode::Char('g'),
        KeyCode::Tab,
    ] {
        assert!(
            !super::handle_key(&mut state, KeyEvent::new(key, KeyModifiers::NONE)),
            "{key:?} must not quit"
        );
    }
    assert!(super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)
    ));
    assert!(super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    ));
    assert!(super::handle_key(
        &mut state,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
    ));
}

// ---------------------------------------------------------------------------
// 流式进度条
// ---------------------------------------------------------------------------

fn streaming_app(story_key: &str) -> App {
    let story = story_index(story_key);
    let variant = variant_index(story, "streaming");
    let mut app = App::new(story);
    app.select_variant(variant);
    app
}

/// `(cursor, source, scroll, pressed_button)`；后两者用于证明进度条不掺和文档交互。
fn streaming_progress(app: &App) -> (usize, &'static str, usize, Option<usize>) {
    let StoryState::Streaming(document) = &app.state else {
        panic!("expected streaming state");
    };
    (
        document.cursor(),
        document.source(),
        document.scroll(),
        document.pressed_button(),
    )
}

fn streaming_h_scroll(app: &App) -> usize {
    let StoryState::Streaming(document) = &app.state else {
        panic!("expected streaming state");
    };
    document.h_scroll()
}

/// 点击映射必须使用渲染器同一套视口窗口：文本超出高度时，屏幕首行不是源码首行。
#[test]
fn textarea_click_maps_through_scrolled_viewport() {
    let mut editor = peri_tui_components::textarea::TextAreaState::default();
    editor.text = "0\n1\n2\n3\n4\n5".to_string();
    editor.cursor = editor.text.chars().count();
    let area = Rect::new(0, 0, 20, 2);
    place_caret(
        &mut editor,
        &mouse(MouseEventKind::Down(MouseButton::Left), 0, 0),
        area,
    );
    // 光标在第 6 个视觉行，高度 2 的窗口为 [4, 6)：屏幕首行是源码行 "4"（字符索引 8）。
    assert_eq!(editor.cursor, 8);
}

/// 35 个图表变体放不进 100x32 侧栏首屏：滚轮到底后必须能点到最后一个。
#[test]
fn nav_wheel_reaches_the_last_chart_variant() {
    let charts = STORIES
        .iter()
        .position(|story| story.key == "charts")
        .expect("charts story");
    let last = STORIES[charts].variants.len() - 1;
    let mut app = App::new(charts);
    let _ = dump_screen(&mut app, 100, 32);
    assert!(app.metrics.nav_max_scroll > 0, "侧栏内容应超出视口");
    let nav = app.metrics.nav_area;
    for _ in 0..12 {
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::ScrollDown, nav.x + 1, nav.y + 1),
        );
    }
    let _ = dump_screen(&mut app, 100, 32);
    let rows = app.metrics.variant_rows;
    assert_eq!(
        app.metrics.variant_first + rows.height as usize - 1,
        last,
        "滚到底后最后一行应是最后一个变体"
    );
    handle_mouse(
        &mut app,
        mouse(
            MouseEventKind::Down(MouseButton::Left),
            rows.x + 1,
            rows.y + rows.height - 1,
        ),
    );
    assert_eq!(app.variant, last);
}

/// 最小尺寸 40x10 下侧栏只放得下 story 行；滚轮后必须出现 variant 行并可点选。
#[test]
fn minimum_size_reaches_variants_with_the_wheel() {
    let mut app = App::new(0);
    let _ = dump_screen(&mut app, 40, 10);
    assert_eq!(app.metrics.variant_rows.height, 0);
    let nav = app.metrics.nav_area;
    // story 数量决定需要滚多少行；滚到底部再断言，避免写死次数。
    for _ in 0..STORIES.len() {
        handle_mouse(
            &mut app,
            mouse(MouseEventKind::ScrollDown, nav.x + 1, nav.y + 1),
        );
    }
    let _ = dump_screen(&mut app, 40, 10);
    let rows = app.metrics.variant_rows;
    assert!(rows.height > 1, "滚轮后至少应看到两行 variant");
    // 点第二行：variant 0 本来就是选中项，点它无法证明点击生效。
    handle_mouse(
        &mut app,
        mouse(
            MouseEventKind::Down(MouseButton::Left),
            rows.x + 1,
            rows.y + 1,
        ),
    );
    assert_eq!(app.variant, 1);
}

/// `--variant` 直接选中靠后的变体时，首帧必须把它滚进视口。
#[test]
fn selecting_a_variant_scrolls_it_into_view() {
    let charts = STORIES
        .iter()
        .position(|story| story.key == "charts")
        .expect("charts story");
    let mut app = App::new(charts);
    app.select_variant(30);
    let _ = dump_screen(&mut app, 100, 32);
    let rows = app.metrics.variant_rows;
    assert!(30 >= app.metrics.variant_first);
    assert!(30 < app.metrics.variant_first + rows.height as usize);
}

/// 侧栏滚轮被消费前必须先转发给文档清除按下态，否则按钮会停在按下样式。
#[test]
fn sidebar_wheel_clears_a_pressed_document_button() {
    let mut app = App::new(story_index("openui"));
    let variant = app
        .current()
        .variants
        .iter()
        .position(|variant| variant.key == "button")
        .expect("button variant");
    app.select_variant(variant);
    let before = dump_buffer(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let (x, y) = (area.top()..area.bottom())
        .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
        .find(|&(x, y)| before[(x, y)].symbol() == "继")
        .expect("主按钮必须出现在预览中");
    let pressed_index = |app: &App| match &app.state {
        StoryState::Document { pressed_button, .. } => *pressed_button,
        _ => panic!("应为文档预览"),
    };

    handle_mouse(
        &mut app,
        mouse(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    assert_eq!(pressed_index(&app), Some(0));

    let nav = app.metrics.nav_area;
    handle_mouse(
        &mut app,
        mouse(MouseEventKind::ScrollDown, nav.x + 1, nav.y + 1),
    );
    assert_eq!(pressed_index(&app), None, "侧栏滚轮应清除按下态");
}

/// 终端 resize 后按钮热区已重建：清掉按下态，但选中项与滚动位置不变。
#[test]
fn resize_clears_pressed_states_without_resetting_navigation() {
    let mut app = App::new(story_index("openui"));
    let variant = app
        .current()
        .variants
        .iter()
        .position(|variant| variant.key == "button")
        .expect("button variant");
    app.select_variant(variant);
    let before = dump_buffer(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let (x, y) = (area.top()..area.bottom())
        .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
        .find(|&(x, y)| before[(x, y)].symbol() == "继")
        .expect("主按钮必须出现在预览中");
    handle_mouse(
        &mut app,
        mouse(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    let StoryState::Document {
        scroll: document_scroll,
        pressed_button,
        ..
    } = &app.state
    else {
        panic!("应为文档预览");
    };
    assert_eq!(*pressed_button, Some(0));
    let document_scroll = *document_scroll;
    let selected_variant = app.variant;

    super::handle_resize(&mut app.state);
    let StoryState::Document {
        scroll,
        pressed_button,
        ..
    } = &app.state
    else {
        panic!("应为文档预览");
    };
    assert_eq!(*pressed_button, None, "resize 清除文档按钮按下态");
    assert_eq!(*scroll, document_scroll, "resize 不重置滚动位置");
    assert_eq!(app.variant, selected_variant, "resize 不重置选中 variant");

    // 流式 auto 按钮：resize 只清按下态，播放与 cursor 保留。
    let mut app = streaming_app("markdown");
    let _ = dump_screen(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let auto = crate::stories::streaming::test_progress_layout(area)
        .0
        .expect("auto 按钮可见");
    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::Down(MouseButton::Left), auto.x + 1, auto.y),
        area
    ));
    let auto_pressed = |app: &App| {
        let StoryState::Streaming(document) = &app.state else {
            panic!("expected streaming state");
        };
        document.auto_pressed()
    };
    assert!(auto_pressed(&app));
    let (cursor, _, scroll, _) = streaming_progress(&app);

    super::handle_resize(&mut app.state);
    assert!(!auto_pressed(&app), "resize 清除 auto 按下态");
    assert_eq!(streaming_progress(&app).0, cursor, "resize 不重置 cursor");
    assert_eq!(streaming_progress(&app).2, scroll, "resize 不重置滚动位置");
    assert!(
        crate::stories::streaming::is_animating(&app.state),
        "resize 不取消播放"
    );
}
