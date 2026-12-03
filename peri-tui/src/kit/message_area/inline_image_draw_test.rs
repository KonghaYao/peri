//! 消息区内联像素图片的几何与绘制回归。
//!
//! 覆盖：占位行与真实编码行数一致、Rect 随滚动移动、部分可见图按可见行裁切、
//! 滚出视口后当帧不再写入任何转义（占位符消失 → Kitty 自动清理）、
//! 区域外（resize/位移）不越界绘制。

use std::sync::Arc;

use super::grid::GridSpec;
use super::inline_image_draw::{collect, draw_placements};
use super::selection::SlotIndex;
use super::transcript::Transcript;
use super::vm_cache_slot::VmCacheSlot;
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::entry_render_cache::{EntryRenderContext, EntrySurface};
use crate::kit::image_viewer::ViewerSourceId;
use crate::kit::inline_image::single_budget;
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit, TuiUserBubble};
use peri_theme::atoms::THEME_ATOM;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

fn context(area_height: u16) -> EntryRenderContext {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    EntryRenderContext::capture(
        Arc::clone(&THEME_ATOM.state().read()),
        crate::kit::atoms::LANG_VERSION.get(),
        EntrySurface::Message,
        0,
        area_height,
    )
}

fn bubble(text: String) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text,
            reasoning: None,
            message_id: Some("inline-image-draw".to_string()),
            content_hash: 7,
        }
        .into(),
    )
}

struct Harness {
    snapshot: ViewModelsSnapshot,
    transcript: Transcript,
    caches: Vec<VmCacheSlot>,
    grid: GridSpec,
    context: EntryRenderContext,
}

impl Harness {
    fn new(vm: TuiRenderUnit, width: u16, area_height: u16) -> Self {
        let grid = GridSpec::grid_for(width);
        Self {
            snapshot: ViewModelsSnapshot {
                generation: 1,
                items: vec![vm].into(),
            },
            transcript: Transcript::default(),
            caches: Vec::new(),
            grid,
            context: context(area_height),
        }
    }

    fn layout(&mut self, scroll_y: usize, height: usize) -> Arc<SlotIndex> {
        self.transcript.prepare(
            &self.snapshot,
            &crate::kit::atoms::TranscriptPublication::default(),
            &mut self.caches,
            self.grid,
            self.grid.line_width(),
            self.context.clone(),
            0,
            0,
            scroll_y,
            height,
            false,
        );
        self.transcript
            .warm_visible(&self.snapshot, &mut self.caches, scroll_y, height)
    }
}

fn has_escape(buf: &Buffer) -> bool {
    let area = buf.area;
    (area.top()..area.bottom())
        .any(|y| (area.left()..area.right()).any(|x| buf[(x, y)].symbol().contains('\u{1b}')))
}

fn has_halfblock(buf: &Buffer) -> bool {
    let area = buf.area;
    (area.top()..area.bottom()).any(|y| {
        (area.left()..area.right()).any(|x| {
            buf[(x, y)]
                .symbol()
                .chars()
                .any(|c| matches!(c, '\u{2580}' | '\u{2584}' | '\u{2588}'))
        })
    })
}

fn row_text(buf: &Buffer, row: u16) -> String {
    (buf.area.left()..buf.area.right())
        .map(|x| buf[(x, row)].symbol().to_string())
        .collect()
}

/// 写入一张本地 PNG 并返回 markdown 可用的来源文本。
fn red_png(dir: &tempfile::TempDir) -> String {
    let file = dir.path().join("red.png");
    let image = image::RgbaImage::from_pixel(64, 64, image::Rgba([220, 30, 30, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("inline image draw: png fixture must encode");
    file.to_str().expect("utf8 path").replace('\\', "/")
}

/// 宽横图：横向越界用例需要足够宽的编码宽度来放可读标签。
fn wide_png(dir: &tempfile::TempDir) -> String {
    let file = dir.path().join("wide.png");
    let image = image::RgbaImage::from_pixel(640, 64, image::Rgba([220, 30, 30, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("inline image draw: png fixture must encode");
    file.to_str().expect("utf8 path").replace('\\', "/")
}

/// 纵图：单图预算按 0.4 × H 取满多行，用于耗尽多图合计预算。
fn tall_png(dir: &tempfile::TempDir, name: &str) -> String {
    let file = dir.path().join(name);
    image::RgbaImage::from_pixel(800, 1000, image::Rgba([30, 60, 90, 255]))
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("inline image draw: png fixture must encode");
    file.to_str().expect("utf8 path").replace('\\', "/")
}

fn message_with_image(source: &str) -> TuiRenderUnit {
    // 图片在最前、后续填充行用于滚动；正文超过 120 字符，避免走 brief 收窄宽度。
    bubble(format!(
        "![a]({source})\n\n{}",
        "filler line for scrolling\n\n".repeat(12)
    ))
}

fn request_image(source: &str, cols: u16, area_height: u16) -> bool {
    crate::kit::image_view::request_until_ready(
        crate::kit::image_view::ImageSource::File(source),
        single_budget(cols, area_height),
        std::time::Duration::from_secs(5),
    )
}

#[test]
fn placement_covers_encoded_rows_and_moves_with_scroll() {
    let dir = tempfile::tempdir().expect("inline image draw: tempdir must exist");
    let source = red_png(&dir);
    let width = 80u16;
    let height = 14u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(
        request_image(&source, cols, height),
        "图片缓存应在布局前就绪"
    );

    let mut harness = Harness::new(message_with_image(&source), width, height);
    let index = harness.layout(0, usize::from(height));
    let inline = {
        let slot = &harness.caches[0];
        let info = slot
            .entry
            .artifacts
            .image_lines
            .iter()
            .find(|info| info.inline.is_some())
            .expect("图片段应产出内联放置");
        let placement = info.inline.as_ref().expect("inline");
        let entry = slot.wrap_map.get(info.logical_idx).expect("wrap entry");
        (info.logical_idx, entry.visual_start, placement.rows)
    };
    assert!(inline.2 >= 1, "图片至少占 1 行");

    let placements = {
        let slot_start = index.slot_visual_start(0).unwrap_or(0);
        let out = collect(&harness.caches, &index, 0, height);
        assert_eq!(out.len(), 1, "完整可见时应产生一处放置");
        assert_eq!(
            out[0].vis_row,
            slot_start + inline.1,
            "放置行 = 占位首行的绝对视觉行"
        );
        assert_eq!(usize::from(out[0].rows), usize::from(inline.2));
        out
    };

    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    draw_placements(&mut buf, area, 0, &placements);
    assert!(has_escape(&buf), "应写入终端图片协议转义");
    assert!(!has_halfblock(&buf), "不得退化为半块字符");
    let x = placements[0].x;
    let y = u16::try_from(placements[0].vis_row).expect("row fits u16");
    assert!(
        buf[(x, y)].symbol().contains('_'),
        "图片应从正文列开始写入协议串"
    );

    // 滚动使图片完全离开视口：新帧不再产生放置，缓冲区里也没有残留转义。
    let scrolled = inline.1 + usize::from(inline.2);
    let index = harness.layout(scrolled, usize::from(height));
    let out = collect(&harness.caches, &index, scrolled, height);
    assert!(out.is_empty(), "滚出视口后不应再绘制图片");
    let mut next = Buffer::empty(area);
    draw_placements(&mut next, area, scrolled, &out);
    assert!(!has_escape(&next), "滚出后当帧不得残留图片转义");
}

/// 部分可见：保留放置并按可见行裁切，而不是整图跳过。
#[test]
fn partially_visible_image_draws_visible_clip() {
    let dir = tempfile::tempdir().expect("inline image draw: tempdir must exist");
    let source = red_png(&dir);
    let width = 80u16;
    let height = 12u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(request_image(&source, cols, height));

    let mut harness = Harness::new(message_with_image(&source), width, height);
    let _ = harness.layout(0, usize::from(height));
    let image_start = {
        let slot = &harness.caches[0];
        let info = slot
            .entry
            .artifacts
            .image_lines
            .iter()
            .find(|info| info.inline.is_some())
            .expect("inline placement");
        let entry = slot.wrap_map.get(info.logical_idx).expect("wrap entry");
        entry.visual_start
    };
    // 首行滚出视口：整图不再完整可见，但仍应绘制剩余可见行。
    let scrolled = image_start + 1;
    let index = harness.layout(scrolled, usize::from(height));
    let out = collect(&harness.caches, &index, scrolled, height);
    assert_eq!(out.len(), 1, "部分可见图片应保留放置并裁切绘制");

    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    draw_placements(&mut buf, area, scrolled, &out);
    assert!(has_escape(&buf), "可见片段应写入协议转义");
    assert!(
        buf[(out[0].x, 0)].symbol().contains('\u{1b}'),
        "片段从视口首行开始绘制（跳过已滚出的编码行），实际 {:?}",
        buf[(out[0].x, 0)].symbol()
    );
    assert!(!has_halfblock(&buf), "不得退化为半块字符");
}

/// 区域临时缩到图片首行 + 1 行：只画落在区域内的那一片，不放弃整图。
#[test]
fn shrunken_area_draws_visible_clip() {
    let dir = tempfile::tempdir().expect("inline image draw: tempdir must exist");
    let source = red_png(&dir);
    let width = 80u16;
    let height = 12u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(request_image(&source, cols, height));

    let mut harness = Harness::new(message_with_image(&source), width, height);
    let index = harness.layout(0, usize::from(height));
    let placements = collect(&harness.caches, &index, 0, height);
    assert_eq!(placements.len(), 1);

    let vis_row = u16::try_from(placements[0].vis_row).expect("row fits u16");
    let short = Rect::new(0, 0, width, vis_row.saturating_add(1));
    let mut buf = Buffer::empty(short);
    draw_placements(&mut buf, short, 0, &placements);
    assert!(has_escape(&buf), "区域缩小当帧应绘制可见片段");
    assert!(!has_halfblock(&buf), "不得退化为半块字符");
}

/// 组件级回归：挂载 MessageArea 后，最终 Buffer 里出现终端协议转义而不是
/// 半块字符——确认 hook 在 Paragraph 之后绘制，且没有被文字覆盖。
#[test]
#[serial_test::serial]
fn mounted_message_area_paints_kitty_escape() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("inline image draw: tempdir must exist");
    let source = red_png(&dir);
    let grid = GridSpec::grid_for(80);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(crate::kit::image_view::request_until_ready(
        crate::kit::image_view::ImageSource::File(&source),
        single_budget(cols, 30),
        std::time::Duration::from_secs(5)
    ));

    let previous_session = crate::kit::atoms::ACTIVE_SESSION_ID.state().read().clone();
    let previous_vms = crate::kit::atoms::VIEW_MODELS.state().read().clone();
    *crate::kit::atoms::ACTIVE_SESSION_ID.state().write() = "inline-image".to_string();
    // 消息整体短于视口（自动跟随底部时图片首行仍在屏内）；正文 >120 字符避开 brief。
    let short = bubble(format!("![a]({source})\n\n{}", "x".repeat(140)));
    *crate::kit::atoms::VIEW_MODELS.state().write() = ViewModelsSnapshot {
        generation: 1,
        items: vec![short].into(),
    };

    let buffer = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(super::MessageArea(grid: grid)),
        80,
        30,
        2,
    );
    assert!(
        has_escape(&buffer),
        "挂载后的消息区 Buffer 应包含 Kitty 协议转义"
    );
    assert!(!has_halfblock(&buffer), "消息区图片不得退化为半块字符");

    *crate::kit::atoms::ACTIVE_SESSION_ID.state().write() = previous_session;
    *crate::kit::atoms::VIEW_MODELS.state().write() = previous_vms;
}

/// 完成帧命中绑定稳定条目身份、图片位置、图源与**实际绘制矩形**。
#[test]
fn final_frame_hits_bind_entry_identity_and_drawn_rect() {
    let dir = tempfile::tempdir().expect("inline image draw: tempdir must exist");
    let source = red_png(&dir);
    let width = 80u16;
    let height = 14u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(request_image(&source, cols, height));

    let mut harness = Harness::new(message_with_image(&source), width, height);
    let index = harness.layout(0, usize::from(height));
    let placements = collect(&harness.caches, &index, 0, height);
    assert_eq!(placements.len(), 1);
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let hits = draw_placements(&mut buf, area, 0, &placements);
    assert_eq!(hits.len(), 1, "完整可见图片产生一处命中");
    let hit = &hits[0];
    let cache = &harness.caches[0];
    assert_eq!(hit.slot_index, 0);
    assert_eq!(hit.vm_hash, cache.content_hash);
    let info = cache
        .entry
        .artifacts
        .image_lines
        .iter()
        .find(|info| info.inline.is_some())
        .expect("inline placement");
    assert_eq!(hit.image_ordinal, info.image_ordinal);
    assert_eq!(hit.source, ViewerSourceId::File(source.clone()));
    assert!(!hit.label);
    let draw = &placements[0];
    assert_eq!(
        hit.rect,
        Rect::new(
            draw.x,
            u16::try_from(draw.vis_row).expect("row fits u16"),
            draw.cols,
            draw.rows,
        ),
        "命中矩形 = 完成帧实际绘制矩形"
    );
}

/// 横向越界不再跳过整图：画可读标签、无协议转义，并保留打开动作的命中区。
#[test]
fn horizontal_overflow_draws_label_and_keeps_open_hit() {
    let dir = tempfile::tempdir().expect("inline image draw: tempdir must exist");
    let source = wide_png(&dir);
    let width = 80u16;
    let height = 14u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(request_image(&source, cols, height));

    let mut harness = Harness::new(message_with_image(&source), width, height);
    let index = harness.layout(0, usize::from(height));
    let placements = collect(&harness.caches, &index, 0, height);
    assert_eq!(placements.len(), 1);
    let draw = &placements[0];
    assert!(draw.cols > 20, "宽横图夹具应有足够编码宽度：{}", draw.cols);
    // 可见列只到图片中段：横向越界，纵向仍完整。
    let narrow = Rect::new(0, 0, draw.x.saturating_add(draw.cols / 2), height);
    assert!(narrow.width > draw.x, "夹具需要至少露出图片左半部分");

    let full_area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(full_area);
    let hits = draw_placements(&mut buf, narrow, 0, &placements);
    assert_eq!(hits.len(), 1, "横向越界仍产生打开动作命中区");
    let hit = &hits[0];
    assert!(hit.label, "协议无法安全横向裁切时改用标签");
    assert!(
        hit.rect.width < draw.cols,
        "命中区是可见交集：{} < {}",
        hit.rect.width,
        draw.cols
    );
    assert!(!has_escape(&buf), "横向越界不得写入整图协议转义");
    assert!(!has_halfblock(&buf), "不得退化为半块字符");
    let label = row_text(&buf, hit.rect.y);
    assert!(
        label.contains("wider"),
        "可见区域应显示可读状态标签：{label:?}"
    );
}

/// 组件级链路：完成帧绘制 → Down 命中登记 → Up 结算 → 请求槽。
///
/// ratatui-kit 没有公开的事件 dispatch 入口（`Tree` 不对外），这里按生产顺序
/// 直接驱动同一组函数（`draw_placements` → `press_at` → `release_at` →
/// `capture_restore` → `request_open`）；hook 注册的闭包只做状态读写和这些调用。
#[test]
#[serial_test::serial]
fn drawn_hit_flows_through_press_release_into_open_request() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    crate::kit::image_view::release_all_uploads();
    crate::kit::image_viewer_host::VIEWER_OPEN_REQUEST.set(None);

    let dir = tempfile::tempdir().expect("inline image draw: tempdir must exist");
    let source = red_png(&dir);
    let width = 80u16;
    let height = 14u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(request_image(&source, cols, height));

    let mut harness = Harness::new(message_with_image(&source), width, height);
    let index = harness.layout(0, usize::from(height));
    let placements = collect(&harness.caches, &index, 0, height);
    assert_eq!(placements.len(), 1);
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let hits = draw_placements(&mut buf, area, 0, &placements);
    let hit = hits.first().expect("完成帧命中").clone();
    let point = (hit.rect.x, hit.rect.y);

    let press = super::inline_image_hit::press_at(&hits, point.0, point.1, 1, area, 0)
        .expect("Down 应登记按压");
    let target = super::inline_image_hit::release_at(
        Some(&press),
        &hits,
        point.0,
        point.1,
        super::inline_image_hit::ReleaseContext {
            session: 1,
            area,
            scroll_y: 0,
            occluded: false,
        },
    )
    .expect("同一目标松手应打开");

    let restore = super::inline_image_hit::capture_restore(&harness.caches, 0, false, None);
    crate::kit::image_viewer_host::request_open(target.source.clone(), restore);

    let request = crate::kit::image_viewer_host::VIEWER_OPEN_REQUEST
        .state()
        .read()
        .clone()
        .expect("请求槽应写入打开请求");
    assert_eq!(request.source, ViewerSourceId::File(source.clone()));
    assert_eq!(
        request.restore.anchor.as_ref().map(|a| a.entry.clone()),
        Some(format!("0:{}", harness.caches[0].content_hash)),
        "请求携带打开前的阅读锚点"
    );
    crate::kit::image_viewer_host::VIEWER_OPEN_REQUEST.set(None);
}

/// 用户气泡本地 Markdown 图耗尽多图合计预算（`rows_left == 0`）：
/// 第 6 张回退原文、不产生放置与命中（与上传附件是不同代码路径）。
#[test]
#[serial_test::serial]
fn user_markdown_image_exhausted_budget_stays_raw_and_unclickable() {
    let dir = tempfile::tempdir().expect("inline image draw: tempdir must exist");
    let width = 80u16;
    let height = 20u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    let files: Vec<String> = (0..6)
        .map(|index| tall_png(&dir, &format!("g{index}.png")))
        .collect();
    for file in &files {
        assert!(
            request_image(file, cols, height),
            "图片缓存应在布局前就绪：{file}"
        );
    }
    let text = files
        .iter()
        .map(|file| format!("![g]({file})"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut harness = Harness::new(
        TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text)),
        width,
        height,
    );
    let index = harness.layout(0, usize::from(height));
    {
        let slot = &harness.caches[0];
        assert_eq!(
            slot.entry.artifacts.image_lines.len(),
            5,
            "1 张像素 + 4 张标签"
        );
        let used: u16 = slot
            .entry
            .artifacts
            .image_lines
            .iter()
            .map(|info| info.inline.as_ref().map_or(0, |placement| placement.rows))
            .sum();
        assert_eq!(
            used,
            crate::kit::inline_image::group_image_rows(height),
            "1 张像素（8 行）+ 4 张标签（各 1 行）用尽多图合计预算"
        );
        assert_eq!(
            super::transcript_action::action_sequence(0, slot).len(),
            5,
            "回退原文不进动作序列"
        );
        let lines = slot.lines.as_ref().expect("slot lines");
        let rendered: String = (0..lines.len())
            .filter_map(|logical| lines.get(logical))
            .flat_map(|line| line.spans.iter())
            .map(|span| span.content.as_ref())
            .collect();
        assert!(
            rendered.contains(&files[5]),
            "第 6 张应回退原文（图源路径可见，而不是标签）：\n{rendered}"
        );
    }

    let placements = collect(&harness.caches, &index, 0, height);
    assert_eq!(placements.len(), 5, "只有前 5 张有绘制放置");
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let hits = draw_placements(&mut buf, area, 0, &placements);
    assert_eq!(hits.len(), 5, "只有前 5 张有命中区");
    assert!(
        hits.iter()
            .all(|hit| hit.source != ViewerSourceId::File(files[5].clone())),
        "预算耗尽的第 6 张不可点"
    );
}
