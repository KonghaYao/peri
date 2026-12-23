use super::TuiAssistantBubble;
use super::TuiDivider;
use super::TuiRenderUnit;
use super::TuiTodoSummary;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::message_area::render;
use peri_theme::atoms::THEME_ATOM;
use ratatui_kit::ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

// ── SubAgent 单行（§6.7）───────────────────────────────────────────────

/// §6.7 running 子 agent：显示最近 ≤3 个子工具调用行（最新在前）。
/// 工具行为嵌套从属弱化形态（设计文档 §3）：过程区续行前缀、无 bold label、
/// dim 符号——与主时间轴 tool activity row（bold primary + 状态色）差异化；
/// 组内缩进已合并为总 `indent`（§5），与组头同列。
#[test]
fn test_subagent_running_shows_recent_tool_lines() {
    let grid = GridSpec::grid_for(80);
    let children = im::Vector::from(vec![
        TuiRenderUnit::TuiToolCard(super::tool_card("Read", "file-a.rs", false, false)),
        TuiRenderUnit::TuiToolCard(super::tool_card("Glob", "src/**/*.rs", false, false)),
        TuiRenderUnit::TuiToolCard(super::tool_card("Bash", "cargo test", false, false)),
        // 最新子工具仍在运行
        TuiRenderUnit::TuiToolCard(super::tool_card("Read", "file-d.rs", false, true)),
    ]);
    let running = super::subagent_group(children, true, false, None);
    let lines = render::vm_to_lines(&running, &grid);

    // 最多 3 行（SUBAGENT_TOOL_LINES），反向取最近工具，最新在前
    assert_eq!(
        lines.len(),
        3,
        "最多显示最近 3 个工具行，实际 {}",
        lines.len()
    );
    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    assert!(
        texts[0].contains("file-d.rs") && texts[0].contains("Read"),
        "最新工具在最前，实际 {texts:?}"
    );
    assert!(
        texts[1].contains("cargo test") && texts[1].contains("Shell"),
        "次新工具（Bash → Shell），实际 {texts:?}"
    );
    assert!(texts[2].contains("Glob"), "第三新工具，实际 {texts:?}");
    assert!(
        !texts[0].contains("file-a.rs"),
        "超过 3 个的旧工具不显示，实际 {texts:?}"
    );

    // running 工具行用动画符号（braille 帧 / ASCII *）
    assert!(
        super::is_running_frame(&super::header_of(&lines)),
        "running 工具行用动画符号，实际 {:?}",
        texts[0]
    );

    // 首列结构：`[outer 空][indent 留空][│][gap]`（过程区续行前缀，§4）——工具行
    // 永远不是独立 entry 首行（不再用 first_prefix）；组头与组内工具行同列
    // （§5 组内缩进合并为总 `indent`），正文起点 = 过程区前缀宽（col6）
    let sem = THEME_ATOM.state().read().semantic;
    let s = &lines[0].spans;
    assert_eq!(s[0].content, " ", "outer 空列");
    assert_eq!(
        s[1].content, "  ",
        "indent 格留空（col1 竖线位让给转场台阶）"
    );
    assert_eq!(s[2].content, "\u{2502}", "续行标记竖线");
    assert_eq!(s[3].content, "  ", "gap 分隔");
    assert_eq!(
        s[..4].iter().map(|sp| sp.content.width()).sum::<usize>(),
        grid.process_prefix_width(),
        "工具行正文起点 = 过程区前缀宽"
    );
    // 符号 span（符号 + 分隔空格）dim 色（P2 低显著，对照主时间线 status.running）
    assert_eq!(
        s[4].style.fg,
        Some(sem.text.dim),
        "running 符号 fg = text.dim，实际 {:?}",
        s[4].style
    );
    // Verb span 无 BOLD（P2 权重弱化——bold 是主时间线工具的专属锚点）
    let verb = lines[0]
        .spans
        .iter()
        .find(|sp| sp.content == "Read")
        .expect("Verb span");
    assert!(
        !verb.style.add_modifier.contains(Modifier::BOLD),
        "label 无 bold，实际 {:?}",
        verb.style
    );

    // completed 工具行 duration 右对齐在行尾
    assert!(
        texts[1].trim_end().ends_with("0.4s"),
        "completed 工具行 duration 在行尾，实际 {:?}",
        texts[1]
    );
}

/// 纯文本子 Agent 没有工具行时仍须保留可聚焦的详情入口。
#[test]
fn test_subagent_without_tools_keeps_detail_entry_across_statuses() {
    let grid = GridSpec::grid_for(80);
    for (running, error) in [(true, false), (false, false), (false, true)] {
        let group = super::subagent_group(im::Vector::new(), running, error, None);
        let lines = render::vm_to_lines(&group, &grid);
        assert_eq!(
            lines.len(),
            1,
            "无工具也须保留一行入口，实际 {:?}",
            super::all_text(&lines)
        );
        assert!(super::header_of(&lines).contains("Agent explorer"));
        let status_visible = if running {
            super::is_running_frame(&super::header_of(&lines))
        } else {
            super::header_of(&lines).contains(if error { '\u{d7}' } else { '\u{2713}' })
        };
        assert!(
            status_visible,
            "状态符号须可见，实际 {:?}",
            super::header_of(&lines)
        );
        assert!(
            lines[0]
                .spans
                .iter()
                .any(|span| span.content.contains("Agent explorer")
                    && span.style.add_modifier.contains(Modifier::BOLD))
        );
    }
}

/// Narrow 断点：符号位省略（设计文档 §6 断点表）——`[outer][│][gap=1]` 后直接是
/// Verb（<60 列不缩进，§9 前缀回退基准形态），无 braille/✓/× 字符；错误信号由
/// 错误词与原因行兜底。
#[test]
fn test_subagent_tool_line_narrow_omits_symbol() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(30); // Narrow: indent=0 gap=1
    let running = super::subagent_group(
        im::Vector::from(vec![TuiRenderUnit::TuiToolCard(super::tool_card(
            "Read",
            "src/main.rs",
            false,
            true,
        ))]),
        true,
        false,
        None,
    );
    let lines = render::vm_to_lines(&running, &grid);
    assert_eq!(lines.len(), 1, "1 个工具行，实际 {}", lines.len());
    let s = &lines[0].spans;
    assert_eq!(s[0].content, " ", "outer 空列");
    assert_eq!(s[1].content, "\u{2502}", "续行竖线");
    assert_eq!(s[2].content, " ", "Narrow gap=1（无缩进）");
    assert_eq!(s[3].content, "Read", "符号位省略后直接是 Verb");
    let text = super::line_text(&lines[0]);
    assert!(
        !super::is_running_frame(&text) && !text.contains('✓') && !text.contains('×'),
        "Narrow 无符号位，实际 {text:?}"
    );
    assert!(
        text.contains("Read") && text.contains("src/main.rs"),
        "Verb + summary 保留，实际 {text:?}"
    );
    // 无 duration（§11 Compact/Narrow 隐藏非关键 duration——place_meta 既有行为）
    assert!(
        !text.trim_end().chars().any(|c| c.is_ascii_digit()),
        "Narrow 无 duration，实际 {text:?}"
    );
}

/// §6.7 running 子 agent 已有失败工具：工具行 + 原因行。
/// error 工具行符号升级 status.error + ` — Failed` 错误词（P3 错误不弱化）；
/// 原因行缩进与工具行同列对齐（设计文档 §5）。
#[test]
fn test_subagent_running_with_failed_tool_shows_reason() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(80);
    let sem = THEME_ATOM.state().read().semantic;
    let children = im::Vector::from(vec![
        TuiRenderUnit::TuiToolCard(super::tool_card("Grep", "src", true, false)),
        TuiRenderUnit::TuiToolCard(super::tool_card("Read", "a.rs", false, true)),
    ]);
    let running = super::subagent_group(children, true, false, None);
    let lines = render::vm_to_lines(&running, &grid);
    // 行序：最近工具行（Read running）→ error 工具行（Grep）→ 原因行
    assert_eq!(lines.len(), 3, "工具行 ×2 + 原因行，实际 {}", lines.len());
    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    assert!(
        texts[2].contains("Error: something went wrong"),
        "失败原因行可见，实际 {texts:?}"
    );

    // error 工具行：× 符号 + ` — Failed` 错误词
    let err_text = super::line_text(&lines[1]);
    assert!(
        err_text.contains('\u{d7}'),
        "失败工具行用 × 符号，实际 {err_text:?}"
    );
    assert!(
        err_text.contains(" \u{2014} Failed"),
        "error 行含 ` — Failed` 错误词，实际 {err_text:?}"
    );
    // error 符号 span fg = status.error（P3 升级，对照 running/success 的 text.dim）
    let sym_span = lines[1]
        .spans
        .iter()
        .find(|sp| sp.content.contains('\u{d7}'))
        .expect("error 符号 span");
    assert_eq!(
        sym_span.style.fg,
        Some(sem.status.error),
        "error 符号 fg = status.error，实际 {:?}",
        sym_span.style
    );
    // 错误词 span：bold + error 色（§6.4 主时间线同款）
    let failed_span = lines[1]
        .spans
        .iter()
        .find(|sp| sp.content.contains("Failed"))
        .expect("错误词 span");
    assert_eq!(
        failed_span.style.fg,
        Some(sem.status.error),
        "错误词 fg = status.error，实际 {:?}",
        failed_span.style
    );
    assert!(
        failed_span.style.add_modifier.contains(Modifier::BOLD),
        "错误词 bold，实际 {:?}",
        failed_span.style
    );
    // 原因行与工具行同列对齐（`[outer 空][indent 留空][│][gap]` 前缀）
    assert!(
        texts[2].starts_with("   \u{2502}  "),
        "原因行缩进与工具行对齐，实际 {:?}",
        texts[2]
    );
}

/// subagent block 终态只由 canonical `is_error` 决定：
/// - completed parent + 失败 child tool → ✓ 单行摘要，无 parent 原因行
///   （bug 回归：child tool error 不再提升 block error；child 卡自身 error
///   展示不变，nested detail 可见）；
/// - genuine parent error（is_error=true）→ × + 原因行，canonical reason
///   （error_reason）优先，空时回退 child last_error 兜底；
/// - completed 无失败 → ✓ + 结果摘要（历史断言保留）。
#[test]
fn test_subagent_failed_reason_line_and_completed() {
    let grid = GridSpec::grid_for(80);

    // completed parent（is_error=false）+ 失败 child tool → 工具行（×），
    // 无原因行（completed 成功组不显示 nested error 原因，§6.7 语义）
    let completed_with_failed_child = super::subagent_group(
        im::Vector::from(vec![TuiRenderUnit::TuiToolCard(super::tool_card(
            "Grep", "src", true, false,
        ))]),
        false,
        false,
        None,
    );
    let lines = render::vm_to_lines(&completed_with_failed_child, &grid);
    assert_eq!(
        lines.len(),
        1,
        "completed + 1 工具 → 1 个工具行，实际 {:?}",
        super::all_text(&lines)
    );
    assert!(
        super::header_of(&lines).contains('\u{d7}'),
        "child tool error 符号 ×，实际 {:?}",
        super::header_of(&lines)
    );

    // genuine parent error + canonical reason → × + 原因行（canonical 优先，
    // 不显示 child tool 的 last_error）
    let failed = super::subagent_group(
        im::Vector::from(vec![TuiRenderUnit::TuiToolCard(super::tool_card(
            "Grep", "src", true, false,
        ))]),
        false,
        true,
        Some("loop failed: llm error"),
    );
    let lines = render::vm_to_lines(&failed, &grid);
    let text = super::all_text(&lines);
    assert!(super::header_of(&lines).contains('\u{d7}'), "failed 符号 ×");
    assert!(
        text.contains("loop failed: llm error"),
        "canonical 原因行可见，实际 {text:?}"
    );
    // 原因行（第 2 行）必须是 canonical reason，而非 child tool 的 last_error
    assert!(
        text.lines()
            .nth(1)
            .unwrap_or("")
            .contains("loop failed: llm error"),
        "原因行优先 canonical reason，实际 {text:?}"
    );
    // 原因行（非 running 分支同样走 process_cont_prefix，与工具行同列）
    assert!(
        text.lines()
            .nth(1)
            .unwrap_or("")
            .starts_with("   \u{2502}  "),
        "failed 原因行缩进对齐，实际 {text:?}"
    );

    // genuine parent error 但 canonical reason 为空（error_reason=None）：
    // 回退子工具 last_error 兜底（非空、可读，不渲染空行）
    let fallback = super::subagent_group(
        im::Vector::from(vec![TuiRenderUnit::TuiToolCard(super::tool_card(
            "Grep", "src", true, false,
        ))]),
        false,
        true,
        None,
    );
    let lines = render::vm_to_lines(&fallback, &grid);
    let text = super::all_text(&lines);
    assert!(super::header_of(&lines).contains('\u{d7}'), "failed 符号 ×");
    assert!(
        text.contains("Error: something went wrong"),
        "空 canonical reason 回退 child last_error，实际 {text:?}"
    );

    // genuine parent error 且无工具、无原因 → 保留带错误状态的入口
    let no_tool_error = super::subagent_group(im::Vector::new(), false, true, None);
    let lines = render::vm_to_lines(&no_tool_error, &grid);
    assert_eq!(lines.len(), 1);
    assert!(super::header_of(&lines).contains("Agent explorer"));
    assert!(super::header_of(&lines).contains('\u{d7}'));

    // completed parent 无失败 → 只渲染工具行（无组头/结果摘要）
    let completed = super::subagent_group(
        im::Vector::from(vec![
            TuiRenderUnit::TuiToolCard(super::tool_card("Read", "a.rs", false, false)),
            TuiRenderUnit::TuiAssistantBubble(
                TuiAssistantBubble {
                    // [Slice 1] 正文时长（§6.2 `12.4s`）：测试构造默认无起点/冻结值。
                    started_at: None,
                    duration_ms: None,
                    text: "Found 8 UI patterns".into(),
                    reasoning: None,
                    message_id: None,
                    content_hash: 7,
                }
                .into(),
            ),
        ]),
        false,
        false,
        None,
    );
    let lines = render::vm_to_lines(&completed, &grid);
    assert_eq!(
        lines.len(),
        1,
        "completed + 1 工具 → 1 个工具行，实际 {}",
        lines.len()
    );
    let text = super::all_text(&lines);
    assert!(
        text.contains("Read") && text.contains("a.rs"),
        "工具行可见，实际 {text:?}"
    );
    assert!(
        !text.contains("Found 8 UI patterns"),
        "不渲染结果摘要（组头已取消），实际 {text:?}"
    );
}

/// 后台异步 running 子 Agent：组头使用静态 ◐（ASCII *），不播放 braille
/// 动画；running 语义色保持不变。前台 running 仍保留 loading 动画；error 优先。
#[test]
fn test_background_subagent_entry_uses_static_running_marker() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(80);
    let sem = THEME_ATOM.state().read().semantic;
    let background = super::background_subagent_group(im::Vector::new(), true, false, None);
    let lines = render::vm_to_lines(&background, &grid);
    let text = super::header_of(&lines);
    assert!(
        text.contains('\u{25d0}'),
        "后台 running 组头使用静态 ◐，实际 {text:?}"
    );
    assert!(
        !text
            .chars()
            .any(|c| crate::components::spinner::animation::BRAILLE_LOADING_FRAMES.contains(&c)),
        "后台 running 组头不得出现 braille 动画帧，实际 {text:?}"
    );
    let symbol_span = lines[0]
        .spans
        .iter()
        .find(|sp| sp.content.contains('\u{25d0}'))
        .expect("后台组头符号 span");
    assert_eq!(
        symbol_span.style.fg,
        Some(sem.status.running),
        "后台 running 使用 running 语义色，实际 {:?}",
        symbol_span.style
    );

    // 前台 running 仍走 loading 动画。
    let foreground = super::subagent_group(im::Vector::new(), true, false, None);
    let foreground_text = super::header_of(&render::vm_to_lines(&foreground, &grid));
    assert!(
        super::is_running_frame(&foreground_text),
        "前台 running 组头保持动画符号，实际 {foreground_text:?}"
    );

    // error 符号优先于后台 running。
    let background_error =
        super::background_subagent_group(im::Vector::new(), true, true, Some("boom"));
    let error_text = super::header_of(&render::vm_to_lines(&background_error, &grid));
    assert!(
        error_text.contains('\u{d7}') && !error_text.contains('\u{25d0}'),
        "error 符号优先于后台 running，实际 {error_text:?}"
    );
}

/// 后台子工具行同样使用静态 running 符号（无 braille 帧）；前台工具行仍动画。
#[test]
fn test_background_subagent_tool_line_uses_static_running_marker() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(80);
    let sem = THEME_ATOM.state().read().semantic;
    let children = im::Vector::from(vec![TuiRenderUnit::TuiToolCard(super::tool_card(
        "Read", "file.rs", false, true,
    ))]);

    let background = super::background_subagent_group(children.clone(), true, false, None);
    let lines = render::vm_to_lines(&background, &grid);
    assert_eq!(lines.len(), 1, "1 个后台工具行，实际 {}", lines.len());
    let text = super::line_text(&lines[0]);
    assert!(
        text.contains('\u{25d0}'),
        "后台工具行使用静态 ◐，实际 {text:?}"
    );
    assert!(
        !text
            .chars()
            .any(|c| crate::components::spinner::animation::BRAILLE_LOADING_FRAMES.contains(&c)),
        "后台工具行不得出现 braille 动画帧，实际 {text:?}"
    );
    let symbol_span = lines[0]
        .spans
        .iter()
        .find(|sp| sp.content.contains('\u{25d0}'))
        .expect("后台工具行符号 span");
    assert_eq!(
        symbol_span.style.fg,
        Some(sem.text.dim),
        "后台工具行 running 符号保持低显著 dim 色，实际 {:?}",
        symbol_span.style
    );

    let foreground = super::subagent_group(children, true, false, None);
    let foreground_lines = render::vm_to_lines(&foreground, &grid);
    assert!(
        super::is_running_frame(&super::line_text(&foreground_lines[0])),
        "前台工具行保持动画符号，实际 {:?}",
        super::line_text(&foreground_lines[0])
    );
}

/// 符号裁决单点：error 优先；后台 running 使用静态符号（Unicode ◐ / ASCII *）；
/// 前台 running 保持 braille 动画；running 语义色不变。
#[test]
fn test_status_symbol_and_color_background_static_and_error_priority() {
    let mut env = crate::kit::entry_render_cache::RenderEnv::capture(
        std::sync::Arc::new(peri_theme::builtin::dark_theme()),
        0,
    );
    let running_color = env.theme.semantic.status.running;
    env.caps.unicode = true;
    env.frame = 5;

    let (background, color) =
        crate::kit::message_area::render::status_symbol_and_color(&env, true, false, true);
    assert_eq!(background, "\u{25d0}");
    assert_eq!(color, running_color);

    let (foreground, color) =
        crate::kit::message_area::render::status_symbol_and_color(&env, true, false, false);
    assert!(
        foreground
            .chars()
            .any(|c| crate::components::spinner::animation::BRAILLE_LOADING_FRAMES.contains(&c)),
        "前台 running 使用 braille 动画，实际 {foreground:?}"
    );
    assert_eq!(color, running_color);

    let (error, error_color) =
        crate::kit::message_area::render::status_symbol_and_color(&env, true, true, true);
    assert_eq!(error, "\u{d7}", "error 符号优先于后台 running");
    assert_eq!(error_color, env.theme.semantic.status.error);

    env.caps.unicode = false;
    let (background, _) =
        crate::kit::message_area::render::status_symbol_and_color(&env, true, false, true);
    assert_eq!(background, "*", "ASCII 后台 running 使用静态 *");
    let (error, _) =
        crate::kit::message_area::render::status_symbol_and_color(&env, true, true, true);
    assert_eq!(error, "x", "ASCII error 符号仍优先");
}

// ── divider / todo（§6.6/§6.9）──────────────────────────────────────────

/// Divider 接续左侧竖线，下一行直接是用户正文。
#[test]
fn test_divider_lines() {
    let grid = GridSpec::grid_for(80);
    let sem = THEME_ATOM.state().read().semantic;
    let plain = render::vm_to_lines(
        &TuiRenderUnit::TuiDivider(TuiDivider {
            label: None,
            content_hash: 0,
        }),
        &grid,
    );
    let text = super::line_text(&plain[0]);
    assert!(
        text.starts_with(" \u{251c}\u{2500}\u{2500}"),
        "实际 {text:?}"
    );
    assert_eq!(
        text.chars().position(|c| c == '\u{251c}'),
        Some(usize::from(grid.outer)),
        "Chat 分隔线仍在文本区基准列"
    );
    assert!(text.chars().skip(2).all(|c| c == '\u{2500}'));
    assert_eq!(plain[0].spans[1].style.fg, Some(sem.text.secondary));
    assert_eq!(
        plain[0].width(),
        grid.first_prefix_width() + grid.content_width(),
        "分隔线铺满文本区正文列"
    );
    assert_eq!(plain.len(), 1);

    let indented = render::vm_to_lines_with_options(
        &TuiRenderUnit::TuiDivider(TuiDivider {
            label: None,
            content_hash: 0,
        }),
        &grid,
        &mut crate::kit::markdown::MarkdownRenderCache::default(),
        None,
        crate::kit::entry_render_cache::EntryRenderOptions::isolated(
            crate::kit::message_area::grid::ZoneTransition::DividerProcessTrack,
            false,
        ),
    )
    .0;
    let text = super::line_text(&indented[0]);
    assert_eq!(
        text.chars().position(|c| c == '\u{251c}'),
        Some(usize::from(grid.process_marker_col())),
        "过程区分隔线接在缩进后的回复竖线列：{text:?}"
    );
    assert_eq!(
        indented[0].width(),
        plain[0].width(),
        "缩进只移动连接符，右缘宽度不变"
    );
    assert_eq!(indented[0].spans[1].style.fg, Some(sem.text.secondary));
    assert_eq!(indented.len(), 1);
    let labeled = render::vm_to_lines_with_options(
        &TuiRenderUnit::TuiDivider(TuiDivider {
            label: Some("Round 3".into()),
            content_hash: 1,
        }),
        &grid,
        &mut crate::kit::markdown::MarkdownRenderCache::default(),
        None,
        crate::kit::entry_render_cache::EntryRenderOptions::isolated(
            crate::kit::message_area::grid::ZoneTransition::DividerProcessTrack,
            false,
        ),
    )
    .0;
    assert!(
        super::line_text(&labeled[0]).contains("Round 3"),
        "过程区缩进后 label 仍可见"
    );

    let labeled = render::vm_to_lines(
        &TuiRenderUnit::TuiDivider(TuiDivider {
            label: Some("Round 3".into()),
            content_hash: 1,
        }),
        &grid,
    );
    let text = super::line_text(&labeled[0]);
    assert!(text.contains("Round 3"), "label 可见");

    let compact = GridSpec::grid_for(50);
    let rule = render::vm_to_lines(
        &TuiRenderUnit::TuiDivider(TuiDivider {
            label: None,
            content_hash: 0,
        }),
        &compact,
    );
    let prompt = render::vm_to_lines(
        &TuiRenderUnit::TuiUserBubble(crate::kit::tui_render_unit::TuiUserBubble::new(
            "next prompt".into(),
        )),
        &compact,
    );
    assert_eq!(rule.len(), 1, "窄屏横线只占一行");
    assert!(super::line_text(&prompt[0]).contains("next prompt"));
    assert_eq!(rule[0].spans[1].style.fg, prompt[0].spans[1].style.fg);

    for width in 0..=8u16 {
        let grid = GridSpec::grid_for(width + 1);
        let lines = render::vm_to_lines(
            &TuiRenderUnit::TuiDivider(TuiDivider {
                label: None,
                content_hash: 0,
            }),
            &grid,
        );
        assert_eq!(lines.len(), 1, "width={width} 只占一行");
        let text = super::line_text(&lines[0]);
        assert!(
            !text.contains('\u{2026}'),
            "width={width} 无标签横线不折叠成省略号：{text:?}"
        );
        assert!(
            lines[0].width() <= usize::from(width),
            "width={width} 不溢出：{text:?}"
        );
        assert!(
            text.chars()
                .all(|c| matches!(c, ' ' | '\u{251c}' | '\u{2500}')),
            "width={width} 只含连接符/横线/前导空格：{text:?}"
        );
        if width >= 1 {
            let expected_col =
                usize::from(grid.outer).min(usize::from(grid.line_width()).saturating_sub(1));
            assert_eq!(
                text.chars().position(|c| c == '\u{251c}'),
                Some(expected_col),
                "width={width} 保留连接符：{text:?}"
            );
        }
    }
}

/// TuiTodoSummary：`◼ {3/7 tasks · Running tests}`。
#[test]
fn test_todo_summary_line() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(80);
    let vm = TuiRenderUnit::TuiTodoSummary(TuiTodoSummary::new("3/7 tasks · Running tests".into()));
    let lines = render::vm_to_lines(&vm, &grid);
    let text = super::line_text(&lines[0]);
    assert!(text.contains("\u{25fc}"), "todo 符号 ◼");
    assert!(text.contains("3/7 tasks · Running tests"));
}
