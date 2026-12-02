use std::sync::Arc;
use std::time::Instant;

use ratatui_kit::prelude::Palette;
use ratatui_kit::ratatui::style::Color;
use ratatui_kit::ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use crate::kit::markdown::{MarkdownSegment, MermaidSegment, parse_markdown};
use crate::kit::mermaid::PreviewScope;
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit};

use super::display_lines;
use super::vm_might_have_mermaid;

fn segment(markdown: &str) -> MermaidSegment {
    parse_markdown(markdown, 60, Palette::default(), Color::Reset)
        .into_iter()
        .find_map(|segment| match segment {
            MarkdownSegment::Mermaid(segment) => Some(segment),
            _ => None,
        })
        .expect("fixture contains a Mermaid fence")
}

fn line_text(line: &Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn text(lines: &[Line<'static>]) -> String {
    lines.iter().map(line_text).collect::<Vec<_>>().join("\n")
}

fn viewer_source(segment: &MermaidSegment, scope: &PreviewScope) -> String {
    let key = scope.key(segment.fence.open_start);
    crate::kit::mermaid::open_detail(key, &segment.fence, 60, None, None);
    let state = crate::kit::mermaid::MERMAID_DETAIL.state();
    let detail = state.read().clone().expect("diagram viewer opened");
    let source = crate::kit::mermaid::detail::copy_text(&detail);
    crate::kit::mermaid::close_detail_and_restore();
    source
}

#[test]
#[serial_test::serial]
fn source_is_hidden_until_the_first_frame_publishes() {
    crate::kit::mermaid::reset_for_test();
    crate::i18n::init(Some("en"));
    let segment = segment("```mermaid\ngraph TD\nA-->B\n```");
    let scope = PreviewScope::for_bubble("session", Some("msg-1"), Some(Instant::now()), 7);

    let before = text(
        &display_lines(
            &segment,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        !before.contains("graph TD") && !before.contains("A-->B"),
        "chat must not inline the source before a frame exists: {before}"
    );
    assert!(
        before.contains("Diagram is being generated"),
        "missing generating placeholder: {before}"
    );
    assert!(
        before.contains("View diagram") || before.contains("查看图"),
        "the diagram action must stay reachable: {before}"
    );

    crate::kit::mermaid::drain_preview_jobs_now();
    let after = text(
        &display_lines(
            &segment,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        !after.contains("graph TD"),
        "final frame should replace source: {after}"
    );
    assert!(
        after.contains('┌') || after.contains('╭'),
        "no box drawing: {after}"
    );
}

#[test]
#[serial_test::serial]
fn unconfirmed_source_tail_is_preserved_for_the_diagram_viewer() {
    crate::kit::mermaid::reset_for_test();
    let scope = PreviewScope::for_bubble("session", Some("msg-2"), Some(Instant::now()), 8);
    let closed = segment("```mermaid\ngraph TD\nA-->B\n```");
    display_lines(
        &closed,
        &scope,
        60,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    crate::kit::mermaid::drain_preview_jobs_now();

    let open = segment("```mermaid\ngraph TD\nA-->B\nB--");
    let chat = text(
        &display_lines(
            &open,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        !chat.contains("B--"),
        "chat must not inline the unconfirmed tail: {chat}"
    );
    assert!(
        !chat.contains("graph TD"),
        "confirmed source should be replaced by the frame: {chat}"
    );

    // 详情面板保留源码回退与尾部，供需要原文的读者查看。
    let detail = viewer_source(&open, &scope);
    assert!(
        detail.contains("B--"),
        "detail must keep the unconfirmed tail: {detail}"
    );
}

#[test]
#[serial_test::serial]
fn frozen_unclosed_fence_marks_the_preview_unclosed() {
    crate::kit::mermaid::reset_for_test();
    crate::i18n::init(Some("en"));
    let scope = PreviewScope::for_bubble("session", Some("msg-3"), None, 9);
    let open = segment("```mermaid\ngraph TD\nA-->B\nC--");
    display_lines(
        &open,
        &scope,
        60,
        true,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    crate::kit::mermaid::drain_preview_jobs_now();
    let rendered = text(
        &display_lines(
            &open,
            &scope,
            60,
            true,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        rendered.to_lowercase().contains("unclosed"),
        "missing unclosed notice: {rendered}"
    );
    assert!(
        !rendered.contains("C--"),
        "chat must not inline the unclosed tail: {rendered}"
    );
    let detail = viewer_source(&open, &scope);
    assert!(
        detail.contains("C--"),
        "detail must keep the unclosed tail: {detail}"
    );
}

#[test]
#[serial_test::serial]
fn no_trusted_frame_shows_a_generating_line() {
    crate::kit::mermaid::reset_for_test();
    crate::i18n::init(Some("en"));
    let scope = PreviewScope::for_bubble("session", Some("msg-generating"), None, 11);
    let open = segment("```mermaid\ngraph TD\nA--");
    let rendered = text(
        &display_lines(
            &open,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        rendered.contains("Diagram is being generated"),
        "missing generating placeholder: {rendered}"
    );
    assert!(
        !rendered.contains("graph TD") && !rendered.contains("A--"),
        "chat must stay source-free without a frame: {rendered}"
    );
    assert!(
        rendered.contains("View diagram") || rendered.contains("查看图"),
        "the diagram action must stay reachable: {rendered}"
    );
}

#[test]
#[serial_test::serial]
fn streaming_frame_has_no_raw_source_tail() {
    crate::kit::mermaid::reset_for_test();
    crate::i18n::init(Some("en"));
    let scope = PreviewScope::for_bubble("session", Some("msg-stream-tail"), None, 12);
    let closed = segment("```mermaid\ngraph TD\nA-->B\n```");
    display_lines(
        &closed,
        &scope,
        60,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    crate::kit::mermaid::drain_preview_jobs_now();

    let streaming = segment("```mermaid\ngraph TD\nA-->B\nB--");
    let rendered = text(
        &display_lines(
            &streaming,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        !rendered.contains("B--"),
        "a streaming frame must not append the raw tail: {rendered}"
    );
    assert!(
        !rendered.contains("graph TD"),
        "a streaming frame must not inline the source: {rendered}"
    );
    assert!(
        rendered.contains('┌') || rendered.contains('╭'),
        "the confirmed frame should stay visible: {rendered}"
    );
}

#[test]
#[serial_test::serial]
fn failed_final_shows_reason_and_view_source() {
    crate::kit::mermaid::reset_for_test();
    crate::i18n::init(Some("en"));
    let scope = PreviewScope::for_bubble("session", Some("msg-failed-final"), None, 13);
    let broken = segment("```mermaid\ngraph TD\nA-->B\nthis is not valid\n```");
    display_lines(
        &broken,
        &scope,
        60,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    crate::kit::mermaid::drain_preview_jobs_now();

    let chat = text(
        &display_lines(
            &broken,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        chat.to_lowercase().contains("unavailable") || chat.contains("不可用"),
        "a failed final must show a short reason: {chat}"
    );
    assert!(
        !chat.contains("graph TD") && !chat.contains("A-->B"),
        "chat must not fall back to the source body: {chat}"
    );
    assert_eq!(
        chat.lines().count(),
        2,
        "the failed surface is one short reason plus the action line: {chat:?}"
    );
    assert!(
        chat.contains("View diagram") || chat.contains("查看图"),
        "the diagram action must stay reachable: {chat}"
    );

    let detail = viewer_source(&broken, &scope);
    assert!(
        detail.contains("this is not valid"),
        "detail keeps the source when the final fails: {detail}"
    );
}

#[test]
#[serial_test::serial]
fn block_diagram_renders_after_closure() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    crate::i18n::init(Some("en"));
    let scope = PreviewScope::for_bubble("session", Some("msg-block"), None, 14);
    let closed = segment("```mermaid\nblock-beta\n A B\n```");
    display_lines(
        &closed,
        &scope,
        60,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    crate::kit::mermaid::drain_preview_jobs_now();

    let chat = text(
        &display_lines(
            &closed,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        !chat.contains("block-beta") && !chat.contains(" A B"),
        "chat must not inline the block source: {chat}"
    );
    assert!(
        chat.contains('A') && chat.contains('B') && (chat.contains('╭') || chat.contains('┌')),
        "闭合 block 应由 limu 画出网格: {chat}"
    );
    assert!(
        chat.contains("View diagram") || chat.contains("查看图"),
        "the diagram action must stay reachable: {chat}"
    );
}

#[test]
fn vm_detection_only_matches_mermaid_fences() {
    let vm = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.to_string(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 1,
        }))
    };
    assert!(vm_might_have_mermaid(&vm(
        "```mermaid\ngraph TD\nA-->B\n```"
    )));
    assert!(vm_might_have_mermaid(&vm(
        "~~~Mermaid\nsequenceDiagram\n~~~"
    )));
    assert!(!vm_might_have_mermaid(&vm("```rust\nmermaid\n```")));
    assert!(vm_might_have_mermaid(&vm(
        "> ```mermaid\n> graph TD\n> A-->B\n> ```"
    )));
}

#[test]
#[serial_test::serial]
fn tab_selection_highlights_the_action_and_invalidates_the_message() {
    crate::kit::mermaid::reset_for_test();
    let segment = segment("```mermaid\ngraph TD\nA-->B\n```");
    let scope = PreviewScope::for_bubble("session", Some("msg-select"), None, 41);
    let key = scope.key(segment.fence.open_start);
    let vm = TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
        text: "```mermaid\ngraph TD\nA-->B\n```".to_string(),
        reasoning: None,
        message_id: Some("msg-select".to_string()),
        started_at: None,
        duration_ms: None,
        content_hash: 41,
    }));
    let before_revision = crate::kit::mermaid::message_revision_for_vm("session", &vm)
        .expect("message contains a Mermaid fence");

    crate::kit::mermaid::select_action(Some(key.clone()));
    let rendered = text(
        &display_lines(
            &segment,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        rendered.contains("[View diagram]") || rendered.contains("[查看图]"),
        "Tab 选中后入口应有可见标记: {rendered}"
    );
    let after_revision = crate::kit::mermaid::message_revision_for_vm("session", &vm)
        .expect("message contains a Mermaid fence");
    assert_ne!(
        before_revision, after_revision,
        "选中态变化必须让所属消息重新渲染"
    );

    crate::kit::mermaid::select_action(None);
    let cleared = text(
        &display_lines(
            &segment,
            &scope,
            60,
            false,
            Color::Reset,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
        .lines,
    );
    assert!(
        !cleared.contains("[View diagram]") && !cleared.contains("[查看图]"),
        "清除选中后不能保留高亮: {cleared}"
    );
}

// limu 会把 sequence 标签折到请求列宽内，流式图不会产生横向溢出；
// block 的自然网格宽度固定（52 列），是 limu 下验证横滚的真实夹具。
const WIDE_BLOCK_SOURCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../peri-tui-components/src/mermaid/testdata/block_nested_anonymous.mmd"
));

fn wide_markdown() -> String {
    format!("```mermaid\n{WIDE_BLOCK_SOURCE}\n```")
}

fn published(segment: &MermaidSegment, scope: &PreviewScope, width: usize) -> super::FenceRender {
    let _ = display_lines(
        segment,
        scope,
        width,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    crate::kit::mermaid::drain_preview_jobs_now();
    display_lines(
        segment,
        scope,
        width,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    )
}

fn bar_text(line: &Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

#[test]
#[serial_test::serial]
fn wide_block_diagram_clips_to_the_viewport_and_shows_a_bar() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    crate::i18n::init(Some("en"));
    let segment = segment(&wide_markdown());
    let scope = PreviewScope::for_bubble("session", Some("msg-wide"), None, 71);
    let rendered = published(&segment, &scope, 40);

    let view = rendered.h_view.expect("40 列放不下 block 的 52 列网格");
    assert_eq!(view.viewport, 40);
    assert!(view.max_offset > 0);
    assert!(
        rendered.lines.iter().all(|line| line.width() <= 40),
        "帧行不得越过正文列宽（不折行、不溢出）: {:#?}",
        rendered
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
    );
    let bar_line = view.bar_line.expect("40 列足够绘制 ◄ 轨道 ►");
    let bar = bar_text(&rendered.lines[bar_line]);
    assert!(
        bar.contains('◄') && bar.contains('►'),
        "缺少横向条: {bar:?}"
    );
    assert_eq!(rendered.lines[bar_line].width(), 40);
    assert_eq!(view.rows, bar_line + 1, "帧行数包含条行，不含 tail/动作行");
}

#[test]
#[serial_test::serial]
fn normal_width_diagram_keeps_todays_layout_without_a_bar() {
    crate::kit::mermaid::reset_for_test();
    let segment = segment("```mermaid\ngraph TD\nA-->B\n```");
    let scope = PreviewScope::for_bubble("session", Some("msg-normal"), None, 72);
    let rendered = published(&segment, &scope, 80);

    assert!(rendered.h_view.is_none(), "正常宽度图不应出现横向视口");
    let body = text(&rendered.lines);
    assert!(
        !body.contains('◄') && !body.contains('►'),
        "无多余滚动条: {body}"
    );
    assert!(body.contains('┌') || body.contains('╭'), "帧仍按原样渲染");
}

#[test]
#[serial_test::serial]
fn horizontal_offset_slices_the_frame_and_survives_rerender() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let segment = segment(&wide_markdown());
    let scope = PreviewScope::for_bubble("session", Some("msg-scroll"), None, 73);
    let key = scope.key(segment.fence.open_start);
    let before = published(&segment, &scope, 40);
    let view = before.h_view.expect("wide frame");
    let first_before = line_text(&before.lines[0]);

    assert!(crate::kit::mermaid::scroll_h(
        &key,
        8,
        view.viewport,
        view.viewport + view.max_offset,
        view.layout_width,
        view.offset_policy
    ));
    let after = display_lines(
        &segment,
        &scope,
        40,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    let first_after = line_text(&after.lines[0]);
    assert_ne!(first_before, first_after, "偏移后首行应显示更靠右的列");
    assert!(after.lines.iter().all(|line| line.width() <= 40));

    // 再次渲染同一身份仍保留列位置（不因重绘回到 0）。
    let again = display_lines(
        &segment,
        &scope,
        40,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    assert_eq!(line_text(&again.lines[0]), first_after);
}

#[test]
#[serial_test::serial]
fn narrow_viewport_reaches_the_rightmost_column() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let segment = segment(&wide_markdown());
    let scope = PreviewScope::for_bubble("session", Some("msg-narrow-right"), None, 78);
    let key = scope.key(segment.fence.open_start);
    let rendered = published(&segment, &scope, 40);
    let view = rendered.h_view.expect("wide frame at 40 columns");
    let content = view.viewport + view.max_offset;
    assert!(crate::kit::mermaid::scroll_h(
        &key,
        i32::MAX,
        view.viewport,
        content,
        view.layout_width,
        view.offset_policy
    ));
    let panned = display_lines(
        &segment,
        &scope,
        40,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );

    // 右侧关键列可达：最宽行的末端窗口完整出现。
    let full = crate::kit::mermaid::policy()
        .render_inline(
            WIDE_BLOCK_SOURCE,
            peri_tui_components::mermaid::stream::DiagramMode::Block,
            40,
        )
        .expect("block source renders");
    let widest = full
        .lines()
        .iter()
        .map(String::as_str)
        .max_by_key(|line| line.width())
        .expect("frame has lines");
    let tail = peri_tui_components::text::slice_by_width(widest, view.max_offset, view.viewport);
    assert_eq!(tail.width(), 40, "最右窗口整窗可见");
    assert!(
        panned
            .lines
            .iter()
            .any(|line| line_text(line).trim_end() == tail.trim_end()),
        "滚到最右列应显示完整右端窗口"
    );
}

#[test]
#[serial_test::serial]
fn fitting_frame_clears_a_stale_horizontal_offset() {
    crate::kit::mermaid::reset_for_test();
    let segment = segment(&wide_markdown());
    let scope = PreviewScope::for_bubble("session", Some("msg-fit-clear"), None, 75);
    let key = scope.key(segment.fence.open_start);
    let frame = |columns: usize| crate::kit::mermaid::preview::PreviewContent::Frame {
        lines: Arc::new(vec![
            (0..columns)
                .map(|i| char::from(b'a' + (i % 26) as u8))
                .collect(),
        ]),
        tail: String::new(),
        layout_bytes: 0,
        layout_width: 60,
        frame_width: columns,
        engine: peri_tui_components::mermaid::engine::RenderEngine::MermaidText,
        clipped: None,
    };
    let render = |columns: usize| {
        super::render_content(
            &key,
            frame(columns),
            None,
            60,
            Color::Reset,
            false,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
    };

    let left = line_text(&render(120).lines[0]);
    assert!(crate::kit::mermaid::scroll_h(
        &key,
        40,
        60,
        120,
        60,
        crate::kit::mermaid::OffsetPolicy::Keep
    ));
    assert_ne!(
        line_text(&render(120).lines[0]),
        left,
        "偏移后应显示更靠右的列"
    );

    // 同一围栏身份出现不溢出帧（流式内容变窄）：旧列必须被清掉。
    let fitted = render(40);
    assert!(fitted.h_view.is_none());
    assert_eq!(
        line_text(&render(120).lines[0]),
        left,
        "帧变宽后应从最左列重新开始"
    );
}

#[test]
#[serial_test::serial]
fn resize_to_a_fitting_width_clears_the_limu_offset() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let segment = segment(&wide_markdown());
    let scope = PreviewScope::for_bubble("session", Some("msg-resize"), None, 74);
    let key = scope.key(segment.fence.open_start);
    let rendered = published(&segment, &scope, 40);
    let view = rendered.h_view.expect("wide frame");
    let content = view.viewport + view.max_offset;

    assert!(crate::kit::mermaid::scroll_h(
        &key,
        i32::try_from(view.max_offset).unwrap_or(i32::MAX),
        view.viewport,
        content,
        view.layout_width,
        view.offset_policy
    ));
    // limu 在请求列宽变化时归零；120 列又能整体放下，条随之消失。
    let wider = display_lines(
        &segment,
        &scope,
        120,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    assert!(wider.h_view.is_none(), "120 列能放下 52 列网格");
    let first_at_wide = line_text(&wider.lines[0]);

    // 再缩回 40：从最左列开始，不恢复旧阅读列。
    let narrow_again = display_lines(
        &segment,
        &scope,
        40,
        false,
        Color::Reset,
        &crate::kit::entry_render_cache::RenderEnv::current(),
    );
    let narrow_view = narrow_again.h_view.expect("40 列重新溢出");
    assert_eq!(narrow_view.viewport, 40);
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &key,
            narrow_view.viewport,
            narrow_view.viewport + narrow_view.max_offset,
            narrow_view.layout_width,
            narrow_view.offset_policy,
        ),
        0,
        "limu 重排后从最左列开始"
    );
    assert_ne!(first_at_wide, "", "120 列下帧仍在（只是不再溢出）");
}

/// mermaid-text 的方向稳定：请求列宽变化时保留阅读列，只按新上界 clamp。
#[test]
#[serial_test::serial]
fn mermaid_text_reflow_keeps_the_reading_column() {
    crate::kit::mermaid::reset_for_test();
    let segment = segment("```mermaid\nstateDiagram-v2\n[*] --> A\n```");
    let scope = PreviewScope::for_bubble("session", Some("msg-mt-reflow"), None, 76);
    let key = scope.key(segment.fence.open_start);
    let frame = |layout_width: usize| crate::kit::mermaid::preview::PreviewContent::Frame {
        lines: Arc::new(vec![
            (0..120)
                .map(|i| char::from(b'a' + (i % 26) as u8))
                .collect(),
        ]),
        tail: String::new(),
        layout_bytes: 0,
        layout_width,
        frame_width: 120,
        engine: peri_tui_components::mermaid::engine::RenderEngine::MermaidText,
        clipped: None,
    };
    let render = |layout_width: usize| {
        super::render_content(
            &key,
            frame(layout_width),
            None,
            60,
            Color::Reset,
            false,
            &crate::kit::entry_render_cache::RenderEnv::current(),
        )
    };

    let left = line_text(&render(60).lines[0]);
    assert!(crate::kit::mermaid::scroll_h(
        &key,
        40,
        60,
        120,
        60,
        crate::kit::mermaid::OffsetPolicy::Keep
    ));
    let scrolled = line_text(&render(60).lines[0]);
    assert_ne!(scrolled, left);

    // 新排版世代（40 列）仍保留阅读列。
    assert_eq!(
        line_text(&render(40).lines[0]),
        scrolled,
        "mermaid-text 不应因重排回到最左列"
    );
}
