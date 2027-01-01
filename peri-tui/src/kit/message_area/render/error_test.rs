use super::GridSpec;
use super::TuiNoteLevel;
use super::TuiRenderUnit;
use unicode_width::UnicodeWidthStr;

use crate::kit::tui_render_unit::{FoldState, TuiSubAgentGroup, TuiSystemNote, TuiToolCard};

fn note(text: &str, level: TuiNoteLevel) -> TuiRenderUnit {
    TuiRenderUnit::TuiSystemNote(TuiSystemNote {
        text: text.into(),
        level,
        content_hash: 17,
        standalone: false,
    })
}

fn tool(text: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiToolCard(TuiToolCard {
        images: Vec::new(),
        images_omitted: 0,
        tool_id: "error-call".into(),
        tool_name: "Bash".into(),
        input_summary: "command".into(),
        output_summary: text.into(),
        is_error: true,
        fold: FoldState::Expanded,
        is_running: false,
        running_duration_ms: None,
        completed_duration_ms: None,
        diff: None,
        presentation: Default::default(),
        user_modified: false,
        content_hash: 23,
        tool_calls_count: 0,
    })
}

fn group(children: Vec<TuiRenderUnit>, reason: Option<&str>) -> TuiRenderUnit {
    TuiRenderUnit::TuiSubAgentGroup(TuiSubAgentGroup {
        instance_id: "occurrence".into(),
        agent_id: "child".into(),
        agent_name: "Child".into(),
        view_models: children.into(),
        collapsed: false,
        preview_omitted: false,
        is_running: false,
        is_background: false,
        is_error: true,
        error_reason: reason.map(str::to_owned),
        fold: FoldState::Expanded,
        user_modified: false,
        content_hash: 19,
    })
}

#[test]
fn error_preview_wraps_instead_of_truncating_first_line() {
    assert_eq!(
        super::preview_lines("abcdefghijkl", 4, 3),
        ["abcd", "efgh", "ijkl"]
    );
}

#[test]
fn error_preview_limits_rows_with_an_ellipsis() {
    let lines = super::preview_lines(&"long error ".repeat(10_000), 10, 3);
    assert_eq!(lines.len(), 3);
    assert!(lines.last().expect("error preview limits rows with an ellipsis: the fixture collection must contain the expected entry").ends_with('…'));
    assert!(lines.iter().all(|line| line.width() <= 10));
}

#[test]
fn error_preview_last_row_uses_the_full_budget() {
    // 省略号由预览层追加，最后一行的正文应占满 width - 1 列。
    assert_eq!(
        super::preview_lines("abcdefghijkl", 10, 1),
        ["abcdefghi…"],
        "最后一行的正文不能被省略号再挤掉一列"
    );
}

#[test]
fn error_preview_preserves_graphemes_and_explicit_newlines() {
    assert_eq!(
        super::preview_lines("界界\n👩‍💻e\u{301}", 4, 3),
        ["界界", "👩‍💻e\u{301}"]
    );
    assert_eq!(
        super::preview_lines("one\r\ntwo\r\nthree\r\n", 8, 3),
        ["one", "two", "three"]
    );
    assert_eq!(
        super::preview_lines("one\ntwo\nthree\nfour", 8, 3),
        ["one", "two", "three…"]
    );
    assert!(
        super::preview_lines("界界", 1, 3)
            .iter()
            .all(|line| line.width() <= 1)
    );
}

#[test]
fn error_preview_handles_zero_width_and_empty_text() {
    assert!(super::preview_lines("error", 0, 3).is_empty());
    assert!(super::preview_lines("error", 10, 0).is_empty());
    assert_eq!(super::preview_lines("", 10, 3), [""]);
}

#[test]
fn system_error_icon_is_a_copy_target_even_on_narrow_terminals() {
    let text = "HTTP 400: ".to_owned() + &"long 中文 response ".repeat(100);
    let vm = note(&text, TuiNoteLevel::Error);
    for width in [12, 30, 80, 120] {
        let grid = GridSpec::grid_for(width);
        let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
        let (lines, button, _, _) =
            crate::kit::message_area::render::vm_to_lines_cached(&vm, &grid, &mut cache, true);
        assert_eq!(lines.len(), 3);
        assert!(
            lines
                .iter()
                .all(|line| line.width() <= grid.first_prefix_width() + grid.content_width())
        );
        let button = button.expect("system error icon is a copy target even on narrow terminals: the unwrap fixture operation uses valid inputs");
        assert_eq!(button.logical_idx, 0);
        // 命中列 = 渲染行里错误符号的实际列：≥60 列符号排在过程区左缘标记列
        // （col3 = `process_marker_col`），<60 列前缀回退基准形态、符号占 accent 列
        // （§9）——按钮恒与符号同列。
        let symbol_span = lines[0]
            .spans
            .iter()
            .position(|span| {
                span.content.as_ref()
                    == super::super::helpers::sym(
                        &crate::kit::entry_render_cache::RenderEnv::current(),
                    )
                    .error
            })
            .expect("首行应含错误符号（error 永不隐藏）");
        let symbol_col: u16 = lines[0].spans[..symbol_span]
            .iter()
            .map(|span| span.content.width() as u16)
            .sum();
        assert_eq!(
            symbol_col,
            grid.process_marker_col(),
            "width={width}: 符号列随过程区标记列（§3/§9）"
        );
        assert_eq!(
            (button.x_start, button.x_end),
            (symbol_col, symbol_col + 1),
            "width={width}: 命中列与渲染符号列一致"
        );
        assert_eq!(
            super::copy_text_at(&vm, button.logical_idx).as_deref(),
            Some(text.as_str())
        );
    }
}

#[test]
fn warning_and_info_notes_are_not_copy_targets() {
    for level in [TuiNoteLevel::Warning, TuiNoteLevel::Info] {
        let vm = note("not an error", level);
        assert!(super::copy_text_at(&vm, 0).is_none());
        let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
        assert!(
            crate::kit::message_area::render::vm_to_lines_cached(
                &vm,
                &GridSpec::grid_for(80),
                &mut cache,
                true
            )
            .1
            .is_none()
        );
    }
}

#[test]
fn tool_error_preview_is_three_rows_and_copy_is_not_clipped() {
    let text = "first line\n".to_owned() + &"detailed error ".repeat(50);
    let vm = tool(&text);
    let grid = GridSpec::grid_for(80);
    let lines = crate::kit::message_area::render::vm_to_lines(&vm, &grid);
    assert_eq!(lines.len(), 3);
    assert_eq!(super::copy_text_at(&vm, 0).as_deref(), Some(text.as_str()));
}

#[test]
fn subagent_error_icons_copy_their_own_complete_error() {
    let first = "older child error ".repeat(40);
    let second = "newer child error ".repeat(40);
    let parent = "parent failure\n".to_owned() + &"cause ".repeat(40);
    let vm = group(vec![tool(&first), tool(&second)], Some(&parent));
    let grid = GridSpec::grid_for(80);
    let buttons = super::subagent_error_buttons(&vm, &grid);
    assert_eq!(buttons.len(), 3);
    assert_eq!(
        super::copy_text_at(&vm, buttons[0].logical_idx).as_deref(),
        Some(second.as_str())
    );
    assert_eq!(
        super::copy_text_at(&vm, buttons[1].logical_idx).as_deref(),
        Some(first.as_str())
    );
    assert_eq!(
        super::copy_text_at(&vm, buttons[2].logical_idx).as_deref(),
        Some(parent.as_str())
    );
    assert_eq!(
        crate::kit::message_area::render::vm_to_lines(&vm, &grid).len(),
        5
    );
}

#[test]
fn subagent_fallback_keeps_the_entire_error_for_copy() {
    let text = "first error line\nsecond error line\nthird error line\nfourth";
    let vm = group(vec![tool(text)], None);
    let buttons = super::subagent_error_buttons(&vm, &GridSpec::grid_for(80));
    assert_eq!(buttons.len(), 2);
    assert_eq!(
        super::copy_text_at(&vm, buttons[1].logical_idx).as_deref(),
        Some(text)
    );
}

#[test]
fn successful_subagent_keeps_child_error_local_and_ignores_stale_parent_reason() {
    let mut vm = group(vec![tool("child error")], Some("stale parent reason"));
    if let TuiRenderUnit::TuiSubAgentGroup(data) = &mut vm {
        data.is_error = false;
    }
    let grid = GridSpec::grid_for(80);
    let buttons = super::subagent_error_buttons(&vm, &grid);
    assert_eq!(buttons.len(), 1);
    assert_eq!(
        crate::kit::message_area::render::vm_to_lines(&vm, &grid).len(),
        1
    );
    assert_eq!(super::copy_text_at(&vm, 0).as_deref(), Some("child error"));
    assert!(super::copy_text_at(&vm, 1).is_none());
}
