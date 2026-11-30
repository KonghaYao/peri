//! md 行宽与间距回归：正文不越界、竖线连续、列表项间距、resize 与流式表格。

use super::*;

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
