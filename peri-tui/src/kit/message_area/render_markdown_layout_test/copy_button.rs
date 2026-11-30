//! md 复制按钮：正文超过阈值才追加，嵌套/窄宽/用户气泡都不出现。

use super::*;

/// 顶层渲染（render_copy_button=true）时，超过 MD_COPY_MIN_CHARS（400）字符的
/// AssistantBubble 的正文后、尾随空行前追加复制按钮行：行首是正文竖线前缀
/// （左缘时间线不断链），按钮块右对齐在 content 列右缘。
#[test]
fn test_assistant_bubble_renders_copy_button() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(80);
    let vm = super::assistant_bubble_with_text(&"x".repeat(401), 1);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, btn, _, _) = render::vm_to_lines_cached(&vm, &grid, &mut cache, true);

    let btn = btn.expect("超过 400 字符的 AssistantBubble 应返回按钮布局");
    let btn_line = &lines[btn.logical_idx];
    let text: String = btn_line.spans.iter().map(|s| s.content.as_ref()).collect();
    let btn_width = 2 + crate::i18n::tr("msg-copy-md").width();
    let line_width = grid.first_prefix_width() + grid.content_width();
    let prefix_width = grid.cont_prefix_width();
    // 前缀 = 正文续行前缀（outer 空 + 竖线 + gap），随后填充空格把按钮右对齐
    let prefix = format!(" \u{2502}{}", " ".repeat(grid.gap as usize));
    assert_eq!(
        text,
        format!(
            "{}{}{}",
            prefix,
            " ".repeat(line_width - prefix_width - btn_width),
            " Copy "
        ),
        "按钮行 = 正文竖线前缀 + 前导填充空格（右对齐）+ 左右各 1 空格 + i18n 按钮文本"
    );
    assert_eq!(
        btn_line.spans[1].style.fg, lines[0].spans[1].style.fg,
        "按钮行竖线色 = 正文竖线色"
    );

    assert_eq!(
        btn.logical_idx,
        lines.len() - 1,
        "Wide 无尾随空行，按钮行为内容末行"
    );
    assert_eq!(
        btn.x_start,
        (line_width - btn_width) as u16,
        "点击区域 = 反色块本身（右对齐，不含前导填充）"
    );
    assert_eq!(btn.x_end, line_width as u16, "x_end = 行尾");
}

/// 宽度不足时按钮行会折行 → 不渲染按钮（也不返回布局）。
#[test]
fn test_copy_button_hidden_when_narrow() {
    crate::i18n::init(Some("en"));
    let vm = super::assistant_bubble_with_text(&"x".repeat(401), 2);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, btn, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(3), &mut cache, true);

    assert!(btn.is_none(), "宽度不足时不应返回按钮布局");
    let text = super::all_text(&lines);
    assert!(!text.contains("Copy"), "宽度不足时不应渲染按钮行");
}

/// 空文本不渲染按钮（没有可复制的内容），且返回 0 行。
#[test]
fn test_copy_button_hidden_for_empty_text() {
    let vm = super::assistant_bubble_with_text("", 3);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, btn, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    assert!(lines.is_empty());
    assert!(btn.is_none());
}

/// UserBubble 不渲染复制按钮（仅 AI 回复）。
#[test]
fn test_copy_button_hidden_for_user_bubble() {
    let vm = TuiRenderUnit::TuiUserBubble(crate::kit::tui_render_unit::TuiUserBubble {
        text: "my input".to_string(),
        attachments: Vec::new(),
        content_hash: 4,
        reminder: None,
        source: None,
        message_id: None,
    });
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, btn, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let text = super::all_text(&lines);
    assert!(!text.contains("Copy"), "UserBubble 不应包含复制按钮文本");
    assert!(btn.is_none());
}

/// 嵌套渲染（render_copy_button=false）不渲染复制按钮。
#[test]
fn test_copy_button_hidden_in_nested_render() {
    crate::i18n::init(Some("en"));
    let vm = super::assistant_bubble_with_text(&"x".repeat(401), 5);
    let lines = render::vm_to_lines(&vm, &GridSpec::grid_for(80));
    let text = super::all_text(&lines);
    assert!(!text.contains("Copy"), "嵌套渲染不应包含复制按钮行");
}

/// 短文本（≤400 字符）不渲染复制按钮。
#[test]
fn test_copy_button_hidden_for_short_text() {
    crate::i18n::init(Some("en"));
    for text in ["hello world".to_string(), "x".repeat(400)] {
        let vm = super::assistant_bubble_with_text(&text, 6);
        let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
        let (lines, btn, _, _) =
            render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

        assert!(btn.is_none(), "≤400 字符不应返回按钮布局");
        assert!(
            !super::all_text(&lines).contains("Copy"),
            "≤400 字符不应渲染按钮行"
        );
    }
}
