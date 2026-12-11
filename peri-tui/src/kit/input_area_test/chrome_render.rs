//! 输入区外围提示、队列与会话标题渲染。

use super::*;

/// Slice 3a：prompt 前缀宽度 = outer1 + accent1 + gap（§3.1 对齐）。
/// gap=1（Compact/Narrow）→ 3 列；gap=2（Wide/Standard）→ 4 列；
/// prompt_and_border_width 各加右预留 2 列。
#[test]
fn test_prompt_prefix_aligns_with_grid_content_start() {
    crate::kit::atoms::init_atoms();
    let narrow = GridSpec::grid_for(40); // Compact, gap=1
    let wide = GridSpec::grid_for(120); // Wide, gap=2
    assert_eq!(narrow.gap, 1);
    assert_eq!(wide.gap, 2);
    assert_eq!(render::prompt_and_border_width(narrow), 5);
    assert_eq!(render::prompt_and_border_width(wide), 6);

    // 正文起点 = 前缀宽度 = transcript first_prefix_width（outer+accent+gap）。
    let lines = render::build_composer_lines(vec![Line::from("hi".to_string())], false, narrow);
    let first = &lines[0].spans[0];
    assert_eq!(first.content, " ❯ ", "gap=1：前缀 3 列（1 空 + ❯ + 1 空）");
    assert_eq!(first.content.width(), narrow.first_prefix_width());

    let lines = render::build_composer_lines(vec![Line::from("hi".to_string())], false, wide);
    let first = &lines[0].spans[0];
    assert_eq!(first.content, " ❯  ", "gap=2：前缀 4 列（1 空 + ❯ + 2 空）");
    assert_eq!(first.content.width(), wide.first_prefix_width());

    // 续行前缀与首行同宽（accent 位置留空）。
    let multi = render::build_composer_lines(
        vec![Line::from("a".to_string()), Line::from("b".to_string())],
        false,
        wide,
    );
    assert_eq!(multi[1].spans[0].content.width(), wide.first_prefix_width());
}

/// Slice 3b：composer 上方 queued 队列行——`· {text}` 截断 + `· · ·` 溢出行。
/// 组件层先 take(QUEUE_VISIBLE_MAX=5) 再渲染：5 条 + 溢出标记 = 6 行。
#[test]
fn test_build_queue_lines_caps_at_five_and_more_row() {
    crate::kit::atoms::init_atoms();
    let items: Vec<String> = (0..5).map(|i| format!("prompt {i}")).collect();
    let lines = render::build_queue_lines(&items, true, 40);
    assert_eq!(lines.len(), 6, "5 条 + 1 行溢出标记");
    assert!(lines[0].spans[0].content.starts_with('·'));
    assert!(
        lines[5].spans[0].content.contains("· · ·"),
        "溢出行 `· · ·`"
    );
    // 无溢出标记时只有 items 行。
    assert_eq!(render::build_queue_lines(&items, false, 40).len(), 5);
    // 空队列 → 无行（不占高度）。
    assert!(render::build_queue_lines(&[], false, 40).is_empty());
    // 超长文本按宽度严格截断（含省略号 ≤ max_width）。
    let long = render::build_queue_lines(&["x".repeat(100)], false, 10);
    assert_eq!(long[0].spans[1].content.width(), 10);
}

/// Slice 3a：composer 标题/footer 行（§10）——show_top/show_bottom 组合。
#[test]
fn test_build_composer_block_titles_and_degrades() {
    crate::kit::atoms::init_atoms();
    i18n::init(None);
    // 全显示：top 仅保留 session title；footer 左 files 右资源线（CPU·MEM·ctx）。
    let full = render::build_composer_block(
        false,
        "session",
        Some("@ 2 files"),
        Some(Line::from(" CPU 75% · MEM 512MB · 42% ctx ")),
        true,
        true,
        80,
    );
    let rows = render_block_text(&full, 80, 4);
    assert!(
        !rows[0].contains("Auto Mode") && !rows[0].contains("gpt-5"),
        "title_top 不应重复显示状态栏已有的 mode/model：{:?}",
        rows[0]
    );
    assert!(
        rows[0].contains("session"),
        "title_top 右侧保留 session title"
    );
    assert!(
        rows[3].contains("@ 2 files"),
        "title_bottom 左侧附件计数：{:?}",
        rows[3]
    );
    assert!(
        rows[3].contains("MEM 512MB") && rows[3].contains("42% ctx"),
        "title_bottom 右侧资源线（MEM · ctx）：{:?}",
        rows[3]
    );

    // h<12：隐藏 session title。
    let no_top = render::build_composer_block(
        false,
        "session",
        Some("f"),
        Some(Line::from(" c ")),
        false,
        true,
        80,
    );
    let rows = render_block_text(&no_top, 80, 4);
    assert!(
        !rows[0].contains("session") && !rows[0].contains("·"),
        "h<12 隐藏 title_top 整行：{:?}",
        rows[0]
    );

    // h<8：title_bottom 也隐藏。
    let all_hidden = render::build_composer_block(
        false,
        "session",
        Some("f"),
        Some(Line::from(" c ")),
        false,
        false,
        80,
    );
    let rows = render_block_text(&all_hidden, 80, 4);
    assert!(
        !rows[0].contains("session") && !rows[3].contains("files"),
        "h<8 全部标题行隐藏"
    );
}

/// [回归测试] 空闲直接输入保持隐藏 Pending 行，但 composer 必须显示真实提交状态。
#[test]
#[serial]
fn test_composer_shows_submitting_without_delivery_or_session_title() {
    crate::kit::atoms::init_atoms();
    for language in ["en", "zh-CN"] {
        i18n::init(Some(language));
        let title = i18n::tr("composer-submitting");
        let block = render::build_composer_block(false, &title, None, None, true, false, 80);
        let rows = render_block_text(&block, 80, 3);
        assert!(rows[0].replace(' ', "").contains(&title));
        let narrow_title = crate::truncate::truncate_by_width(&title, 5);
        let narrow = render::build_composer_block(false, &narrow_title, None, None, true, false, 8);
        let rows = render_block_text(&narrow, 8, 3);
        assert!(
            rows[0].replace(' ', "").contains(&narrow_title),
            "{language}: title={narrow_title:?}, rendered={:?}",
            rows[0]
        );
    }
}

#[test]
fn test_build_session_title_line_has_palette_bg() {
    crate::kit::atoms::init_atoms();
    let line = super::build_session_title_line("修复登录");
    let span = &line.spans[0];
    let style = span.style;
    // 底色来自主题 palette（非 Reset），前景与底色对比
    assert_ne!(style.bg, Some(ratatui::style::Color::Reset));
    assert_ne!(style.fg, Some(ratatui::style::Color::Reset));
    assert!(style.add_modifier.contains(ratatui::style::Modifier::BOLD));
    // 文本带两侧空格（标签内边距）
    assert!(span.content.starts_with(' '));
    assert!(span.content.ends_with(' '));
}
