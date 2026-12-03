//! 图片完成后的重排边界：只在可见消息的实际尺寸/展示状态变化时重建，
//! 并在旧布局仍在位时捕获阅读锚点，保证下一段正文不随图片长高而移动。

use std::sync::Arc;

use super::grid::GridSpec;
use super::selection::SlotIndex;
use super::transcript::Transcript;
use super::vm_cache_slot::VmCacheSlot;
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::entry_render_cache::{EntryRenderContext, EntrySurface};
use crate::kit::inline_image::single_budget;
use crate::kit::tui_render_unit::{
    TuiAssistantBubble, TuiRenderUnit, TuiUserBubble, UserAttachment,
};
use peri_theme::atoms::THEME_ATOM;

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

struct Harness {
    snapshot: ViewModelsSnapshot,
    transcript: Transcript,
    caches: Vec<VmCacheSlot>,
    grid: GridSpec,
    context: EntryRenderContext,
    height: u16,
}

impl Harness {
    fn new(vm: TuiRenderUnit, width: u16, height: u16) -> Self {
        let grid = GridSpec::grid_for(width);
        assert!(
            grid.content_width() <= 100,
            "测试网格必须使用 100 列以内的内容区"
        );
        Self {
            snapshot: ViewModelsSnapshot {
                generation: 1,
                items: vec![vm].into(),
            },
            transcript: Transcript::default(),
            caches: Vec::new(),
            grid,
            context: context(height),
            height,
        }
    }

    fn prepare(&mut self, scroll_y: usize) -> Arc<SlotIndex> {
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
            usize::from(self.height),
            false,
        )
    }

    fn slot_start(&self, index: &SlotIndex) -> usize {
        index.slot_visual_start(0).unwrap_or(0)
    }

    /// 槽内包含 `needle` 的逻辑行 → 绝对视觉行。
    fn visual_row_of(&self, index: &SlotIndex, needle: &str) -> usize {
        let cache = &self.caches[0];
        let lines = cache.lines.as_ref().expect("slot 已渲染");
        for logical in 0..cache.wrap_map.len() {
            let Some(line) = lines.line(logical) else {
                continue;
            };
            let text: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            if text.contains(needle) {
                let local = cache.wrap_map[logical].visual_start;
                return self.slot_start(index) + local;
            }
        }
        panic!("未找到包含 {needle:?} 的渲染行");
    }

    fn text_at(&self, index: &SlotIndex, visual: usize) -> String {
        let lookup = index.visual_lookup(visual).expect("视觉行在索引内");
        let cache = &self.caches[lookup.slot_index];
        let lines = cache.lines.as_ref().expect("slot 已渲染");
        lines
            .line(lookup.local_logical)
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn png(path: &std::path::Path, width: u32, height: u32) {
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba([30, 120, 200, 255]));
    image
        .save_with_format(path, image::ImageFormat::Png)
        .expect("image reflow: png fixture must encode");
}

fn source_text(path: &std::path::Path) -> String {
    path.to_str().expect("utf8 path").replace('\\', "/")
}

fn message(source: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: format!("![a]({source})\n\nnext paragraph line A\nnext paragraph line B"),
            reasoning: None,
            message_id: Some("image-reflow".to_string()),
            content_hash: 9,
        }
        .into(),
    )
}

#[test]
#[serial_test::serial]
fn image_ready_keeps_next_paragraph_at_its_reading_position() {
    let dir = tempfile::tempdir().expect("image reflow: tempdir must exist");
    let file = dir.path().join("tall.png");
    png(&file, 800, 600);
    let source = source_text(&file);
    let width = 80u16;
    let height = 30u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.process_content_width()).expect("process width fits u16");
    let budget = single_budget(cols, height);

    let mut harness = Harness::new(message(&source), width, height);
    // 首次布局：图片尚未编码，正文按降级标签占位。
    let index = harness.prepare(0);
    let target = harness.visual_row_of(&index, "next paragraph line A");
    assert!(
        harness
            .text_at(&index, target)
            .contains("next paragraph line A"),
        "锚点初始落在下一段"
    );
    // 固定在下一段顶部，再让图片完成。
    let _ = harness.prepare(target);
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(&source),
            budget,
            std::time::Duration::from_secs(10),
        ),
        "图片应能编码就绪"
    );

    let index = harness.prepare(target);
    let relocation = harness
        .transcript
        .take_reflow_relocation()
        .expect("图片长高后必须产生阅读锚点重定位");
    assert_eq!(relocation.from_offset, target, "记录的是旧布局上的阅读位置");
    assert!(
        relocation.target_offset > target,
        "下一段应随图片长高整体下移：from={target} to={}",
        relocation.target_offset
    );
    let new_scroll = relocation
        .target_for(false, target)
        .expect("浏览态应落到新偏移");
    assert_eq!(
        harness.text_at(&index, new_scroll),
        harness.text_at(&index, relocation.target_offset),
        "新偏移处仍是原正文段落"
    );
    assert!(
        harness
            .text_at(&index, new_scroll)
            .contains("next paragraph line A"),
        "阅读位置保持在下一段，实际 {:?}",
        harness.text_at(&index, new_scroll)
    );
}

#[test]
#[serial_test::serial]
fn unrelated_image_completion_does_not_reflow_image_message() {
    let dir = tempfile::tempdir().expect("image reflow: tempdir must exist");
    let file = dir.path().join("tall.png");
    png(&file, 800, 600);
    let source = source_text(&file);
    let width = 80u16;
    let height = 30u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.process_content_width()).expect("process width fits u16");
    let budget = single_budget(cols, height);

    let mut harness = Harness::new(message(&source), width, height);
    let _ = harness.prepare(0);
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(&source),
            budget,
            std::time::Duration::from_secs(10),
        ),
        "图片应能编码就绪"
    );
    let index = harness.prepare(0);
    let target = harness.visual_row_of(&index, "next paragraph line A");
    let _ = harness.prepare(target);
    // 让消息布局稳定（图片已 Ready，签名一致）。
    let _ = harness.prepare(target);
    assert!(
        harness.transcript.take_reflow_relocation().is_none(),
        "稳定后不应重复重排"
    );

    // 另一张完全无关的图片完成：revision 前进，但本条消息的图片签名不变。
    let other = dir.path().join("other.png");
    png(&other, 120, 80);
    let other_source = source_text(&other);
    assert!(crate::kit::image_view::request_until_ready(
        crate::kit::image_view::ImageSource::File(&other_source),
        budget,
        std::time::Duration::from_secs(10),
    ));
    let _ = harness.prepare(target);
    assert!(
        harness.transcript.take_reflow_relocation().is_none(),
        "无关图片完成不得重排本条消息"
    );
}

/// 上传附件 pending → ready：附件记录行不是图片占位，阅读位置不得漂到图片内部。
///
/// 回归点：未就绪时把 meta 记录行当作图片范围（1 行）会让 `Image{row 0}` 在图片
/// 长高后映射到图片首行；锚点改为 0 行占位后，同一记录行仍是 `AfterImage{distance 0}`。
#[test]
#[serial_test::serial]
fn user_attachment_pending_to_ready_keeps_record_row_at_top() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    crate::kit::image_view::release_all_uploads();
    let width = 80u16;
    let height = 20u16;
    let grid = GridSpec::grid_for(width);
    let cols = u16::try_from(grid.content_width()).expect("content width fits u16");

    use base64::Engine as _;
    let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        800,
        600,
        image::Rgba([30, 120, 200, 255]),
    ));
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )
    .expect("png fixture");
    let payload = base64::engine::general_purpose::STANDARD.encode(bytes);
    let attachment = UserAttachment::from_base64_payload(&payload, "image/png");
    let id = attachment.upload_id();
    crate::kit::image_view::retain_upload(id, std::sync::Arc::from(payload.as_str()));

    let vm = TuiRenderUnit::TuiUserBubble(TuiUserBubble::with_attachments(
        "look at this".into(),
        vec![attachment],
    ));
    let mut harness = Harness::new(vm, width, height);
    // 第一帧：图片尚未编码，只有附件记录行。
    let index = harness.prepare(0);
    let record_row = harness.visual_row_of(&index, "[Image] Image 1");
    let _ = harness.prepare(record_row);
    assert!(
        harness.transcript.take_reflow_relocation().is_none(),
        "未就绪时布局稳定，不应重排"
    );

    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::Uploaded(id),
            single_budget(cols, height),
            std::time::Duration::from_secs(10),
        ),
        "附件图片应能编码就绪"
    );
    let index = harness.prepare(record_row);
    let relocation = harness
        .transcript
        .take_reflow_relocation()
        .expect("图片就绪后必须产生阅读锚点重定位");
    assert_eq!(relocation.from_offset, record_row);
    let new_scroll = relocation
        .target_for(false, record_row)
        .expect("浏览态应落到新偏移");
    assert!(
        harness
            .text_at(&index, new_scroll)
            .contains("[Image] Image 1"),
        "顶行仍是附件记录行（不漂到图片内部），实际 {:?}",
        harness.text_at(&index, new_scroll)
    );

    // 图片确实画在记录行之前，证明断言不是「图片没长高」的巧合。
    let cache = &harness.caches[0];
    let image = cache
        .entry
        .artifacts
        .image_lines
        .iter()
        .find_map(|info| info.inline.as_ref())
        .expect("图片像素放置");
    assert!(image.rows > 1);
    assert!(
        harness.slot_start(&index) + image.rows as usize <= new_scroll,
        "记录行在图片之后"
    );
}
