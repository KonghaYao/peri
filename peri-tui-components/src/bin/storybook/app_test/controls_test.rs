use super::*;

fn completion_app(variant: &str) -> App {
    let story = STORIES
        .iter()
        .position(|story| story.key == "completion")
        .expect("completion story");
    let mut app = App::new(story);
    let variant = app
        .current()
        .variants
        .iter()
        .position(|entry| entry.key == variant)
        .expect("completion variant");
    app.select_variant(variant);
    app
}

#[test]
fn completion_click_maps_the_scrolled_window_to_full_index() {
    let mut app = completion_app("scrolled");
    let area = Rect::new(0, 10, 60, 12);
    // 12 行、8 行窗口 → max_scroll = 4，第一内容行对应下标 4。
    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::Down(MouseButton::Left), 5, 11),
        area
    ));
    let StoryState::Completion { selected, .. } = &app.state else {
        panic!("expected completion state");
    };
    assert_eq!(*selected, 4, "第一内容行对应窗口起点 max_scroll");

    // 弹窗下边框之外不改变选择
    assert!(!handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::Down(MouseButton::Left), 5, 20),
        area
    ));
    let StoryState::Completion { selected, .. } = &app.state else {
        panic!("expected completion state");
    };
    assert_eq!(*selected, 4);
}

#[test]
fn completion_empty_popup_has_no_clickable_row() {
    let mut app = completion_app("empty");
    let area = Rect::new(0, 10, 60, 12);
    // 弹窗区域内点击被消费但不选中（空列表）
    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::Down(MouseButton::Left), 5, 11),
        area
    ));
    let StoryState::Completion { selected, .. } = &app.state else {
        panic!("expected completion state");
    };
    assert_eq!(*selected, 0);
    assert!(dump_screen(&mut app, 100, 32).contains("No matches"));
}

#[test]
fn completion_scrolled_dump_keeps_only_the_window() {
    let mut app = completion_app("scrolled");
    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("> /model:prod"), "选中行留在窗口内");
    assert!(screen.contains("/model:staging"));
    assert!(!screen.contains("/model:default"), "窗口外的候选不绘制");
    assert!(screen.contains("inline height 10"));
}

fn story_app(story: &str, variant: &str) -> App {
    let index = STORIES
        .iter()
        .position(|entry| entry.key == story)
        .unwrap_or_else(|| panic!("{story} story"));
    let mut app = App::new(index);
    let variant = app
        .current()
        .variants
        .iter()
        .position(|entry| entry.key == variant)
        .unwrap_or_else(|| panic!("{story}/{variant} variant"));
    app.select_variant(variant);
    app
}

fn overlay_state(app: &App) -> &crate::stories::overlay::OverlayState {
    match &app.state {
        StoryState::Overlay(state) => state,
        _ => panic!("expected overlay state"),
    }
}

/// 弹窗矩形来自故事自己的布局（与绘制同源）。
fn overlay_popup(app: &App, area: Rect) -> Rect {
    crate::stories::overlay::popup_bounds(overlay_state(app), area)
}

#[test]
fn overlay_only_buttons_decide_and_outside_clicks_are_left_to_the_host() {
    let mut app = story_app("overlay", "confirm");
    let area = Rect::new(0, 10, 60, 20);
    let popup = overlay_popup(&app, area);
    assert!(popup.width > 0 && popup.height > 0);

    // 外点：不消费、不确认（宿主继续路由）。
    assert!(!handle_story_mouse(
        &mut app.state,
        &mouse(
            MouseEventKind::Down(MouseButton::Left),
            popup.x - 2,
            popup.y + 2
        ),
        area
    ));
    assert_eq!(overlay_state(&app).confirmed, 0);
    assert_eq!(overlay_state(&app).outside, 1);

    for row in [popup.y, popup.y + 2, popup.bottom() - 2] {
        assert!(handle_story_mouse(
            &mut app.state,
            &mouse(MouseEventKind::Down(MouseButton::Left), popup.x + 3, row),
            area
        ));
    }
    assert_eq!(overlay_state(&app).confirmed, 0);
    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(
            MouseEventKind::Down(MouseButton::Left),
            popup.x + 3,
            popup.bottom() - 3
        ),
        area
    ));
    assert_eq!(overlay_state(&app).confirmed, 1);

    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("已确认 1 次"));
    assert!(screen.contains("outside clicks 1"));
}

#[test]
fn overlay_back_button_reports_back_instead_of_confirming() {
    let mut app = story_app("overlay", "confirm");
    let area = Rect::new(0, 10, 60, 20);
    let popup = overlay_popup(&app, area);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::stories::overlay::render(overlay_state(&app), area, &mut buf);
    let back = area
        .positions()
        .find(|&pos| buf[pos].symbol() == "返")
        .unwrap();
    assert_eq!(back.y, popup.bottom() - 3);

    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::Down(MouseButton::Left), back.x, back.y),
        area
    ));
    assert_eq!(overlay_state(&app).back, 1);
    assert_eq!(overlay_state(&app).confirmed, 0, "返回按钮不算确认");

    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("确认"), "动作行使用通用 Filled 按钮");
    assert!(screen.contains("返回"));
    assert!(screen.contains("back 1"));
}

#[test]
fn overlay_download_click_consumes_without_confirming() {
    let mut app = story_app("overlay", "download");
    let area = Rect::new(0, 10, 60, 20);
    let popup = overlay_popup(&app, area);

    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(
            MouseEventKind::Down(MouseButton::Left),
            popup.x + 2,
            popup.y + 2
        ),
        area
    ));
    assert_eq!(overlay_state(&app).confirmed, 0, "下载弹窗没有确认动作");
    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("下载主题 3/5"));
    assert!(screen.contains("→ statusline.toml"));
}

#[test]
fn overlay_wheel_inside_is_blocked_and_outside_scrolls_the_transcript() {
    let mut app = story_app("overlay", "confirm");
    let area = Rect::new(0, 10, 60, 20);
    let popup = overlay_popup(&app, area);

    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::ScrollDown, popup.x + 2, popup.y + 2),
        area
    ));
    assert_eq!(overlay_state(&app).scroll, 0, "弹窗内滚轮不滚消息区");

    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::ScrollDown, popup.x - 2, popup.y + 2),
        area
    ));
    assert_eq!(
        overlay_state(&app).scroll,
        crate::stories::WHEEL_ROWS,
        "弹窗外滚轮交给宿主消息区"
    );
}

fn spinner_state(app: &App) -> &crate::stories::spinner::SpinnerState {
    match &app.state {
        StoryState::Spinner(state) => state,
        _ => panic!("expected spinner state"),
    }
}

#[test]
fn spinner_idle_frame_never_advances() {
    let mut app = story_app("spinner", "idle");
    let area = Rect::new(0, 10, 40, 10);
    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::Down(MouseButton::Left), 2, 10),
        area
    ));
    assert_eq!(spinner_state(&app).frame, 0, "空闲底部固定第一帧");
    assert!(dump_screen(&mut app, 100, 32).contains("✳ 格物致知"));
}

#[test]
fn spinner_active_frame_is_host_owned_and_dump_is_reproducible() {
    let mut app = story_app("spinner", "active");
    let area = Rect::new(0, 10, 40, 10);
    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("✶ 思考中… (12s · ↓ 1.5k tokens)"));
    assert!(screen.contains("host frame 3 / 16"));

    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::Down(MouseButton::Left), 2, 10),
        area
    ));
    assert_eq!(spinner_state(&app).frame, 4);
}

#[test]
fn spinner_tool_glyph_matches_the_host_frame_set() {
    let mut app = story_app("spinner", "tool");
    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("⠼ Bash  cargo test"));
    assert!(screen.contains("tool glyph ⠼ · host frame 4 / 10"));
}

#[test]
fn spinner_shimmer_advances_with_the_host_frame_index() {
    let mut app = story_app("spinner", "shimmer");
    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("▸ Read 2 · Thought ×2 · Glob"));
    assert!(screen.contains("host frame 5 · row phase 500ms"));
    assert!(crate::stories::is_animating(&app.state));

    // 宿主时钟推进两帧：文字不变，扫光相位跟着帧序号走。
    let base = spinner_state(&app).last_tick();
    crate::stories::tick_at(&mut app.state, base + Duration::from_millis(200));
    assert_eq!(spinner_state(&app).frame, 7);
    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("▸ Read 2 · Thought ×2 · Glob"));
    assert!(screen.contains("host frame 7 · row phase 700ms"));
}

#[test]
fn spinner_active_advances_with_the_host_clock() {
    let mut app = story_app("spinner", "active");
    assert!(crate::stories::is_animating(&app.state));
    let base = spinner_state(&app).last_tick();

    // 250ms = 两帧，余下 50ms 留到下一次。
    crate::stories::tick_at(&mut app.state, base + Duration::from_millis(250));
    assert_eq!(spinner_state(&app).frame, 5);
    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("✸ 思考中…"));
    assert!(screen.contains("host frame 5 / 16"));

    // 距上一帧边界 110ms：再推进一帧，并保留 10ms 余数。
    crate::stories::tick_at(&mut app.state, base + Duration::from_millis(310));
    assert_eq!(spinner_state(&app).frame, 6);
    let screen = dump_screen(&mut app, 100, 32);
    assert!(screen.contains("✹ 思考中…"));
    assert!(screen.contains("host frame 6 / 16"));

    // 距上一帧边界 60ms：不足一帧。
    crate::stories::tick_at(&mut app.state, base + Duration::from_millis(360));
    assert_eq!(spinner_state(&app).frame, 6);
}

#[test]
fn spinner_idle_is_not_animated_by_the_host_clock() {
    let mut app = story_app("spinner", "idle");
    assert!(!crate::stories::is_animating(&app.state));
    let base = spinner_state(&app).last_tick();
    crate::stories::tick_at(&mut app.state, base + Duration::from_secs(5));
    assert_eq!(spinner_state(&app).frame, 0, "空闲底部固定第一帧");
}

#[test]
fn spinner_tool_rotates_with_the_host_clock() {
    let mut app = story_app("spinner", "tool");
    assert!(crate::stories::is_animating(&app.state));
    let base = spinner_state(&app).last_tick();
    crate::stories::tick_at(&mut app.state, base + Duration::from_millis(200));
    assert_eq!(spinner_state(&app).frame, 6);
}

#[test]
fn narrow_form_keeps_mouse_focus_inside_the_preview() {
    let mut app = story_app("form", "narrow");
    let _ = dump_screen(&mut app, 100, 30);
    let area = app.metrics.story_area;
    let click = |x| mouse(MouseEventKind::Down(MouseButton::Left), x, area.y + 2);
    assert!(!handle_story_mouse(
        &mut app.state,
        &click(area.x + 26),
        area
    ));
    assert!(handle_story_mouse(
        &mut app.state,
        &click(area.x + 25),
        area
    ));
    let mut buf = dump_buffer(&mut app, 100, 30);
    peri_tui_components::style::strip_buffer_colors(&mut buf);
    assert_eq!(buf[(area.x, area.y + 2)].symbol(), "❯");
    assert!(
        (area.x..area.x + 26).any(|x| buf[(x, area.y + 2)].modifier.contains(Modifier::REVERSED))
    );
}
