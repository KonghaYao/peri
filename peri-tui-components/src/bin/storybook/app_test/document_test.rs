use super::*;

#[test]
fn rich_text_document_covers_markdown_features() {
    let mut app = App::new(story_index("markdown"));
    app.select_variant(0); // rich-text
    let screen = dump_screen(&mut app, 100, 200);
    for needle in [
        "Peri 富文本渲染",
        "inline code",
        "Peri 文档 (https://example.com/docs)",
        "Peri 组件文档 (https://example.com/components)",
        "& < >",
        "*不是斜体*",
        "Ctrl+C",
        "Setext 二级标题",
        "• 嵌套三级",
        "3. 有序列表从 3 开始编号",
        "│ fn render_markdown",
        "│ {",
        "左对齐",
        "────",
        "[Image: 本地架构图] (docs/architecture.png)",
        "[Remote image: 远程示意图] (https://example.com/diagram.png)",
        "组件预览",
    ] {
        assert!(screen.contains(needle), "missing {needle}: {screen}");
    }
}

#[test]
fn markdown_table_renders_unicode_grid() {
    let mut app = App::new(story_index("markdown"));
    app.select_variant(4); // table
    let screen = dump_screen(&mut app, 100, 40);
    for drawing in ["┌", "┬", "├", "┼", "└"] {
        assert!(screen.contains(drawing), "missing {drawing}: {screen}");
    }
    for cell in ["左对齐", "居中", "右对齐", "1,024", "空单元格"] {
        assert!(screen.contains(cell), "missing {cell}: {screen}");
    }
}

#[test]
fn markdown_code_block_keeps_source_text() {
    let mut app = App::new(story_index("markdown"));
    app.select_variant(3); // code
    let screen = dump_screen(&mut app, 100, 45);
    assert!(
        screen.contains("fn render_markdown(source: &str)"),
        "{screen}"
    );
    assert!(
        screen.contains("parse_markdown(source, 80, palette, base_fg)"),
        "{screen}"
    );
    assert!(screen.contains("+ new line"), "{screen}");
    assert!(
        screen.contains("unknown info string falls back to plain text"),
        "{screen}"
    );
}

#[test]
fn openui_components_render_from_genui_fences() {
    let mut app = App::new(story_index("openui"));

    app.select_variant(8); // progress
    let progress = dump_screen(&mut app, 100, 32);
    assert!(progress.contains("解析 70%"), "{progress}");
    assert!(progress.contains('━'), "{progress}");

    app.select_variant(10); // button
    let button = dump_screen(&mut app, 100, 32);
    assert!(button.contains("继续"), "{button}");
    assert!(button.contains("查看文档"), "{button}");

    app.select_variant(11); // bar-chart
    let chart = dump_screen(&mut app, 100, 32);
    assert!(chart.contains('█'), "{chart}");
    assert!(chart.contains("Markdown"), "{chart}");
    assert!(chart.contains(" 42"), "{chart}");

    app.select_variant(12); // sparkline
    let sparkline = dump_screen(&mut app, 100, 32);
    assert!(sparkline.contains("延迟抖动"), "{sparkline}");
    assert!(sparkline.contains('▁'), "{sparkline}");
    assert!(sparkline.contains('█'), "{sparkline}");
}

#[test]
fn openui_button_shows_pressed_style_until_mouse_up_or_cancel() {
    let mut app = App::new(story_index("openui"));
    let variant = app
        .current()
        .variants
        .iter()
        .position(|variant| variant.key == "button")
        .unwrap();
    app.select_variant(variant);
    let pressed_index = |app: &App| match &app.state {
        StoryState::Document { pressed_button, .. } => *pressed_button,
        _ => panic!("应为文档预览"),
    };

    let before = dump_buffer(&mut app, 100, 32);
    let area = app.metrics.story_area;
    let (x, y) = (area.top()..area.bottom())
        .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
        .find(|&(x, y)| before[(x, y)].symbol() == "继")
        .expect("主按钮必须出现在预览中");
    let normal = &before[(x, y)];
    assert!(normal.modifier.contains(Modifier::REVERSED));
    assert_eq!(pressed_index(&app), None);

    let down = mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    handle_mouse(&mut app, down);
    assert_eq!(pressed_index(&app), Some(0));
    let held = dump_buffer(&mut app, 100, 32);
    assert_eq!(held[(x, y)].symbol(), normal.symbol());
    assert_ne!(held[(x, y)].style(), normal.style());
    assert!(held[(x, y)].modifier.contains(Modifier::BOLD));
    assert!(!held[(x, y)].modifier.contains(Modifier::REVERSED));
    assert_eq!(held[(x + 5, y)], before[(x + 5, y)]);

    handle_mouse(
        &mut app,
        mouse(MouseEventKind::Drag(MouseButton::Left), x, area.bottom()),
    );
    assert_eq!(pressed_index(&app), Some(0), "拖拽期间保留按下态");
    handle_mouse(&mut app, mouse(MouseEventKind::Moved, x, area.bottom()));
    assert_eq!(
        pressed_index(&app),
        None,
        "终端丢失 release 后 Moved 必须清除按下态"
    );
    assert_eq!(dump_buffer(&mut app, 100, 32), before);
    handle_mouse(
        &mut app,
        mouse(MouseEventKind::Down(MouseButton::Left), x, y),
    );
    assert_eq!(pressed_index(&app), Some(0));
    handle_mouse(
        &mut app,
        mouse(MouseEventKind::Up(MouseButton::Left), x, area.bottom()),
    );
    assert_eq!(pressed_index(&app), None);
    assert_eq!(dump_buffer(&mut app, 100, 32), before);

    for cancel in [
        mouse(MouseEventKind::Down(MouseButton::Left), x + 5, y),
        mouse(MouseEventKind::Down(MouseButton::Left), x, area.bottom()),
        mouse(MouseEventKind::ScrollDown, x, y),
    ] {
        handle_mouse(&mut app, down);
        assert_eq!(pressed_index(&app), Some(0));
        handle_mouse(&mut app, cancel);
        assert_eq!(pressed_index(&app), None);
        assert_eq!(dump_buffer(&mut app, 100, 32), before);
    }
}

#[test]
fn document_button_hit_accounts_for_segment_gap_card_and_scroll() {
    let mut app = App::new(story_index("openui"));
    app.state = StoryState::Document {
        content: DocumentContent::Markdown(
            "正文\n\n```gen-ui\nroot = Card([Button(\"继续\", @ToAssistant(\"go\"))])\n```\n\n结尾",
        ),
        scroll: 0,
        h_scroll: 0,
        pressed_button: None,
        h_drag: None,
        layout: None,
    };
    let area = Rect::new(4, 7, 25, 4);
    let wheel = mouse(MouseEventKind::ScrollDown, area.x, area.y);
    assert!(handle_story_mouse(&mut app.state, &wheel, area));
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    crate::stories::render_story(&mut app.state, area, &mut buffer);
    let (x, y) = (area.top()..area.bottom())
        .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
        .find(|&(x, y)| buffer[(x, y)].symbol() == "继")
        .expect("滚动后应看得到卡片里的按钮");
    assert_eq!(x, area.x + 3, "卡片边框、卡片留白与按钮留白各占一列");
    assert!(handle_story_mouse(
        &mut app.state,
        &mouse(MouseEventKind::Down(MouseButton::Left), x, y),
        area,
    ));
    assert!(matches!(
        app.state,
        StoryState::Document {
            pressed_button: Some(0),
            scroll: 1..,
            ..
        }
    ));
    crate::stories::render_story(&mut app.state, area, &mut buffer);
    assert!(buffer[(x, y)].modifier.contains(Modifier::BOLD));
    assert!(!buffer[(x, y)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn document_wheel_scrolls_three_rows_and_clamps() {
    let mut app = App::new(story_index("markdown"));
    app.select_variant(2); // lists: taller than the viewport
    let area = Rect::new(0, 10, 40, 6);

    let StoryState::Document {
        content: DocumentContent::Markdown(source),
        scroll,
        ..
    } = &app.state
    else {
        panic!("expected document state");
    };
    assert_eq!(*scroll, 0);
    let source = *source;
    let max_scroll = document_max_scroll(source, area.width as usize, area.height as usize);
    assert!(max_scroll > 3, "fixture must overflow the viewport");

    let wheel = mouse(MouseEventKind::ScrollDown, 5, 10);
    assert!(handle_story_mouse(&mut app.state, &wheel, area));
    let StoryState::Document { scroll, .. } = &app.state else {
        panic!("expected document state");
    };
    assert_eq!(*scroll, 3);

    for _ in 0..40 {
        handle_story_mouse(&mut app.state, &wheel, area);
    }
    let StoryState::Document { scroll, .. } = &app.state else {
        panic!("expected document state");
    };
    assert_eq!(*scroll, max_scroll);

    let wheel_up = mouse(MouseEventKind::ScrollUp, 5, 10);
    for _ in 0..40 {
        handle_story_mouse(&mut app.state, &wheel_up, area);
    }
    let StoryState::Document { scroll, .. } = &app.state else {
        panic!("expected document state");
    };
    assert_eq!(*scroll, 0);

    // Left clicks inside the document are consumed but stay inert.
    let click = mouse(MouseEventKind::Down(MouseButton::Left), 5, 10);
    assert!(handle_story_mouse(&mut app.state, &click, area));
    let StoryState::Document { scroll, .. } = &app.state else {
        panic!("expected document state");
    };
    assert_eq!(*scroll, 0);
}

#[test]
fn rich_text_applies_inline_styles() {
    let initial = STORIES[story_index("markdown")].variants[0].initial;
    let StoryState::Document {
        content: DocumentContent::Markdown(source),
        ..
    } = initial()
    else {
        panic!("expected document state");
    };
    let lines = document_lines(source, 68);

    // Wrapping splits styled runs into per-grapheme spans, so resolve the style of
    // the span that covers the first character of the needle.
    let style_at = |needle: &str| {
        for line in &lines {
            let text: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            if let Some(byte_index) = text.find(needle) {
                let char_index = text[..byte_index].chars().count();
                let mut offset = 0;
                for span in &line.spans {
                    offset += span.content.chars().count();
                    if char_index < offset {
                        return span.style;
                    }
                }
            }
        }
        panic!("missing styled text {needle:?}");
    };

    assert!(style_at("粗体").add_modifier.contains(Modifier::BOLD));
    assert!(style_at("斜体").add_modifier.contains(Modifier::ITALIC));
    let bold_italic = style_at("粗斜体").add_modifier;
    assert!(bold_italic.contains(Modifier::BOLD) && bold_italic.contains(Modifier::ITALIC));
    assert!(
        style_at("删除线")
            .add_modifier
            .contains(Modifier::CROSSED_OUT)
    );
    assert!(
        style_at("Peri 文档")
            .add_modifier
            .contains(Modifier::UNDERLINED)
    );
    assert!(style_at("inline code").fg.is_some());
    assert!(
        style_at("Peri 富文本渲染")
            .add_modifier
            .contains(Modifier::BOLD)
    );

    let rule = "─".repeat(68);
    assert!(
        lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.content == rule))
    );
}

#[test]
fn mermaid_story_is_the_only_mermaid_entry_with_33_limu_variants() {
    let mermaid_stories: Vec<&str> = STORIES
        .iter()
        .filter(|story| story.key.contains("mermaid"))
        .map(|story| story.key)
        .collect();
    assert_eq!(mermaid_stories, ["mermaid"], "只保留一个 Mermaid story");
    for removed in ["mermaid-matrix", "mermaid-unsupported", "mermaid-compare"] {
        assert!(
            STORIES.iter().all(|story| story.key != removed),
            "{removed} 旧 story 必须移除"
        );
    }
    let story = story_index("mermaid");
    assert_eq!(STORIES[story].title, "Mermaid");
    assert_eq!(STORIES[story].variants.len(), 33, "33 类 limu 图型");
    for (index, variant) in STORIES[story].variants.iter().enumerate() {
        let mut app = App::new(story);
        app.select_variant(index);
        assert!(
            matches!(
                &app.state,
                StoryState::Document {
                    content: DocumentContent::MermaidMatrix { .. },
                    ..
                }
            ),
            "{} 必须是 80/40 两档 limu 矩阵文档",
            variant.key
        );
    }
}

#[test]
fn mermaid_story_renders_real_limu_output_at_both_widths() {
    let story = story_index("mermaid");
    for (key, output) in [
        ("gitGraph", "current branch: main"),
        ("pie", "Dogs  386  79%"),
    ] {
        let variant = variant_index(story, key);
        let mut app = App::new(story);
        app.select_variant(variant);
        let screen = dump_screen(&mut app, 100, 120);
        for needle in [
            &format!("{key} · limu 可画"),
            "limu @ 80 列",
            "limu @ 40 列",
            "结果：",
            "· limu",
            "33 类均由 limu 支持",
            "mermaid-text 仅作为回退引擎",
            output,
        ] {
            assert!(screen.contains(needle), "{key} 缺少 {needle:?}:\n{screen}");
        }
    }
}

#[test]
fn cli_list_has_single_mermaid_story_and_no_legacy_keys() {
    let entries: Vec<(&str, &str)> = crate::list_entries().collect();
    let mermaid_entries: Vec<(&str, &str)> = entries
        .iter()
        .copied()
        .filter(|(story, _)| story.contains("mermaid"))
        .collect();
    assert_eq!(mermaid_entries.len(), 33, "--list 中 mermaid 变体数");
    assert!(mermaid_entries.iter().all(|(story, _)| *story == "mermaid"));
    for removed in ["mermaid-matrix", "mermaid-unsupported", "mermaid-compare"] {
        assert!(
            entries.iter().all(|(story, _)| *story != removed),
            "--list 不得出现旧 story {removed}"
        );
    }
    let mut stories: Vec<&str> = entries.iter().map(|(story, _)| *story).collect();
    stories.sort_unstable();
    stories.dedup();
    assert_eq!(
        stories
            .iter()
            .filter(|story| story.contains("mermaid"))
            .count(),
        1,
        "--list 只出现一个 mermaid story"
    );
    assert_eq!(stories.len(), STORIES.len(), "--list 与注册表一致");
    let mut keys: Vec<&str> = STORIES.iter().map(|story| story.key).collect();
    keys.sort_unstable();
    let len = keys.len();
    keys.dedup();
    assert_eq!(keys.len(), len, "story key 不得重复");
}

fn h_scroll(state: &StoryState) -> usize {
    match state {
        StoryState::Document { h_scroll, .. } => *h_scroll,
        _ => panic!("expected document state"),
    }
}

fn row_text(buf: &ratatui::buffer::Buffer, area: Rect, row: u16) -> String {
    (area.left()..area.right())
        .map(|x| buf[(x, row)].symbol())
        .collect()
}

#[test]
fn mermaid_horizontal_scroll_uses_wheel_and_draggable_bar() {
    let mut app = App::new(story_index("mermaid"));
    let area = Rect::new(0, 0, 60, 20);
    let content = match &app.state {
        StoryState::Document { content, .. } => *content,
        _ => panic!("expected document state"),
    };
    let max = document_h_scroll_max(content, area.width as usize, area.height as usize);
    assert!(max > 20, "官方流程图应远超 60 列视口");

    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::stories::render_story(&mut app.state, area, &mut buf);
    let bar_row = row_text(&buf, area, area.bottom() - 1);
    assert!(
        bar_row.contains('◄') && bar_row.contains('►'),
        "底部应有横向滚动条: {bar_row:?}"
    );
    let top_border = row_text(&buf, area, area.y + 1);

    // 横向滚轮按列推进，两端 clamp；内容真的按列左移。
    let right = mouse(MouseEventKind::ScrollRight, 2, 2);
    assert!(handle_story_mouse(&mut app.state, &right, area));
    assert_eq!(h_scroll(&app.state), 8);
    let mut shifted = ratatui::buffer::Buffer::empty(area);
    crate::stories::render_story(&mut app.state, area, &mut shifted);
    assert_ne!(
        row_text(&shifted, area, area.y + 1),
        top_border,
        "滚动后同一行应显示不同的列"
    );
    for _ in 0..40 {
        handle_story_mouse(&mut app.state, &right, area);
    }
    assert_eq!(h_scroll(&app.state), max);
    let left = mouse(MouseEventKind::ScrollLeft, 2, 2);
    for _ in 0..40 {
        handle_story_mouse(&mut app.state, &left, area);
    }
    assert_eq!(h_scroll(&app.state), 0);

    // Shift+滚轮等价于横向滚轮：逐列推进而不是纵向滚动，两端同样 clamp。
    let shift_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 2,
        row: 2,
        modifiers: KeyModifiers::SHIFT,
    };
    assert!(handle_story_mouse(&mut app.state, &shift_down, area));
    assert_eq!(h_scroll(&app.state), 8, "Shift+滚轮应横向平移");
    for _ in 0..40 {
        handle_story_mouse(&mut app.state, &shift_down, area);
    }
    assert_eq!(h_scroll(&app.state), max);
    let shift_up = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 2,
        row: 2,
        modifiers: KeyModifiers::SHIFT,
    };
    for _ in 0..40 {
        handle_story_mouse(&mut app.state, &shift_up, area);
    }
    assert_eq!(h_scroll(&app.state), 0);

    // 按在轨道右端：thumb 跳到最右并开始拖拽；拖回左端回到 0。
    let bar_y = area.bottom() - 1;
    let press = mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.right() - 3,
        bar_y,
    );
    assert!(handle_story_mouse(&mut app.state, &press, area));
    assert_eq!(h_scroll(&app.state), max);
    let drag = mouse(MouseEventKind::Drag(MouseButton::Left), area.x + 1, bar_y);
    assert!(handle_story_mouse(&mut app.state, &drag, area));
    assert_eq!(h_scroll(&app.state), 0);
    // 拖出左边界仍停在 0；松开后拖拽态结束，散落的 Drag 不再消费。
    let drag_out = mouse(MouseEventKind::Drag(MouseButton::Left), area.x, bar_y);
    assert!(handle_story_mouse(&mut app.state, &drag_out, area));
    assert_eq!(h_scroll(&app.state), 0);
    let up = mouse(MouseEventKind::Up(MouseButton::Left), area.x, bar_y);
    assert!(handle_story_mouse(&mut app.state, &up, area));
    let stray = mouse(MouseEventKind::Drag(MouseButton::Left), area.x + 10, bar_y);
    assert!(!handle_story_mouse(&mut app.state, &stray, area));

    // 终端丢失 release 后只剩 Moved：按下态与 thumb 拖拽一起清掉。
    let press = mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.right() - 3,
        bar_y,
    );
    assert!(handle_story_mouse(&mut app.state, &press, area));
    assert_eq!(h_scroll(&app.state), max);
    let moved = mouse(MouseEventKind::Moved, area.x + 20, bar_y);
    assert!(!handle_story_mouse(&mut app.state, &moved, area));
    let stray = mouse(MouseEventKind::Drag(MouseButton::Left), area.x + 1, bar_y);
    assert!(!handle_story_mouse(&mut app.state, &stray, area));
    assert_eq!(h_scroll(&app.state), max, "Moved 之后散落的 Drag 不得移动");
}

#[test]
fn one_row_mermaid_pans_horizontally_without_a_scrollbar() {
    let mut app = App::new(story_index("mermaid"));
    let area = Rect::new(0, 0, 20, 1);
    let content = match &app.state {
        StoryState::Document { content, .. } => *content,
        _ => panic!("expected document state"),
    };
    let max = document_h_scroll_max(content, area.width as usize, area.height as usize);
    assert!(max > 20, "20 列视口应明显放不下官方流程图");

    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::stories::render_story(&mut app.state, area, &mut buf);
    assert!(
        !row_text(&buf, area, area.y).contains('◄'),
        "一行高的视口没有空间渲染横向滚动条"
    );

    // 没有条也要能平移，否则被裁掉的列永远看不到。
    let right = mouse(MouseEventKind::ScrollRight, 2, 0);
    assert!(handle_story_mouse(&mut app.state, &right, area));
    assert_eq!(h_scroll(&app.state), 8);
    let left = mouse(MouseEventKind::ScrollLeft, 2, 0);
    assert!(handle_story_mouse(&mut app.state, &left, area));
    assert_eq!(h_scroll(&app.state), 0);
    let shift_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 2,
        row: 0,
        modifiers: KeyModifiers::SHIFT,
    };
    assert!(handle_story_mouse(&mut app.state, &shift_down, area));
    assert_eq!(h_scroll(&app.state), 8, "Shift+滚轮同样不受滚动条影响");
}

#[test]
fn markdown_documents_stay_wrapped_without_a_horizontal_bar() {
    let mut app = App::new(story_index("markdown"));
    app.select_variant(0);
    let area = Rect::new(0, 0, 40, 6);
    let content = match &app.state {
        StoryState::Document { content, .. } => *content,
        _ => panic!("expected document state"),
    };
    assert_eq!(document_h_scroll_max(content, 40, 6), 0);
    let right = mouse(MouseEventKind::ScrollRight, 2, 2);
    assert!(!handle_story_mouse(&mut app.state, &right, area));
    // 没有横向条时 Shift+滚轮退回纵向滚动，横向偏移保持 0。
    let shift_down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 2,
        row: 2,
        modifiers: KeyModifiers::SHIFT,
    };
    assert!(handle_story_mouse(&mut app.state, &shift_down, area));
    assert_eq!(h_scroll(&app.state), 0);

    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::stories::render_story(&mut app.state, area, &mut buf);
    let bottom = row_text(&buf, area, area.bottom() - 1);
    assert!(!bottom.contains('◄'), "Markdown 不应出现横向滚动条");
}

#[test]
fn answer_examples_render_their_evidence_in_the_document_pane() {
    let story = story_index("openui");
    for (key, tokens) in [
        ("native-table", ["方案", "156", "338", "┬"]),
        ("timeline", ["编译", "4–9", "20–27", "━"]),
        ("heatmap", ["网关", "15:00", "█", "12"]),
        ("trends", ["旧版", "153", "108", "▁"]),
        ("environments", ["dev", "prod", "可重置", "必须人工审批"]),
        ("release", ["峰值内存", "338 MiB", "→", "上线前"]),
        ("checks", ["36/48", "回归风险", "阅读位置", "展开失败明细"]),
        (
            "details",
            ["发布准备", "只读检查", "查看清单", "起草复查问题"],
        ),
    ] {
        let mut app = App::new(story);
        app.select_variant(variant_index(story, key));
        let screen = dump_screen(&mut app, 100, 32);
        let area = app.metrics.story_area;
        let body = screen
            .lines()
            .skip(usize::from(area.y))
            .take(usize::from(area.height))
            .filter_map(|line| line.split_once("││").map(|(_, pane)| pane))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!body.contains("gen-ui:"), "{key}: {body}");
        for token in tokens {
            assert!(body.contains(token), "{key}: missing {token} in {body}");
        }
    }
}
