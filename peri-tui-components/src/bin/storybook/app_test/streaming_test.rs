use super::*;

#[test]
fn streaming_variants_dump_the_same_mid_stream_frame() {
    for (story_key, note) in [
        (
            "markdown",
            "逐块到达的 Markdown 渐进渲染；dump 固定在中段。",
        ),
        ("openui", "先画已完成的行，等到进度参数闭合再显示分数。"),
    ] {
        let story = story_index(story_key);
        let variant = variant_index(story, "streaming");
        let mut first = App::new(story);
        first.select_variant(variant);
        let mid = dump_screen(&mut first, 100, 32);
        let mut second = App::new(story);
        second.select_variant(variant);
        assert_eq!(
            mid,
            dump_screen(&mut second, 100, 32),
            "{story_key}: 固定中段必须逐字节一致"
        );
        assert!(mid.contains(note), "{story_key}: note 可见");

        let (cursor, source) = streaming_cursor(&first);
        assert!(source.is_char_boundary(cursor));
        if story_key == "markdown" {
            let percent = cursor * 100 / source.len();
            assert!(
                (45..=60).contains(&percent),
                "markdown 初始进度 {percent}% 应落在 45%~60%"
            );
            assert!(mid.contains("代码块"), "已渲染的完整块应可见");
            assert!(mid.contains("fn s"), "正在增长的代码块应可见");
        } else {
            assert!(mid.contains("流式卡片"), "半截围栏应解析出已到达的组件");
            assert!(
                !mid.contains("gen-ui:") && mid.contains('…'),
                "等待参数时不出现临时报错"
            );
        }
    }
}

#[test]
fn streaming_auto_plays_to_the_complete_document() {
    let cases = [("markdown", "整篇文档抵达末尾"), ("openui", "生成进度")];
    for (story_key, tail) in cases {
        let mut app = streaming_app(story_key);
        // 先渲染一次建立布局缓存：起播后 cursor 变化必须让它失效，画面才会增长。
        let mid = dump_screen(&mut app, 100, 32);
        let area = app.metrics.story_area;
        let mid_body = body_text(&mid, area);
        let auto = crate::stories::streaming::test_progress_layout(area)
            .0
            .expect("100x32 下 auto 按钮可见");
        let (from, source) = streaming_cursor(&app);
        assert!(!crate::stories::streaming::is_animating(&app.state));

        let click = mouse(MouseEventKind::Down(MouseButton::Left), auto.x + 1, auto.y);
        assert!(handle_story_mouse(&mut app.state, &click, area));
        assert_eq!(streaming_cursor(&app).0, from, "点击按钮本身不 seek");
        let play = crate::stories::streaming::autoplay(&app.state).expect("点击后开始播放");
        assert_eq!(play.from, from, "{story_key}: 从当前 cursor 起播");
        assert!(crate::stories::streaming::is_animating(&app.state));
        let up = mouse(MouseEventKind::Up(MouseButton::Left), auto.x + 1, auto.y);
        assert!(handle_story_mouse(&mut app.state, &up, area));

        // 1.5 秒 → 约一半；误差不超过源码长度的 2%。
        crate::stories::streaming::tick_at(
            &mut app.state,
            play.start + Duration::from_millis(1500),
        );
        let (half, _) = streaming_cursor(&app);
        assert!(
            from < half && half < source.len(),
            "{story_key}: 中点应在两端之间（{from} < {half} < {}）",
            source.len()
        );
        let expected = from + (source.len() - from) / 2;
        let tolerance = source.len() * 2 / 100;
        assert!(
            half.abs_diff(expected) <= tolerance,
            "{story_key}: 1.5s 偏差 {} 超过 2% 源码长度（{}）",
            half.abs_diff(expected),
            tolerance
        );
        assert!(
            crate::stories::streaming::is_animating(&app.state),
            "{story_key}: 播放中"
        );
        // 同一 100x32 尺寸下只比正文（去掉进度行），证明新文本真的进了正文。
        let half_screen = dump_screen(&mut app, 100, 32);
        let half_body = body_text(&half_screen, area);
        assert_ne!(
            mid_body, half_body,
            "{story_key}: 播放期间正文随 cursor 增长"
        );

        // 播放中再点一次：以当前 cursor 重新计时 3 秒。
        let click = mouse(MouseEventKind::Down(MouseButton::Left), auto.x + 1, auto.y);
        assert!(handle_story_mouse(&mut app.state, &click, area));
        let replay = crate::stories::streaming::autoplay(&app.state).expect("重新播放");
        assert_eq!(replay.from, half, "{story_key}: 再次点击从当前 cursor 重播");

        crate::stories::streaming::tick_at(&mut app.state, replay.start + Duration::from_secs(3));
        assert_eq!(streaming_cursor(&app), (source.len(), source));
        assert!(
            !crate::stories::streaming::is_animating(&app.state),
            "{story_key}: 到点清空播放态"
        );
        // 到点后的 tick 无副作用。
        crate::stories::streaming::tick_at(&mut app.state, replay.start + Duration::from_secs(30));
        assert_eq!(streaming_cursor(&app), (source.len(), source));

        // 完成后的正文继续增长；滚到底后在同一 100x32 画面里应看到结尾文本。
        let done = dump_screen(&mut app, 100, 32);
        assert_ne!(
            half_body,
            body_text(&done, area),
            "{story_key}: 完成后正文再次增长"
        );
        let wheel = mouse(MouseEventKind::ScrollDown, area.x, area.y);
        for _ in 0..40 {
            handle_story_mouse(&mut app.state, &wheel, area);
        }
        let end_body = body_text(&dump_screen(&mut app, 100, 32), area);
        assert!(
            end_body.contains(tail),
            "{story_key}: 结尾文本 {tail:?} 应在同一尺寸的正文中"
        );
        if story_key == "openui" {
            assert!(!end_body.contains("gen-ui:"), "围栏闭合后不再降级");
            assert!(end_body.contains("继续"), "闭合后渲染出真实组件");
        }
    }
}

#[test]
fn streaming_tick_without_auto_never_advances() {
    for story_key in ["markdown", "openui"] {
        let mut app = streaming_app(story_key);
        let before = streaming_cursor(&app);
        assert!(!crate::stories::streaming::is_animating(&app.state));
        // 停住不动 10 秒：没有点击 auto 就不得有任何自动推进。
        crate::stories::streaming::tick_at(
            &mut app.state,
            Instant::now() + Duration::from_secs(10),
        );
        assert_eq!(
            streaming_cursor(&app),
            before,
            "{story_key}: 空闲 tick 不得自动播放"
        );
    }

    // 非 streaming 状态不看时钟也不变。
    let mut state = (STORIES[0].variants[0].initial)();
    crate::stories::streaming::tick_at(&mut state, Instant::now() + Duration::from_secs(10));
    assert!(!crate::stories::streaming::is_animating(&state));
    let StoryState::TextArea { editor, .. } = &state else {
        panic!("expected textarea state");
    };
    assert!(editor.text.is_empty());
}

fn progress_label(cursor: usize, source: &str) -> String {
    let rounded = (cursor * 100 + source.len() / 2) / source.len();
    let percent = if cursor < source.len() {
        rounded.min(99)
    } else {
        100
    };
    format!("{percent:>4}%")
}

/// 进度条行的 dump 文本：标签在最右端，`dump_screen` 去行尾空白不会削掉它。
fn progress_line(app: &App, screen: &str) -> String {
    let bar = crate::stories::streaming::test_bar_area(app.metrics.story_area);
    screen
        .lines()
        .nth(usize::from(bar.y))
        .unwrap_or_default()
        .to_owned()
}

/// 进度条行之外的正文文本：同一尺寸下比较，避免 resize 重建布局混入结论。
fn body_text(screen: &str, area: Rect) -> String {
    let body_end = area.bottom().saturating_sub(1) as usize;
    screen
        .lines()
        .enumerate()
        .filter(|(row, _)| (area.y as usize..body_end).contains(row))
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn streaming_progress_bar_dump_is_deterministic() {
    for (story_key, range) in [("markdown", 50..=65), ("openui", 62..=78)] {
        let mut first = streaming_app(story_key);
        let screen = dump_screen(&mut first, 100, 32);
        let mut second = streaming_app(story_key);
        assert_eq!(
            screen,
            dump_screen(&mut second, 100, 32),
            "{story_key}: 进度条初始帧必须逐字节一致"
        );

        let (cursor, source, scroll, pressed) = streaming_progress(&first);
        assert_eq!(
            (scroll, pressed),
            (0, None),
            "{story_key}: dump 不产生交互状态"
        );
        let label = progress_label(cursor, source);
        let percent: usize = label.trim_end_matches('%').trim().parse().unwrap();
        assert!(
            range.contains(&percent),
            "{story_key}: 初始进度 {percent}% 应落在 {range:?}"
        );

        let line = progress_line(&first, &screen);
        assert!(line.contains('█'), "{story_key}: 已到达部分: {line:?}");
        assert!(line.contains('░'), "{story_key}: 未到达轨道: {line:?}");
        assert!(
            line.contains(&label),
            "{story_key}: 百分比标签 {label:?}: {line:?}"
        );
    }
}

#[test]
fn streaming_progress_bar_clicks_seek_the_source() {
    for (story_key, tail) in [("markdown", "整篇文档抵达末尾"), ("openui", "生成进度")]
    {
        let mut app = streaming_app(story_key);
        let _ = dump_screen(&mut app, 100, 32);
        let area = app.metrics.story_area;
        let bar = crate::stories::streaming::test_bar_area(area);
        assert!(bar.width > 20, "{story_key}: 轨道宽度 {}", bar.width);

        let mut previous = 0;
        for fraction in [25u16, 75, 100] {
            let column = bar.x + (bar.width * fraction / 100).min(bar.width - 1);
            let click = mouse(MouseEventKind::Down(MouseButton::Left), column, bar.y);
            assert!(
                handle_story_mouse(&mut app.state, &click, area),
                "{story_key}: 进度条行内点击应被消费"
            );
            let (cursor, source, scroll, pressed) = streaming_progress(&app);
            assert!(
                source.is_char_boundary(cursor),
                "{story_key}: {fraction}% 落在 UTF-8 边界"
            );
            assert!(
                cursor > previous,
                "{story_key}: {fraction}% 列推进 cursor（{previous} → {cursor}）"
            );
            assert_eq!(
                (scroll, pressed),
                (0, None),
                "{story_key}: 点击不改滚动/按钮态"
            );
            previous = cursor;
            let up = mouse(MouseEventKind::Up(MouseButton::Left), column, bar.y);
            assert!(handle_story_mouse(&mut app.state, &up, area));
        }

        let (cursor, source, scroll, pressed) = streaming_progress(&app);
        assert_eq!(cursor, source.len(), "{story_key}: 100% 列到达源码末尾");
        assert_eq!((scroll, pressed), (0, None));

        // 100% 时整条轨道都是已到达色，标签读数固定为 100%。
        let screen = dump_screen(&mut app, 100, 32);
        let line = progress_line(&app, &screen);
        assert!(
            !line.contains('░'),
            "{story_key}: 100% 无未到达轨道: {line:?}"
        );
        assert!(
            line.contains(" 100%"),
            "{story_key}: 标签应为 100%: {line:?}"
        );

        // 结尾文本只在完整文档出现；用高画面确认尾部确实抵达。
        let full = dump_screen(&mut app, 100, 200);
        assert!(full.contains(tail), "{story_key}: 结尾文本 {tail:?} 可见");
    }
}

#[test]
fn streaming_progress_bar_drag_tracks_the_column_until_up() {
    let mut app = streaming_app("markdown");
    let _ = dump_screen(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let bar = crate::stories::streaming::test_bar_area(area);
    assert!(bar.width > 20, "轨道宽度 {}", bar.width);

    let down = mouse(
        MouseEventKind::Down(MouseButton::Left),
        bar.x + bar.width / 4,
        bar.y,
    );
    assert!(handle_story_mouse(&mut app.state, &down, area));
    let (down_cursor, _, _, _) = streaming_progress(&app);

    // 纵向离开进度条行仍按列继续拖拽。
    let drag = mouse(
        MouseEventKind::Drag(MouseButton::Left),
        bar.x + bar.width / 2,
        bar.y.saturating_sub(2),
    );
    assert!(
        handle_story_mouse(&mut app.state, &drag, area),
        "拖拽中的 Drag 应被消费"
    );
    let (drag_cursor, _, scroll, pressed) = streaming_progress(&app);
    assert!(drag_cursor > down_cursor, "拖拽推进 cursor");
    assert_eq!((scroll, pressed), (0, None));

    // 两端越界按列 clamp。
    let beyond = mouse(
        MouseEventKind::Drag(MouseButton::Left),
        bar.right() + 20,
        bar.y,
    );
    assert!(handle_story_mouse(&mut app.state, &beyond, area));
    let (end_cursor, source, _, _) = streaming_progress(&app);
    assert_eq!(end_cursor, source.len(), "右端越界 clamp 到源码末尾");
    assert!(source.is_char_boundary(end_cursor));

    let before = mouse(
        MouseEventKind::Drag(MouseButton::Left),
        bar.x.saturating_sub(10),
        bar.y,
    );
    assert!(handle_story_mouse(&mut app.state, &before, area));
    let (zero_cursor, _, _, _) = streaming_progress(&app);
    assert_eq!(zero_cursor, 0, "左端越界 clamp 到 0");

    let up = mouse(MouseEventKind::Up(MouseButton::Left), bar.x, bar.y);
    assert!(handle_story_mouse(&mut app.state, &up, area));
    let after = mouse(
        MouseEventKind::Drag(MouseButton::Left),
        bar.x + bar.width * 3 / 4,
        bar.y,
    );
    assert!(
        !handle_story_mouse(&mut app.state, &after, area),
        "未拖拽的 Drag 返回 false"
    );
    let (after_cursor, _, _, _) = streaming_progress(&app);
    assert_eq!(after_cursor, 0, "Up 之后的 Drag 不改 cursor");
}

#[test]
fn streaming_progress_row_never_presses_document_buttons() {
    let mut app = streaming_app("openui");
    let _ = dump_screen(&mut app, 100, 60);
    let area = app.metrics.story_area;
    let last_doc_row = area.bottom() - 1;
    let bar = crate::stories::streaming::test_bar_area(area);
    assert_eq!(bar.y, last_doc_row, "轨道就是预览区最后一行");

    // 拖到 100%：完整文档（含 GenUI 按钮）一次可见，热区坐标与真实布局一致。
    let seek = mouse(
        MouseEventKind::Down(MouseButton::Left),
        bar.right() - 1,
        bar.y,
    );
    assert!(handle_story_mouse(&mut app.state, &seek, area));
    let up = mouse(
        MouseEventKind::Up(MouseButton::Left),
        bar.right() - 1,
        bar.y,
    );
    assert!(handle_story_mouse(&mut app.state, &up, area));
    let (cursor, source, _, _) = streaming_progress(&app);
    assert_eq!(cursor, source.len(), "拖到 100% 显示完整文档");
    let _ = dump_screen(&mut app, 100, 60);

    // 先在文档区探出按钮热区：证明这份文档确实有可命中的按钮。
    let mut button_cell = None;
    'probe: for _ in 0..40 {
        for row in area.y..last_doc_row {
            for column in area.x..area.right().saturating_sub(1) {
                let down = mouse(MouseEventKind::Down(MouseButton::Left), column, row);
                handle_story_mouse(&mut app.state, &down, area);
                let pressed = streaming_progress(&app).3;
                let up = mouse(MouseEventKind::Up(MouseButton::Left), column, row);
                handle_story_mouse(&mut app.state, &up, area);
                if pressed.is_some() {
                    button_cell = Some((column, row));
                    break 'probe;
                }
            }
        }
        let wheel = mouse(MouseEventKind::ScrollDown, area.x, area.y);
        handle_story_mouse(&mut app.state, &wheel, area);
    }
    let (_button_column, button_row) = button_cell.expect("完整文档的按钮热区应可命中");
    assert!(button_row < last_doc_row, "按钮热区位于文档区");

    let before = streaming_progress(&app);
    let click = mouse(
        MouseEventKind::Down(MouseButton::Left),
        bar.x + bar.width / 2,
        last_doc_row,
    );
    assert!(
        handle_story_mouse(&mut app.state, &click, area),
        "进度条行点击被消费"
    );
    let after = streaming_progress(&app);
    assert_eq!(after.3, None, "进度条行点击不得命中按钮热区");
    assert_eq!(after.2, before.2, "进度条行点击不改滚动");
    assert_ne!(after.0, before.0, "进度条行点击只改进度");
}

#[test]
fn streaming_document_area_of_one_row_skips_the_progress_bar() {
    let mut app = streaming_app("markdown");
    let area = Rect::new(0, 0, 24, 1);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::stories::render_story(&mut app.state, area, &mut buf, true);

    let mut text = String::new();
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            text.push_str(buf[(x, y)].symbol());
        }
    }
    assert!(
        !text.contains('░') && !text.contains('█'),
        "高度 1 不画进度条: {text:?}"
    );
    assert!(!text.trim().is_empty(), "高度 1 仍渲染文档首行: {text:?}");

    // 高度 2 是边界：最后一行让给进度条，文档只剩首行。
    let mut app = streaming_app("markdown");
    let area = Rect::new(0, 0, 24, 2);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::stories::render_story(&mut app.state, area, &mut buf, true);
    let bar = crate::stories::streaming::test_bar_area(area);
    assert_eq!(bar.y, area.bottom() - 1, "高度 2 的进度条在最后一行");
    let bar_line: String = (area.x..area.right())
        .map(|x| buf[(x, bar.y)].symbol())
        .collect();
    assert!(
        bar_line.contains('█') || bar_line.contains('░'),
        "高度 2 画进度条: {bar_line:?}"
    );
    let doc_line: String = (area.x..area.right())
        .map(|x| buf[(x, area.y)].symbol())
        .collect();
    assert!(
        !doc_line.trim().is_empty(),
        "高度 2 仍渲染文档首行: {doc_line:?}"
    );
}

#[test]
fn auto_at_full_progress_restarts_from_zero() {
    let mut app = streaming_app("markdown");
    let _ = dump_screen(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let bar = crate::stories::streaming::test_bar_area(area);
    let auto = crate::stories::streaming::test_progress_layout(area)
        .0
        .expect("auto 按钮可见");

    // 先把进度拖到 100%。
    let seek = mouse(
        MouseEventKind::Down(MouseButton::Left),
        bar.right() - 1,
        bar.y,
    );
    assert!(handle_story_mouse(&mut app.state, &seek, area));
    let up = mouse(
        MouseEventKind::Up(MouseButton::Left),
        bar.right() - 1,
        bar.y,
    );
    assert!(handle_story_mouse(&mut app.state, &up, area));
    let (cursor, source) = streaming_cursor(&app);
    assert_eq!(cursor, source.len(), "拖到 100%");

    // 100% 时点击 auto：先归零，再从 0 播到 100%。
    let click = mouse(MouseEventKind::Down(MouseButton::Left), auto.x + 1, auto.y);
    assert!(handle_story_mouse(&mut app.state, &click, area));
    assert_eq!(streaming_cursor(&app).0, 0, "100% 起播先回到 0");
    let play = crate::stories::streaming::autoplay(&app.state).expect("重新播放");
    assert_eq!(play.from, 0);
    crate::stories::streaming::tick_at(&mut app.state, play.start + Duration::from_secs(3));
    assert_eq!(streaming_cursor(&app), (source.len(), source));
    assert!(!crate::stories::streaming::is_animating(&app.state));
}

#[test]
fn dragging_the_track_cancels_playback_and_seeks() {
    let mut app = streaming_app("markdown");
    let _ = dump_screen(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let (auto, bar, _) = crate::stories::streaming::test_progress_layout(area);
    let auto = auto.expect("auto 按钮可见");

    let start = mouse(MouseEventKind::Down(MouseButton::Left), auto.x + 1, auto.y);
    assert!(handle_story_mouse(&mut app.state, &start, area));
    assert!(crate::stories::streaming::is_animating(&app.state));

    // 播放中按住轨道：立即取消播放并按列 seek（拖拽优先）。
    let (_, source) = streaming_cursor(&app);
    let column = bar.x + bar.width / 3;
    let down = mouse(MouseEventKind::Down(MouseButton::Left), column, bar.y);
    assert!(handle_story_mouse(&mut app.state, &down, area));
    assert!(
        !crate::stories::streaming::is_animating(&app.state),
        "按住拖拽条立刻取消播放"
    );
    let expected = source.floor_char_boundary(
        source.len() * usize::from(column - bar.x + 1) / usize::from(bar.width),
    );
    let (seeked, _, _, _) = streaming_progress(&app);
    assert_eq!(seeked, expected, "按下位置立刻生效");

    crate::stories::streaming::tick_at(&mut app.state, Instant::now() + Duration::from_secs(3));
    assert_eq!(streaming_progress(&app).0, seeked, "取消后 tick 不再推进");

    // 松开后也不会自动继续。
    let up = mouse(MouseEventKind::Up(MouseButton::Left), column, bar.y);
    assert!(handle_story_mouse(&mut app.state, &up, area));
    crate::stories::streaming::tick_at(&mut app.state, Instant::now() + Duration::from_secs(3));
    assert_eq!(streaming_progress(&app).0, seeked, "松开后不自动继续");
}

#[test]
fn auto_button_presses_with_selected_style_and_restores_on_up() {
    let mut app = streaming_app("markdown");
    let _ = dump_screen(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let auto = crate::stories::streaming::test_progress_layout(area)
        .0
        .expect("auto 按钮可见");
    assert_eq!(auto.width, 8, "[ auto ] 占 8 列");

    let before = dump_buffer(&mut app, 100, 32);
    let label: String = (auto.x..auto.right())
        .map(|x| before[(x, auto.y)].symbol())
        .collect();
    assert_eq!(label, "[ auto ]", "按钮文本来自 ButtonChrome");
    let normal = before[(auto.x, auto.y)].clone();
    assert_eq!(
        normal.fg,
        theme().semantic.text.primary,
        "未按下与普通主按钮一致"
    );
    assert_eq!(normal.bg, theme().semantic.surface.default);
    assert!(!normal.modifier.contains(Modifier::BOLD));

    let (cursor, _) = streaming_cursor(&app);
    let auto_pressed = |app: &App| {
        let StoryState::Streaming(document) = &app.state else {
            panic!("expected streaming state");
        };
        document.auto_pressed()
    };
    assert!(!auto_pressed(&app));
    let down = mouse(MouseEventKind::Down(MouseButton::Left), auto.x + 1, auto.y);
    assert!(handle_story_mouse(&mut app.state, &down, area));
    assert!(auto_pressed(&app));
    assert_eq!(
        streaming_cursor(&app).0,
        cursor,
        "点击按钮本身不改变 cursor"
    );
    let started = crate::stories::streaming::autoplay(&app.state)
        .expect("按下 auto 后播放开始")
        .start;
    let held = dump_buffer(&mut app, 100, 32);
    let pressed = &held[(auto.x, auto.y)];
    assert_eq!(pressed.symbol(), "[");
    assert_eq!(
        pressed.fg,
        theme().semantic.surface.default,
        "按下用反色前景"
    );
    assert_eq!(pressed.bg, theme().semantic.accent, "按下用反色背景");
    assert!(pressed.modifier.contains(Modifier::BOLD));

    // 拖出按钮即恢复未按下态。
    let drag_out = mouse(
        MouseEventKind::Drag(MouseButton::Left),
        auto.right() + 2,
        auto.y,
    );
    assert!(handle_story_mouse(&mut app.state, &drag_out, area));
    assert!(!auto_pressed(&app), "拖出按钮恢复未按下态");
    assert_eq!(
        dump_buffer(&mut app, 100, 32),
        before,
        "拖出按钮恢复未按下态且不 seek"
    );

    // 未松开前拖回按钮：恢复按下样式，但不重启播放、不 seek。
    let drag_in = mouse(MouseEventKind::Drag(MouseButton::Left), auto.x + 1, auto.y);
    assert!(handle_story_mouse(&mut app.state, &drag_in, area));
    assert!(auto_pressed(&app), "拖回按钮恢复按下样式");
    let play = crate::stories::streaming::autoplay(&app.state).expect("播放仍在进行");
    assert_eq!(play.from, cursor, "拖出再拖回不重启播放");
    assert_eq!(play.start, started, "拖出再拖回不重启播放");
    assert_eq!(streaming_cursor(&app).0, cursor, "拖出再拖回不 seek");
    assert_eq!(
        dump_buffer(&mut app, 100, 32)[(auto.x, auto.y)].bg,
        theme().semantic.accent,
        "拖回后仍是按下样式"
    );

    let down = mouse(MouseEventKind::Down(MouseButton::Left), auto.x + 1, auto.y);
    assert!(handle_story_mouse(&mut app.state, &down, area));
    let up = mouse(MouseEventKind::Up(MouseButton::Left), auto.x + 1, auto.y);
    assert!(handle_story_mouse(&mut app.state, &up, area));
    assert!(!auto_pressed(&app), "Up 后恢复未按下态");
    assert_eq!(dump_buffer(&mut app, 100, 32), before, "Up 后恢复未按下态");
    assert_eq!(streaming_cursor(&app).0, cursor, "按钮只负责播放，不 seek");
}

#[test]
fn lost_release_clears_the_auto_press_on_move() {
    let mut app = streaming_app("markdown");
    let _ = dump_screen(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let auto = crate::stories::streaming::test_progress_layout(area)
        .0
        .expect("auto 按钮可见");
    let auto_pressed = |app: &App| {
        let StoryState::Streaming(document) = &app.state else {
            panic!("expected streaming state");
        };
        document.auto_pressed()
    };

    let down = mouse(MouseEventKind::Down(MouseButton::Left), auto.x + 1, auto.y);
    assert!(handle_story_mouse(&mut app.state, &down, area));
    assert!(auto_pressed(&app), "按下 auto 进入按下态");

    // 终端丢失 release：只剩 Moved 也要清掉悬空的按下态。
    let moved = mouse(MouseEventKind::Moved, auto.x + 1, auto.y);
    handle_story_mouse(&mut app.state, &moved, area);
    assert!(!auto_pressed(&app), "Moved 清除悬空的按下态");
    assert!(
        crate::stories::streaming::is_animating(&app.state),
        "只清按下态，不取消正在播放的 auto"
    );
}

#[test]
fn streaming_progress_layout_is_responsive() {
    // 先丢百分比、再丢按钮：18 列三者齐全，13 列起保留按钮，9 列起只剩标签。
    // 预览区最右一列留给文档滚动条，所以行宽 = 预览区宽 - 1。
    let geometry = |row_width: u16| {
        crate::stories::streaming::test_progress_layout(Rect::new(0, 0, row_width + 1, 2))
    };
    let (auto, bar, label) = geometry(20);
    assert!(auto.is_some(), "20 列三者齐全");
    assert_eq!((bar.x, bar.width), (9, 6), "按钮 8 列 + 1 列间隔");
    assert!(label);

    let (auto, bar, label) = geometry(18);
    assert!(auto.is_some(), "18 列仍三者齐全");
    assert_eq!((bar.x, bar.width), (9, 4));
    assert!(label);

    for width in [17, 13] {
        let (auto, bar, label) = geometry(width);
        assert!(auto.is_some(), "{width} 列先丢百分比、保留按钮");
        assert_eq!((bar.x, bar.width), (9, width - 9));
        assert!(!label, "{width} 列不再显示百分比");
    }
    for width in [12, 9] {
        let (auto, bar, label) = geometry(width);
        assert!(auto.is_none(), "{width} 列放不下按钮");
        assert_eq!(bar.width, width - 5);
        assert!(label, "{width} 列仍显示百分比");
    }
    let (auto, bar, label) = geometry(8);
    assert!(auto.is_none());
    assert_eq!(bar.width, 8);
    assert!(!label, "窄轨道不画百分比");

    // 预览区被压到 40 列总宽：行宽 17，按钮必须保留，否则无法启动播放。
    let mut app = streaming_app("markdown");
    let screen = dump_screen(&mut app, 40, 10);
    assert!(screen.contains("peri-tui storybook"));
    let area = app.metrics.story_area;
    let (auto, bar, label) = crate::stories::streaming::test_progress_layout(area);
    assert!(auto.is_some(), "40x10 的预览行仍保留 [ auto ]");
    assert!(!label, "40x10 先丢百分比标签");
    assert_eq!(bar.width, 8);
    let line = progress_line(&app, &screen);
    assert!(line.contains("[ auto ]"), "按钮可见: {line:?}");
    assert!(
        line.contains('█') || line.contains('░'),
        "进度条行存在: {line:?}"
    );
    assert!(!line.contains('%'), "窄行不再显示百分比: {line:?}");
}

#[test]
fn clicking_the_percentage_label_does_not_seek() {
    let mut app = streaming_app("markdown");
    let _ = dump_screen(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let (_, bar, label) = crate::stories::streaming::test_progress_layout(area);
    assert!(label, "100 列宽应显示百分比标签");
    let before = streaming_cursor(&app).0;
    // 标签紧贴轨道右缘，第一格就是 bar.right()。
    let down = mouse(MouseEventKind::Down(MouseButton::Left), bar.right(), bar.y);
    assert!(handle_story_mouse(&mut app.state, &down, area));
    assert_eq!(
        streaming_cursor(&app).0,
        before,
        "百分比标签不是 seek 区，误点不应跳到 100%"
    );
}
