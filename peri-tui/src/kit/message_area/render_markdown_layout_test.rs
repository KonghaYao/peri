use super::Instant;
use super::TuiAssistantBubble;
use super::TuiRenderUnit;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::message_area::render;
use unicode_width::UnicodeWidthStr;

use crate::kit::entry_render_cache::EntryRenderOptions;
use crate::kit::message_area::grid::ZoneTransition;

// ── md 复制按钮 ─────────────────────────────────────────────────────────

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

// ── md 行宽回归（§6.2 竖线连续性）──────────────────────────────────────

/// [Fix] markdown 段落行必须在 convert 阶段折行到 content 宽度——否则超宽行
/// 到达渲染层后会被视口 Paragraph 二次折行，折出的行丢失 `│` 竖线前缀
/// （左侧竖线被打断）。
#[test]
fn test_assistant_md_paragraph_lines_stay_within_viewport() {
    let grid = GridSpec::grid_for(80); // content = 74，前缀 = 6
    let text = format!("{} 结尾", "word ".repeat(40)); // 200+ 字符超宽行
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text,
            reasoning: None,
            message_id: None,
            content_hash: 1,
        }
        .into(),
    );
    let lines = render::vm_to_lines(&vm, &grid);
    assert!(!lines.is_empty(), "应有渲染行");
    {
        let iteration_items = lines.iter().enumerate();
        for (i, l) in iteration_items {
            let w: usize = l.spans.iter().map(|s| s.content.width()).sum();
            assert!(
                w <= 80,
                "行 {i} 宽度 {w} 超过视口 80：{:#?}",
                super::line_text(l)
            );
        }
    }
    // 每行第 2 个 span 都是竖线前缀（Wide 无 leading 空行，正文行自身带前缀）
    {
        let iteration_items = lines.iter().enumerate();
        for (i, l) in iteration_items {
            if l.spans.is_empty() {
                continue;
            }
            assert_eq!(
                l.spans[1].content.as_ref(),
                "\u{2502}",
                "行 {i} 缺竖线前缀：{:#?}",
                super::line_text(l)
            );
        }
    }
}

/// [Fix] 全块类型（heading / list / code / 段落 + 行内样式）超宽行都在
/// convert 阶段折行：每行（前缀 + 内容）≤ 视口宽度，竖线前缀连续。
#[test]
fn test_assistant_md_all_block_types_stay_within_viewport() {
    let grid = GridSpec::grid_for(80);
    let text = [
        format!("# {}", "很长的标题".repeat(30)),
        format!("- {}", "列表项内容".repeat(40)),
        format!("段落正文 {}", "**加粗强调** ".repeat(30)),
        "```".to_string(),
        format!("let long_code = {}", "x".repeat(200)),
        "```".to_string(),
    ]
    .join("\n");
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text,
            reasoning: None,
            message_id: None,
            content_hash: 2,
        }
        .into(),
    );
    let lines = render::vm_to_lines(&vm, &grid);
    assert!(lines.len() > 1, "应有渲染行");
    {
        let iteration_items = lines.iter().enumerate();
        for (i, l) in iteration_items {
            if l.spans.is_empty() {
                continue; // 段间空行
            }
            let w: usize = l.spans.iter().map(|s| s.content.width()).sum();
            assert!(
                w <= 80,
                "行 {i} 宽度 {w} 超过视口 80：{:#?}",
                super::line_text(l)
            );
            assert_eq!(
                l.spans[1].content.as_ref(),
                "\u{2502}",
                "行 {i} 缺竖线前缀：{:#?}",
                super::line_text(l)
            );
        }
    }
    // 折行不丢内容：代码行 x 总数守恒；`**` 强调文本仍完整
    let all = super::all_text(&lines);
    assert_eq!(all.matches('x').count(), 200, "代码行折行不丢内容");
    assert!(
        all.replace('*', "").contains("加粗强调"),
        "段落折行不丢内容"
    );
}

/// [Fix] 折行后的行语义复制仍剥离 `│ ` gutter——复制文本不含 UI chrome。
#[test]
fn test_semantic_wrapped_md_line_strips_prefix() {
    let grid = GridSpec::grid_for(60); // 窄 content，保证段落折行
    let text = format!("{} 结尾", "word ".repeat(40));
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text,
            reasoning: None,
            message_id: None,
            content_hash: 3,
        }
        .into(),
    );
    let lines = render::vm_to_lines(&vm, &grid);
    let sem_lines: Vec<String> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| !l.spans.is_empty())
        .map(|(idx, _l)| super::semantic_copy_tests::sem_at(&vm, idx, &grid).unwrap_or_default())
        .collect();
    let joined = sem_lines.join("");
    assert!(
        joined.starts_with("word word"),
        "语义复制以正文开始（无 `│ ` gutter），实际: {joined:?}"
    );
    assert!(
        joined.ends_with("结尾"),
        "语义复制保留全部内容（折行不丢字），实际: {joined:?}"
    );
    assert!(
        !joined.contains('\u{2502}'),
        "语义复制不含竖线字符，实际: {joined:?}"
    );
}

// ── T3：Image segment 渲染层（│ 前缀 + 段间隙规则）────────────────────

/// 独占图片段：渲染输出带 │ 前缀、独占段前后各有一空行（§3.5 间隙规则）。
#[test]
fn test_image_standalone_segment_rendering() {
    let vm = super::assistant_bubble_with_text("before\n\n![a](u)\n\nafter", 7);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let img_idx = texts
        .iter()
        .position(|t| t.contains("[Image: a] (u)"))
        .expect("应渲染出降级行 [Image: a] (u)");
    assert!(
        texts[img_idx].contains('\u{2502}'),
        "Image 段行应带 │ 前缀，实际: {:?}",
        texts[img_idx]
    );
    assert!(
        super::is_blank_separator(&lines[img_idx - 1]),
        "独占段前应有空行"
    );
    assert!(
        super::is_blank_separator(&lines[img_idx + 1]),
        "独占段后应有空行"
    );
}

/// 行内图片段：前后无空行（拆段后仍属同一视觉段落，§3.5 行内规则）。
#[test]
fn test_image_inline_segment_no_gap() {
    let vm = super::assistant_bubble_with_text("before ![a](u) after", 8);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let img_idx = texts
        .iter()
        .position(|t| t.contains("[Image: a] (u)"))
        .expect("应渲染出降级行");
    assert!(
        !super::is_blank_separator(&lines[img_idx - 1]),
        "行内图片段前不应有空行，实际: {:?}",
        texts[img_idx - 1]
    );
    assert!(
        !super::is_blank_separator(&lines[img_idx + 1]),
        "行内图片段后不应有空行，实际: {:?}",
        texts[img_idx + 1]
    );
    // 前后文本保留在同一连续流中（无竖线之外的内容丢失）
    assert!(
        texts[img_idx - 1].contains("before "),
        "行内图片前文本应保留"
    );
    assert!(
        texts[img_idx + 1].contains(" after"),
        "行内图片后文本应保留"
    );
}

/// [P1-1 回归] 跨段独立图片 `![a](u)\n\n![b](v)`：两降级行之间必须有空行
/// （§3.5「独占段前后有空行」）——同段多图已在 convert 层合并为单段，
/// 此处 [Image, Image] 跨段走默认 gap 规则。
#[test]
fn test_image_cross_paragraph_rendering() {
    let vm = super::assistant_bubble_with_text("![a](u)\n\n![b](v)", 7);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let a_idx = texts
        .iter()
        .position(|t| t.contains("[Image: a] (u)"))
        .expect("应渲染出第一张降级行");
    let b_idx = texts
        .iter()
        .position(|t| t.contains("[Image: b] (v)"))
        .expect("应渲染出第二张降级行");
    assert_eq!(
        b_idx - a_idx,
        2,
        "两降级行之间应有恰好 1 空行，实际: {:?}",
        &texts[a_idx..b_idx]
    );
    assert!(
        super::is_blank_separator(&lines[a_idx + 1]),
        "跨段独立图片之间应有空行（P1-1）"
    );
}

/// [P1-1] 同段多图 `![a](u) ![b](v)`：合并为单段 → 两降级行连续无空行
/// （convert 层合并，render 层默认规则不误加空行）。
#[test]
fn test_image_same_paragraph_multiple_no_gap() {
    let vm = super::assistant_bubble_with_text("![a](u) ![b](v)", 7);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let a_idx = texts
        .iter()
        .position(|t| t.contains("[Image: a] (u)"))
        .expect("应渲染出第一张降级行");
    let b_idx = texts
        .iter()
        .position(|t| t.contains("[Image: b] (v)"))
        .expect("应渲染出第二张降级行");
    assert_eq!(b_idx - a_idx, 1, "同段多图之间无空行（P1-1）");
}

// ── 列表项间距（列表项之间空行）─────────────────────────────────────────

/// 顶层列表项之间恰好一行空行（终态路径）。
#[test]
fn test_top_level_list_items_separated_by_blank_line() {
    let vm = super::assistant_bubble_with_text("- alpha\n- beta\n- gamma", 80);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let index_of = |needle: &str| {
        lines
            .iter()
            .position(|l| super::line_text(l).contains(needle))
            .unwrap_or_else(|| {
                panic!(
                    "应渲染出列表项 {needle:?}，实际: {:?}",
                    super::all_text(&lines)
                )
            })
    };
    let (alpha, beta, gamma) = (index_of("alpha"), index_of("beta"), index_of("gamma"));
    assert_eq!(beta, alpha + 2, "alpha/beta 之间应恰好 1 空行");
    assert_eq!(gamma, beta + 2, "beta/gamma 之间应恰好 1 空行");
    assert!(super::is_blank_separator(&lines[alpha + 1]));
    assert!(super::is_blank_separator(&lines[beta + 1]));
    for idx in [alpha, beta, gamma] {
        assert!(
            super::line_text(&lines[idx]).contains('\u{2022}'),
            "列表标记应保留，实际: {:?}",
            super::line_text(&lines[idx])
        );
    }
}

/// 嵌套列表在渲染层保持紧凑：子项紧跟父项，回到下一个顶层项时插空行
/// （流式路径；列表不进入 stable chunk，全部在可变尾部渲染）。
#[test]
fn test_nested_list_items_stay_compact_between_top_level_items() {
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: Some(Instant::now()),
            duration_ms: None,
            text: "- parent\n  - child a\n  - child b\n- sibling".to_string(),
            reasoning: None,
            message_id: None,
            content_hash: 81,
        }
        .into(),
    );
    let grid = GridSpec::grid_for(80);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let mut layout = crate::kit::message_area::vm_cache::MarkdownLineCache::default();
    let (lines, ..) = render::vm_to_lines_with_options(
        &vm,
        &grid,
        &mut md_cache,
        Some(&mut layout),
        EntryRenderOptions::isolated(ZoneTransition::None, false),
    );

    let index_of = |needle: &str| {
        lines
            .iter()
            .position(|l| super::line_text(l).contains(needle))
            .unwrap_or_else(|| {
                panic!(
                    "应渲染出列表项 {needle:?}，实际: {:?}",
                    super::all_text(&lines)
                )
            })
    };
    let (parent, child_a, child_b, sibling) = (
        index_of("parent"),
        index_of("child a"),
        index_of("child b"),
        index_of("sibling"),
    );
    assert_eq!(child_a, parent + 1, "子项应紧跟父项，无空行");
    assert_eq!(child_b, child_a + 1, "同级子项之间无空行");
    assert!(
        super::is_blank_separator(&lines[sibling - 1]),
        "回到顶层项（sibling）前应有空行，实际: {:?}",
        super::line_text(&lines[sibling - 1])
    );
}

// ── 终端 resize（宽度变化）───────────────────────────────────────────────

/// 终端 resize 后同一流式消息的 stable chunk 重建：不得 panic。
///
/// 回归背景：宽度变化会清空 `MarkdownLineCache` 并重建全部 stable chunk；
/// 旧 `retain_and_wrap` 在空 lines 的 chunk 上越界索引 → TUI panic
/// （`index out of bounds: the len is 0 but the index is 0`）。
#[test]
fn test_assistant_bubble_resize_rebuilds_stable_chunks_without_panic() {
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            // 流式路径（started_at 有值）→ parse_markdown_chunks_cached 冻结 stable chunk。
            started_at: Some(Instant::now()),
            duration_ms: None,
            text: "段落甲\n\n段落乙\n\n段落丙".to_string(),
            reasoning: None,
            message_id: None,
            content_hash: 77,
        }
        .into(),
    );

    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let mut layout = crate::kit::message_area::vm_cache::MarkdownLineCache::default();

    for term in [80u16, 30, 55, 20] {
        let grid = GridSpec::grid_for(term);
        let (lines, ..) = render::vm_to_lines_with_options(
            &vm,
            &grid,
            &mut md_cache,
            Some(&mut layout),
            EntryRenderOptions::isolated(ZoneTransition::None, false),
        );

        let (_, stable) = layout
            .stable_overlay()
            .expect("流式 AssistantBubble 应产生 stable overlay");
        let stable_text: String = stable
            .iter()
            .flat_map(|chunk| chunk.iter().map(super::line_text))
            .collect();
        assert!(
            stable_text.contains("段落甲"),
            "term={term}: resize 后 stable chunk 内容不得丢失，实际 {stable_text:?}"
        );
        assert!(!lines.is_empty(), "term={term}: 渲染行不得为空");
    }
}

/// 无前导竖线的 GFM 表格（合法写法）不得被冻结进 stable chunk。
///
/// stable 渲染路径只处理 `MarkdownSegment::Text`；表格段冻结进 stable 后
/// 既渲染为空（内容丢失），又会在宽度变化时触发空 chunk 越界。
#[test]
fn test_streaming_table_without_leading_pipe_stays_visible() {
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: Some(Instant::now()),
            duration_ms: None,
            text: "甲 | 乙\n--- | ---\n丙 | 丁\n\n表格后的段落".to_string(),
            reasoning: None,
            message_id: None,
            content_hash: 78,
        }
        .into(),
    );

    let grid = GridSpec::grid_for(80);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let mut layout = crate::kit::message_area::vm_cache::MarkdownLineCache::default();
    let (lines, ..) = render::vm_to_lines_with_options(
        &vm,
        &grid,
        &mut md_cache,
        Some(&mut layout),
        EntryRenderOptions::isolated(ZoneTransition::None, false),
    );

    let stable_text: String = layout
        .stable_overlay()
        .map(|(_, stable)| {
            stable
                .iter()
                .flat_map(|chunk| chunk.iter().map(super::line_text))
                .collect::<String>()
        })
        .unwrap_or_default();
    let rendered = format!("{}{}", super::all_text(&lines), stable_text);
    for cell in ["甲", "乙", "丙", "丁"] {
        assert!(
            rendered.contains(cell),
            "表格单元格 {cell:?} 应可见（stable 冻结判定漏检无前导竖线的表格），实际 {rendered:?}"
        );
    }
}

/// Mermaid 围栏进入稳定块后仍能拿到当前可信帧，不能只剩前后正文。
#[test]
#[serial_test::serial]
fn test_mermaid_preview_survives_stable_fast_path() {
    crate::kit::mermaid::reset_for_test();
    let text = "intro\n\n```mermaid\ngraph TD\n开始-->结束\n```\n\nafter";
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: Some(Instant::now()),
            duration_ms: None,
            text: text.to_string(),
            reasoning: None,
            message_id: Some("stable-path-mermaid".to_string()),
            content_hash: 91,
        }
        .into(),
    );
    let grid = GridSpec::grid_for(80);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (first, ..) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let first_rendered = super::all_text(&first);
    assert!(
        first_rendered.contains("Diagram is being generated"),
        "首帧在排版完成前应显示占位，实际 {first_rendered:?}"
    );
    assert!(
        !first_rendered.contains("graph TD") && !first_rendered.contains("开始-->结束"),
        "首帧不得内联围栏源码，实际 {first_rendered:?}"
    );

    crate::kit::mermaid::drain_preview_jobs_now();
    let (second, ..) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let rendered = super::all_text(&second);
    assert!(rendered.contains("intro"), "正文应保留，实际 {rendered:?}");
    assert!(
        rendered.contains("开始") && rendered.contains("结束"),
        "稳定块复用后应显示图，实际 {rendered:?}"
    );
    assert!(
        !rendered.contains("graph TD"),
        "终稿应替换稳定块里的源码，实际 {rendered:?}"
    );
    assert!(
        rendered.contains("after"),
        "尾部正文应保留，实际 {rendered:?}"
    );
    let index_of = |needle: &str| {
        second
            .iter()
            .position(|line| super::line_text(line).contains(needle))
            .unwrap_or_else(|| panic!("应渲染出 {needle:?}，实际 {rendered:?}"))
    };
    assert!(
        index_of("开始") > index_of("intro"),
        "图应位于正文之后，实际 {rendered:?}"
    );
    assert!(
        super::is_blank_separator(&second[index_of("intro") + 1]),
        "正文与图之间应有空行，实际 {rendered:?}"
    );
}

/// 冻结消息走完整解析（tail）时，闭合围栏显示终稿而不是源码。
#[test]
#[serial_test::serial]
fn test_mermaid_terminal_parse_shows_the_final_diagram() {
    crate::kit::mermaid::reset_for_test();
    let text = "```mermaid\ngraph TD\n开始-->结束\n```";
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: text.to_string(),
            reasoning: None,
            message_id: Some("terminal-mermaid".to_string()),
            content_hash: 92,
        }
        .into(),
    );
    let grid = GridSpec::grid_for(80);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, ..) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let rendered = super::all_text(&lines);
    assert!(
        rendered.contains("开始") && rendered.contains("结束"),
        "闭合围栏应显示字符图，实际 {rendered:?}"
    );
    assert!(
        !rendered.contains("graph TD"),
        "闭合终稿不应退回源码，实际 {rendered:?}"
    );
}

/// block 闭合后由 limu 画出网格；未闭合只显示占位，不内联源码。
#[test]
#[serial_test::serial]
fn test_mermaid_block_fence_draws_only_after_closure() {
    const BLOCK: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../peri-tui-components/src/mermaid/testdata/block_nested_anonymous.mmd"
    ));
    crate::kit::mermaid::reset_for_test();
    let text = format!("```mermaid\n{BLOCK}\n```");
    let vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: text.clone(),
            reasoning: None,
            message_id: Some("block-mermaid".to_string()),
            content_hash: 93,
        }
        .into(),
    );
    let grid = GridSpec::grid_for(80);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let _ = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    crate::kit::mermaid::drain_preview_jobs_now();
    let (second, ..) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let rendered = super::all_text(&second);
    for label in ["请求入口", "鉴权服务", "交付出口"] {
        assert!(rendered.contains(label), "{label} 丢失，实际 {rendered:?}");
    }
    assert!(
        !rendered.contains("columns 3"),
        "闭合 block 不应退回源码，实际 {rendered:?}"
    );

    // 未闭合：同一身份只保留占位/源码尾部，不画图。
    crate::kit::mermaid::reset_for_test();
    let open_text = format!("```mermaid\n{BLOCK}\n  G[");
    let open_vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: open_text,
            reasoning: None,
            message_id: Some("block-open".to_string()),
            content_hash: 94,
        }
        .into(),
    );
    let mut open_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (open_lines, ..) = render::vm_to_lines_cached(&open_vm, &grid, &mut open_cache, false);
    let open_rendered = super::all_text(&open_lines);
    assert!(
        !open_rendered.contains("请求入口"),
        "未闭合 block 不画图，实际 {open_rendered:?}"
    );
}

// ── 消息区内联图片（终端像素协议）────────────────────────────────────────

fn write_red_png(path: &std::path::Path) {
    let image = image::RgbaImage::from_pixel(4, 4, image::Rgba([220, 30, 30, 255]));
    image
        .save_with_format(path, image::ImageFormat::Png)
        .expect("inline image render: png fixture must encode");
}

/// 本地 PNG 缓存命中后，assistant 独占图片段输出「真实编码尺寸的行占位 +
/// 内联放置」，不再输出 `[Image: …]` 降级文本或半块字符；行数受 8 行上限约束。
#[test]
fn test_assistant_local_image_renders_pixel_placement() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("assistant local image: tempdir must exist");
    let file = dir.path().join("red.png");
    write_red_png(&file);
    // markdown 链接里反斜杠是转义符（`\.` 会丢反斜杠），Windows 路径统一用正斜杠。
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let source = source.as_str();
    let grid = GridSpec::grid_for(120);
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(
                u16::try_from(grid.content_width()).expect("content width fits u16"),
                crate::kit::inline_image::MAX_ROWS
            ),
            std::time::Duration::from_secs(5)
        ),
        "图片缓存应在渲染前就绪"
    );

    let text = format!("{}\n\n![a]({source})\n\nafter", "x".repeat(100));
    let vm = super::assistant_bubble_with_text(&text, 71);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);

    let rendered = super::all_text(&lines);
    assert!(
        !rendered.contains("[Image: a]"),
        "命中缓存后不应保留降级文本，实际 {rendered:?}"
    );
    assert_eq!(image_lines.len(), 1, "独占图片应产出一处内联放置");
    let info = &image_lines[0];
    let placement = info.inline.as_ref().expect("图片段应携带内联放置");
    assert!(
        placement.rows >= 1 && placement.rows <= crate::kit::inline_image::MAX_ROWS,
        "占位行数受 8 行上限约束，实际 {}",
        placement.rows
    );
    // 等比铺满后在正文宽内水平居中：x = 正文列起点 + (正文宽 - 图片宽)/2。
    let body_cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    let prefix = u16::try_from(grid.cont_prefix_width()).expect("prefix fits u16");
    assert_eq!(
        placement.x_offset,
        prefix + (body_cols - placement.cols) / 2,
        "图片在正文列内居中"
    );
    assert!(
        placement.cols <= body_cols && placement.rows <= crate::kit::inline_image::MAX_ROWS,
        "几何不得越过预算：cols={} rows={}",
        placement.cols,
        placement.rows
    );
    // 占位行只有网格前缀，不含半块/方块字符。
    assert!(
        (info.logical_idx..info.logical_idx + usize::from(placement.rows)).all(|idx| {
            lines
                .get(idx)
                .is_some_and(|line| !line.spans.iter().any(|span| span.content.contains('█')))
        }),
        "像素路径不得再输出半块字符"
    );
}

/// 远程 URL 不请求、不替换：保留 `[Remote image: …]` 降级行。
#[test]
fn test_remote_image_keeps_degraded_line() {
    crate::i18n::init(Some("en"));
    let vm = super::assistant_bubble_with_text("![a](https://example.com/a.png)", 72);
    let lines = render::vm_to_lines(&vm, &GridSpec::grid_for(100));
    let rendered = super::all_text(&lines);
    assert!(
        rendered.contains("[Remote image: a]"),
        "远程图片保持降级文本，实际 {rendered:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.content.contains('█'))),
        "远程图片不得渲染半块行"
    );
}

/// 本地校验/解码失败：缓存进入 Failed，渲染保留原 `[Image: …]` 降级行。
#[test]
fn test_local_image_failure_keeps_degraded_line() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("local image failure: tempdir must exist");
    let file = dir.path().join("bad.png");
    std::fs::write(&file, b"not an image").expect("local image failure: fixture write");
    // markdown 链接里反斜杠是转义符（`\.` 会丢反斜杠），Windows 路径统一用正斜杠。
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let source = source.as_str();
    let grid = GridSpec::grid_for(120);
    // 短回复走 brief 形态：与渲染侧 wrap 宽度对齐，确保命中 Failed 缓存而非未请求。
    let cols = u16::try_from(grid.process_content_width()).expect("content width fits u16");
    assert!(
        !crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS,),
            std::time::Duration::from_secs(5),
        ),
        "坏图不应进入 Ready"
    );

    let vm = super::assistant_bubble_with_text(&format!("![a]({source})"), 73);
    let lines = render::vm_to_lines(&vm, &grid);
    let rendered = super::all_text(&lines);
    assert!(
        rendered.contains("[Image: a]"),
        "失败回落降级文本，实际 {rendered:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.content.contains('█'))),
        "失败时不得渲染半块行"
    );
}

/// 宽图铺满：等比缩到正文宽（受限轴贴边），高度按比例，不越预算。
#[test]
fn test_assistant_wide_image_fills_body_width() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("wide image: tempdir must exist");
    let file = dir.path().join("wide.png");
    let image = image::RgbaImage::from_pixel(1600, 200, image::Rgba([30, 120, 200, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("wide png fixture must encode");
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let grid = GridSpec::grid_for(120);
    let body_cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(&source),
            crate::kit::image_view::Budget::new(body_cols, crate::kit::inline_image::MAX_ROWS,),
            std::time::Duration::from_secs(5),
        ),
        "宽图应编码就绪"
    );
    let vm = super::assistant_bubble_with_text(
        &format!(
            "{}

![a]({source})

after",
            "x".repeat(100)
        ),
        72,
    );
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (_, _, _, image_lines) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let placement = image_lines
        .first()
        .and_then(|info| info.inline.as_ref())
        .expect("宽图应产出内联放置");
    assert_eq!(placement.cols, body_cols, "宽度受限轴必须贴满正文宽");
    assert!(placement.rows <= crate::kit::inline_image::MAX_ROWS);
}

/// 同段多图：一张命中本地缓存时，其余图片仍保留各自的降级行（不丢内容）。
#[test]
fn test_multi_image_segment_keeps_unmatched_fallbacks() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("multi image: tempdir must exist");
    let file = dir.path().join("red.png");
    write_red_png(&file);
    // markdown 链接里反斜杠是转义符（`\.` 会丢反斜杠），Windows 路径统一用正斜杠。
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let source = source.as_str();
    let grid = GridSpec::grid_for(120);
    let text = format!("![a]({source}) ![b](https://example.com/b.png)");
    let vm = super::assistant_bubble_with_text(&text, 74);
    // 短回复走 brief 形态：正文 wrap 宽度是过程区列宽，缓存键必须与之对齐。
    let cols = u16::try_from(grid.process_content_width()).expect("content width fits u16");
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
            std::time::Duration::from_secs(5)
        ),
        "图片缓存应在渲染前就绪"
    );
    assert!(
        crate::kit::image_view::lookup(
            &crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
        )
        .is_some(),
        "缓存查表应命中（诊断为渲染侧问题）"
    );
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let rendered = super::all_text(&lines);

    assert!(
        !rendered.contains("[Image: a]"),
        "命中的本地图不应保留降级文本，实际 {rendered:?}"
    );
    assert!(
        rendered.contains("[Remote image: b]"),
        "未命中的同段图片必须保留降级行，实际 {rendered:?}"
    );
    assert_eq!(image_lines.len(), 1, "同段只有命中的图产生内联放置");
    assert!(image_lines[0].inline.is_some(), "命中的图片应携带协议句柄");
}

/// 短回复（brief）正文在过程带宽度内渲染：图片放置从过程区正文列起画，
/// 预留行数同样等于真实编码行数。
#[test]
fn test_assistant_brief_local_image_uses_process_prefix() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("assistant brief image: tempdir must exist");
    let file = dir.path().join("red.png");
    let image = image::RgbaImage::from_pixel(64, 64, image::Rgba([220, 30, 30, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("assistant brief image: png fixture must encode");
    // markdown 链接里反斜杠是转义符（`\.` 会丢反斜杠），Windows 路径统一用正斜杠。
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let source = source.as_str();
    let grid = GridSpec::grid_for(120);
    let cols = u16::try_from(grid.process_content_width()).expect("process width fits u16");
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
            std::time::Duration::from_secs(5)
        ),
        "图片缓存应在渲染前就绪"
    );

    let vm = super::assistant_bubble_with_text(&format!("![a]({source})"), 75);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let info = image_lines.first().expect("短回复图片应产出内联放置");
    let placement = info.inline.as_ref().expect("inline placement");
    let body_cols = u16::try_from(grid.process_content_width()).expect("width fits u16");
    let prefix = u16::try_from(grid.process_prefix_width()).expect("prefix fits u16");
    assert_eq!(
        placement.x_offset,
        prefix + (body_cols - placement.cols) / 2,
        "短回复图片在过程区正文列内居中"
    );
    assert!(
        lines.len() >= info.logical_idx + usize::from(placement.rows),
        "占位行必须完整落在消息行内"
    );
    assert!(
        (info.logical_idx..info.logical_idx + usize::from(placement.rows)).all(|idx| {
            lines[idx]
                .spans
                .iter()
                .all(|span| span.content.trim().is_empty() || span.content == "│")
        }),
        "占位行只含网格前缀"
    );
    let rendered = super::all_text(&lines);
    assert!(!rendered.contains("[Image: a]"), "实际 {rendered:?}");
}
