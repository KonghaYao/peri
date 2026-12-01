//! Mermaid 围栏在消息区的行布局：流式稳定快路径、闭合终稿与 block 的闭合门控。

use super::*;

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
///
/// 未闭合分支使用「围栏未收尾 + 图表语法完整」，这样断言失败只可能来自闭合
/// 门控被绕过，而不会与 limu 的语法失败混淆。
#[test]
#[serial_test::serial]
fn test_mermaid_block_fence_draws_only_after_closure() {
    const BLOCK: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../peri-tui-components/src/mermaid/testdata/block_nested_anonymous.mmd"
    ));
    crate::kit::mermaid::reset_for_test();
    // 生产默认已走 limu；显式选择让用例不依赖「reset 恰好等于 limu」。
    crate::kit::mermaid::select_limu_policy_for_test();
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
    // 正文必须是**完整合法语法**，只有围栏缺收尾：若闭合门控失效，limu 会直接
    // 画出「请求入口」，断言才会失败；带半截语法（如 `G[`）会先报 Syntax 错误、
    // 聊天面只剩占位，无法区分「门控失效」与「解析失败」。
    // 仍选 limu 策略，才能证明是闭合门控而不是默认 mermaid-text 挡住了绘制。
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let open_text = format!("```mermaid\n{BLOCK}\n");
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
    // 先渲染并排空任务：无论走历史同步重建还是后台预览，闭合门控一旦失效，
    // limu 都已有机会产出帧；只在排空后断言，避免首帧占位掩盖真实结果。
    let _ = render::vm_to_lines_cached(&open_vm, &grid, &mut open_cache, false);
    crate::kit::mermaid::drain_preview_jobs_now();
    let (open_lines, ..) = render::vm_to_lines_cached(&open_vm, &grid, &mut open_cache, false);
    let open_rendered = super::all_text(&open_lines);
    assert!(
        !open_rendered.contains("请求入口"),
        "未闭合 block 不画图，实际 {open_rendered:?}"
    );

    // 回退策略：block 与 main 一致，只展示源码占位，不出现 limu 专属能力错误。
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_mermaid_text_policy_for_test();
    let closed_text = format!("```mermaid\n{BLOCK}\n```");
    let closed_vm = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: closed_text,
            reasoning: None,
            message_id: Some("block-default".to_string()),
            content_hash: 95,
        }
        .into(),
    );
    let mut default_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let _ = render::vm_to_lines_cached(&closed_vm, &grid, &mut default_cache, false);
    crate::kit::mermaid::drain_preview_jobs_now();
    let (default_lines, ..) =
        render::vm_to_lines_cached(&closed_vm, &grid, &mut default_cache, false);
    let default_rendered = super::all_text(&default_lines);
    assert!(
        !default_rendered.contains("请求入口"),
        "回退 mermaid-text 后 block 不绘制，实际 {default_rendered:?}"
    );
    assert!(
        !default_rendered.contains("limu") && !default_rendered.contains("后端"),
        "回退策略不能出现 limu 专属错误提示，实际 {default_rendered:?}"
    );
}
