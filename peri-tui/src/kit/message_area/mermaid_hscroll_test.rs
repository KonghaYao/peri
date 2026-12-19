//! 验收：宽 Mermaid 帧在消息区真实 Buffer 中的横向条、命中与拖拽换算。

use std::sync::Arc;

use super::grid::GridSpec;
use super::hits::build_mermaid_hscroll_hits;
use super::mermaid_scroll::{mermaid_arrow_delta, mermaid_wheel_delta, scroll_step, set_position};
use super::transcript::Transcript;
use super::vm_cache::VmCacheSlot;
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::entry_render_cache::EntrySurface;
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit};
use peri_theme::atoms::THEME_ATOM;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::Text;
use ratatui::widgets::Paragraph;

// limu 会把 sequence 标签折进请求列宽，流式帧几乎不会横向溢出；block 的自然
// 网格固定 52 列，是 limu 下验证横滚条/命中/拖拽的真实夹具。
const WIDE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../peri-tui-components/src/mermaid/testdata/block_nested_anonymous.mmd"
));
// 流式尾部场景需要「边生成边预览」+ 溢出：limu 的 flowchart 在窄列下仍保留
// 33 列自然宽度，32 列视口即可触发横滚。
const STREAMING_WIDE: &str = "flowchart TD\n  A[\"POST /v1/events with a fairly long request name\"] --> B[\"send(action), key=agent/logicalId\"]\n  B --> C[\"locate actor and forward\"]";
const NARROW: &str = "graph TD\nA-->B";

fn context_with(surface: EntrySurface) -> crate::kit::entry_render_cache::EntryRenderContext {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    crate::kit::entry_render_cache::EntryRenderContext::capture(
        Arc::clone(&THEME_ATOM.state().read()),
        crate::kit::atoms::LANG_VERSION.get(),
        surface,
        0,
        crate::kit::inline_image::DEFAULT_AREA_HEIGHT,
    )
}

fn bubble(source: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: format!("```mermaid\n{source}\n```"),
            reasoning: None,
            message_id: Some("mermaid-hscroll".to_string()),
            content_hash: 3_001 + source.len() as u64,
        }
        .into(),
    )
}

/// 未闭合围栏：详情面会把未确认尾部追加在图下，chat 面不追加。
fn open_bubble(source: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: format!("```mermaid\n{source}"),
            reasoning: None,
            message_id: Some("mermaid-hscroll".to_string()),
            content_hash: 3_001 + source.len() as u64,
        }
        .into(),
    )
}

struct Harness {
    snapshot: ViewModelsSnapshot,
    transcript: Transcript,
    caches: Vec<VmCacheSlot>,
    grid: GridSpec,
    context: crate::kit::entry_render_cache::EntryRenderContext,
}

impl Harness {
    fn new(source: &str, width: u16) -> Self {
        Self::with_vm(bubble(source), width, EntrySurface::Message)
    }

    fn new_open(source: &str, width: u16, surface: EntrySurface) -> Self {
        Self::with_vm(open_bubble(source), width, surface)
    }

    fn with_vm(vm: TuiRenderUnit, width: u16, surface: EntrySurface) -> Self {
        Self {
            snapshot: ViewModelsSnapshot {
                generation: 1,
                items: vec![vm].into(),
            },
            transcript: Transcript::default(),
            caches: Vec::new(),
            grid: GridSpec::grid_for(width),
            context: context_with(surface),
        }
    }

    fn layout(&mut self) -> Arc<super::selection::SlotIndex> {
        let publication = crate::kit::atoms::TranscriptPublication::default();
        self.transcript.prepare(
            &self.snapshot,
            &publication,
            &mut self.caches,
            self.grid,
            self.grid.line_width(),
            self.context.clone(),
            0,
            0,
            0,
            40,
            false,
        );
        self.transcript
            .warm_visible(&self.snapshot, &mut self.caches, 0, 40);
        crate::kit::mermaid::drain_preview_jobs_now();
        let index = self.transcript.prepare(
            &self.snapshot,
            &publication,
            &mut self.caches,
            self.grid,
            self.grid.line_width(),
            self.context.clone(),
            0,
            0,
            0,
            40,
            false,
        );
        self.transcript
            .warm_visible(&self.snapshot, &mut self.caches, 0, 40);
        index
    }
}

/// 去掉未确认尾部不改变条行号与命中区域：chat 与 detail 用同一组几何。
#[test]
#[serial_test::serial]
fn removing_the_tail_keeps_the_bar_row_and_hits() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let source = format!("{STREAMING_WIDE}\n  C[\"still streaming");
    let mut chat = Harness::new_open(&source, 32, EntrySurface::Message);
    let chat_index = chat.layout();
    let area = Rect::new(0, 0, chat.grid.line_width(), 40);
    let chat_hits = build_mermaid_hscroll_hits(&chat.caches, &chat_index, Some(area), 40, 0);
    let chat_hit = chat_hits.first().expect("wide chat frame registers a hit");
    let chat_bar_row = chat_hit.bar_row.expect("bar row inside viewport");
    let chat_span = chat.caches[0].entry.artifacts.mermaid_fences[0].clone();
    let chat_view = chat_span.h_view.expect("wide frame");
    assert_eq!(
        chat_span.logical.end - chat_span.logical.start,
        chat_view.rows + 2,
        "chat 围栏只有帧、条、未闭合提示与动作行，没有源码尾"
    );
    let chat_text = slot_text(&chat.caches[0]);
    assert!(
        !chat_text.contains("still streaming"),
        "chat must not inline the tail: {chat_text}"
    );

    let mut detail = Harness::new_open(&source, 32, EntrySurface::Detail);
    let detail_index = detail.layout();
    let detail_area = Rect::new(0, 0, detail.grid.line_width(), 40);
    let detail_hits =
        build_mermaid_hscroll_hits(&detail.caches, &detail_index, Some(detail_area), 40, 0);
    let detail_hit = detail_hits
        .first()
        .expect("wide detail frame registers a hit");
    let detail_bar_row = detail_hit.bar_row.expect("bar row inside viewport");
    let detail_view = detail.caches[0].entry.artifacts.mermaid_fences[0]
        .h_view
        .expect("wide frame");
    let detail_text = slot_text(&detail.caches[0]);
    assert!(
        !detail_text.contains("still streaming"),
        "the child timeline matches the main inline preview: {detail_text}"
    );

    assert_eq!(chat_bar_row, detail_bar_row, "尾部有无不得改变条行号");
    assert_eq!(chat_view.bar_line, detail_view.bar_line);
    assert_eq!(chat_view.rows, detail_view.rows);
    assert_eq!(chat_view.max_offset, detail_view.max_offset);
    assert_eq!(chat_hit.row_start, detail_hit.row_start);
    assert_eq!(chat_hit.row_end, detail_hit.row_end);

    let buffer = render_slot(&chat.caches[0], chat.grid.line_width());
    let painted = row_text(&buffer, chat_bar_row);
    assert!(
        painted.contains('◄') && painted.contains('►'),
        "真实 Buffer 的条行仍应命中: {painted:?}"
    );
}

fn slot_text(slot: &VmCacheSlot) -> String {
    let lines = slot.lines.as_ref().expect("materialized slot lines");
    (0..slot.wrap_map.len())
        .filter_map(|index| lines.line(index))
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn row_text(buffer: &Buffer, row: u16) -> String {
    (0..buffer.area.width)
        .map(|column| buffer[(column, row)].symbol())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn render_slot(slot: &VmCacheSlot, width: u16) -> Buffer {
    let lines = slot.lines.as_ref().expect("materialized slot lines");
    let rows: Vec<_> = (0..slot.wrap_map.len())
        .filter_map(|index| lines.line(index).cloned())
        .collect();
    let height = u16::try_from(rows.len()).expect("test message fits u16 rows");
    let mut terminal =
        ratatui::Terminal::new(TestBackend::new(width, height)).expect("test backend");
    terminal
        .draw(|frame| {
            frame.render_widget(Paragraph::new(Text::from(rows)), frame.area());
        })
        .expect("render slot");
    terminal.backend().buffer().clone()
}

#[ratatui_kit::component]
fn TimelineWithPreviewWorker() -> impl Into<ratatui_kit::prelude::AnyElement<'static>> {
    // Finish the preceding frame's work while its viewport still owns the fence.
    crate::kit::mermaid::drain_preview_jobs_now();
    let grid = GridSpec::grid_for(40);
    ratatui_kit::element!(super::MessageArea(grid: grid))
}

#[test]
#[serial_test::serial]
fn mounted_message_area_paints_the_bar_in_a_real_buffer() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let previous_session = crate::kit::atoms::ACTIVE_SESSION_ID.state().read().clone();
    let previous_vms = crate::kit::atoms::VIEW_MODELS.state().read().clone();
    *crate::kit::atoms::ACTIVE_SESSION_ID.state().write() = "session".to_string();
    *crate::kit::atoms::VIEW_MODELS.state().write() = ViewModelsSnapshot {
        generation: 1,
        items: vec![bubble(WIDE)].into(),
    };

    let buffer = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(TimelineWithPreviewWorker()),
        40,
        40,
        4,
    );

    let rows: Vec<String> = (0..buffer.area.height)
        .map(|row| row_text(&buffer, row))
        .collect();
    assert!(
        rows.iter()
            .any(|row| row.contains('◄') && row.contains('►')),
        "消息区真实 Buffer 应包含横向滚动条: {rows:#?}"
    );

    *crate::kit::atoms::ACTIVE_SESSION_ID.state().write() = previous_session;
    *crate::kit::atoms::VIEW_MODELS.state().write() = previous_vms;
}

#[test]
#[serial_test::serial]
fn painted_bar_matches_hit_geometry_and_drags_to_both_ends() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let mut harness = Harness::new(WIDE, 40);
    let index = harness.layout();
    let slot = &harness.caches[0];
    let span = slot
        .entry
        .artifacts
        .mermaid_fences
        .first()
        .expect("assistant bubble has one fence");
    let view = span
        .h_view
        .expect("wide block overflows the 40-column viewport");
    assert!(view.max_offset > 0);

    let width = harness.grid.line_width();
    let buffer = render_slot(slot, width);
    let area = Rect::new(0, 0, width, buffer.area.height);
    let hits = build_mermaid_hscroll_hits(&harness.caches, &index, Some(area), area.height, 0);
    let hit = hits
        .iter()
        .find(|hit| hit.key == span.key)
        .expect("visible wide frame registers a hit");
    let bar = hit.bar.expect("bar row exists at 40 columns");
    let bar_row = hit.bar_row.expect("bar row inside viewport");
    let painted_row = row_text(&buffer, bar_row);
    assert!(
        painted_row.contains('◄') && painted_row.contains('►'),
        "真实 Buffer 底部应有横向条: {painted_row:?}"
    );

    // 绘制与命中同源：每个轨道格的 thumb 背景必须与 HorizontalBar 一致。
    let thumb = harness.context.env.theme.component.scrollbar.thumb;
    for cell in 0..bar.track {
        let column = hit.x_start + 1 + cell as u16;
        let painted = buffer[(column, bar_row)].bg == thumb;
        let expected = (bar.thumb_start..bar.thumb_start + bar.thumb_len).contains(&cell);
        assert_eq!(painted, expected, "track cell {cell}");
    }

    // 按在轨道右端：thumb 以指针为中心跳到右端；拖回左端回到 0。
    let content = view.viewport + view.max_offset;
    let right_cell = bar.track - 2;
    let grab = bar.grab(right_cell).unwrap_or(bar.thumb_len / 2);
    let press_offset = if bar.grab(right_cell).is_some() {
        crate::kit::mermaid::h_offset_for(
            &hit.key,
            hit.viewport,
            content,
            hit.layout_width,
            hit.offset_policy,
        )
    } else {
        bar.offset_for(right_cell.saturating_sub(grab))
    };
    assert!(crate::kit::mermaid::set_h(
        &hit.key,
        press_offset,
        hit.viewport,
        content,
        hit.layout_width,
        hit.offset_policy
    ));
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &hit.key,
            hit.viewport,
            content,
            hit.layout_width,
            hit.offset_policy,
        ),
        hit.max_offset,
        "按在右端应到达最右列"
    );
    assert!(crate::kit::mermaid::set_h(
        &hit.key,
        bar.offset_for(0),
        hit.viewport,
        content,
        hit.layout_width,
        hit.offset_policy
    ));
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &hit.key,
            hit.viewport,
            content,
            hit.layout_width,
            hit.offset_policy,
        ),
        0,
        "拖回左端应回到 0"
    );
}

#[test]
#[serial_test::serial]
fn wheel_and_arrow_steps_share_the_visible_hit_region() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let mut harness = Harness::new(WIDE, 40);
    let index = harness.layout();
    let slot = &harness.caches[0];
    let span = &slot.entry.artifacts.mermaid_fences[0];
    let view = span.h_view.expect("wide frame");
    let content = view.viewport + view.max_offset;
    let width = harness.grid.line_width();
    let buffer = render_slot(slot, width);
    let area = Rect::new(0, 0, width, buffer.area.height);
    let hits = build_mermaid_hscroll_hits(&harness.caches, &index, Some(area), area.height, 0);
    let hit = &hits[0];

    // 指针在帧内任意正文行都可平移；在帧外不响应。
    assert!(hit.contains(hit.x_start, hit.row_start));
    assert!(!hit.contains(hit.x_start.saturating_sub(1), hit.row_start));
    assert!(!hit.contains(hit.x_start, hit.row_end));
    assert_eq!(
        mermaid_wheel_delta(MouseEventKind::ScrollDown, true),
        Some(8),
        "Shift+滚轮横向平移"
    );
    assert_eq!(mermaid_wheel_delta(MouseEventKind::ScrollDown, false), None);
    assert_eq!(
        mermaid_wheel_delta(MouseEventKind::ScrollRight, false),
        Some(8)
    );
    assert_eq!(mermaid_arrow_delta(KeyCode::Left), Some(-8));
    assert_eq!(mermaid_arrow_delta(KeyCode::Right), Some(8));

    // 连续 Shift+滚轮在右端 clamp。
    for _ in 0..40 {
        crate::kit::mermaid::scroll_h(
            &hit.key,
            mermaid_wheel_delta(MouseEventKind::ScrollDown, true).expect("shift wheel"),
            hit.viewport,
            content,
            hit.layout_width,
            hit.offset_policy,
        );
    }
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &hit.key,
            hit.viewport,
            content,
            hit.layout_width,
            hit.offset_policy,
        ),
        hit.max_offset
    );
    for _ in 0..40 {
        crate::kit::mermaid::scroll_h(
            &hit.key,
            mermaid_arrow_delta(KeyCode::Left).expect("left arrow"),
            hit.viewport,
            content,
            hit.layout_width,
            hit.offset_policy,
        );
    }
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &hit.key,
            hit.viewport,
            content,
            hit.layout_width,
            hit.offset_policy,
        ),
        0
    );
}

#[test]
#[serial_test::serial]
fn state_survives_history_replay_and_normal_width_has_no_hit() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let mut harness = Harness::new(WIDE, 40);
    let index = harness.layout();
    let view = harness.caches[0].entry.artifacts.mermaid_fences[0]
        .h_view
        .expect("wide frame");
    let key = harness.caches[0].entry.artifacts.mermaid_fences[0]
        .key
        .clone();
    let kept = 12.min(view.max_offset);
    assert!(crate::kit::mermaid::set_h(
        &key,
        kept,
        view.viewport,
        view.viewport + view.max_offset,
        view.layout_width,
        view.offset_policy
    ));
    let area = Rect::new(0, 0, harness.grid.line_width(), 40);
    let first = build_mermaid_hscroll_hits(&harness.caches, &index, Some(area), 40, 0);
    assert_eq!(first.len(), 1);

    // 新 Transcript（历史重放）读取同一身份：偏移仍在，且实际画的是同一列窗口。
    let mut replay = Harness::new(WIDE, 40);
    let _ = replay.layout();
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &key,
            view.viewport,
            view.viewport + view.max_offset,
            view.layout_width,
            view.offset_policy,
        ),
        kept
    );
    let replay_view = replay.caches[0].entry.artifacts.mermaid_fences[0]
        .h_view
        .expect("replay wide frame");
    assert_eq!(replay_view.max_offset, view.max_offset, "同一帧几何");
    assert_eq!(replay_view.layout_width, view.layout_width);
    let full = crate::kit::mermaid::policy()
        .render_full(
            WIDE,
            peri_tui_components::mermaid::stream::DiagramMode::Block,
            40,
        )
        .expect("block full");
    let widest = full
        .lines()
        .iter()
        .max_by_key(|line| unicode_width::UnicodeWidthStr::width(line.as_str()))
        .expect("frame has lines");
    let expected = peri_tui_components::text::slice_by_width(widest, kept, replay_view.viewport);
    let leftmost = peri_tui_components::text::slice_by_width(widest, 0, replay_view.viewport);
    assert_ne!(expected, leftmost, "夹具必须产生可区分的窗口");
    let replay_text = slot_text(&replay.caches[0]);
    assert!(
        replay_text.contains(expected.trim_end()),
        "历史重放必须画出保留的阅读列窗口 {expected:?}，实际 {replay_text:?}"
    );

    // 正常宽度图不注册横向命中，也不出现滚动条。
    let mut narrow = Harness::new(NARROW, 40);
    let narrow_index = narrow.layout();
    let narrow_slot = &narrow.caches[0];
    assert!(
        narrow_slot.entry.artifacts.mermaid_fences[0]
            .h_view
            .is_none()
    );
    let buffer = render_slot(narrow_slot, narrow.grid.line_width());
    let area = Rect::new(0, 0, narrow.grid.line_width(), buffer.area.height);
    assert!(
        build_mermaid_hscroll_hits(&narrow.caches, &narrow_index, Some(area), area.height, 0)
            .is_empty()
    );
    let text: String = (0..buffer.area.height)
        .map(|row| row_text(&buffer, row))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!text.contains('◄') && !text.contains('►'), "{text}");
}

/// 回归：handler 平移必须按内容宽（viewport + max_offset）调用 set_h/scroll_h。
/// 直接把最大偏移当内容宽时 viewport 更大，偏移会被恒 clamp 到 0。
#[test]
#[serial_test::serial]
fn handler_pan_reaches_the_right_edge_for_wide_frames() {
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let mut harness = Harness::new(WIDE, 40);
    let index = harness.layout();
    let area = Rect::new(0, 0, harness.grid.line_width(), 40);
    let hits = build_mermaid_hscroll_hits(&harness.caches, &index, Some(area), 40, 0);
    let hit = hits.first().expect("wide frame registers a hit");
    assert!(hit.max_offset > 0, "帧必须溢出才有横向平移");

    assert!(set_position(
        &hit.key,
        usize::MAX,
        hit.viewport,
        hit.max_offset,
        hit.layout_width,
        hit.offset_policy
    ));
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &hit.key,
            hit.viewport,
            hit.viewport + hit.max_offset,
            hit.layout_width,
            hit.offset_policy,
        ),
        hit.max_offset,
        "定位必须能到达最右列"
    );

    assert!(set_position(
        &hit.key,
        0,
        hit.viewport,
        hit.max_offset,
        hit.layout_width,
        hit.offset_policy
    ));
    assert!(scroll_step(
        &hit.key,
        i32::MAX,
        hit.viewport,
        hit.max_offset,
        hit.layout_width,
        hit.offset_policy
    ));
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &hit.key,
            hit.viewport,
            hit.viewport + hit.max_offset,
            hit.layout_width,
            hit.offset_policy,
        ),
        hit.max_offset,
        "键盘/滚轮步进也必须能到达最右列"
    );
}

/// 宽 sequence 帧同样走横滚：limu 在 32 列下仍是 40 列自然宽，条与命中都要就位。
#[test]
#[serial_test::serial]
fn wide_sequence_frame_registers_a_bar_at_narrow_widths() {
    const SEQUENCE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../peri-tui-components/src/mermaid/testdata/sequence.mmd"
    ));
    crate::kit::mermaid::reset_for_test();
    crate::kit::mermaid::select_limu_policy_for_test();
    let mut harness = Harness::new(SEQUENCE, 32);
    let index = harness.layout();
    let span = &harness.caches[0].entry.artifacts.mermaid_fences[0];
    let view = span.h_view.expect("32 列放不下 sequence 的 40 列自然宽");
    assert!(view.max_offset > 0);
    assert_eq!(
        view.offset_policy,
        crate::kit::mermaid::OffsetPolicy::ResetOnReflow,
        "帧由 limu 生产，重排后偏移归零"
    );

    let width = harness.grid.line_width();
    let buffer = render_slot(&harness.caches[0], width);
    let area = Rect::new(0, 0, width, buffer.area.height);
    let hits = build_mermaid_hscroll_hits(&harness.caches, &index, Some(area), area.height, 0);
    assert_eq!(hits.len(), 1, "宽 sequence 帧应注册一个横滚命中");
    assert!(hits[0].max_offset > 0);
    let bar_row = hits[0].bar_row.expect("bar row inside viewport");
    let painted = row_text(&buffer, bar_row);
    assert!(
        painted.contains('◄') && painted.contains('►'),
        "真实 Buffer 底部应有横向条: {painted:?}"
    );

    // 平移到底：最右窗口可见。
    assert!(set_position(
        &hits[0].key,
        usize::MAX,
        hits[0].viewport,
        hits[0].max_offset,
        hits[0].layout_width,
        hits[0].offset_policy
    ));
    assert_eq!(
        crate::kit::mermaid::h_offset_for(
            &hits[0].key,
            hits[0].viewport,
            hits[0].viewport + hits[0].max_offset,
            hits[0].layout_width,
            hits[0].offset_policy,
        ),
        hits[0].max_offset
    );
}
