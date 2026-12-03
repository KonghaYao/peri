//! 内联图片的键盘动作序列、可点击标签与打开请求。
//!
//! 保护点：
//! - Tab 动作序列按文档顺序包含 Mermaid「查看图」与内联图片（含等待编码/
//!   超预算的可读标签），同一逻辑行上 Mermaid 优先；
//! - 聚焦图片后 Enter 走与鼠标同一份 `capture_restore` + `request_open`，
//!   请求槽带正确图源、阅读锚点与跟随/焦点；非图片动作不消费；
//! - 有源但超预算的用户附件与编码中的工具图片保留 1 行可点击标签，
//!   完成帧命中标 `label = true`、矩形为实际绘制行。

use std::sync::Arc;

use super::grid::GridSpec;
use super::inline_image_draw::{collect, draw_placements_selected};
use super::selection::SlotIndex;
use super::transcript::Transcript;
use super::transcript_action::{
    ImageActionKey, TranscriptAction, action_sequence, cycle_action, open_selected_image,
};
use super::vm_cache_slot::VmCacheSlot;
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::entry_render_cache::{EntryRenderContext, EntrySurface};
use crate::kit::image_view::{self, ImageSource, UploadId};
use crate::kit::image_viewer::ViewerSourceId;
use crate::kit::image_viewer::model::ViewerFollow;
use crate::kit::image_viewer_host::{VIEWER_OPEN_REQUEST, ViewerOpenRequest};
use crate::kit::inline_image;
use crate::kit::markdown::{
    FenceClose, FenceKind, MermaidFence, MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef,
};
use crate::kit::message_area::render::{self, ImageLineInfo, InlineImagePlacement};
use crate::kit::tui_render_unit::{
    TuiAssistantBubble, TuiRenderUnit, TuiToolCard, TuiToolPresentation, TuiUserBubble,
    UserAttachment,
};
use peri_theme::atoms::THEME_ATOM;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 20;

fn init() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    crate::kit::image_view::release_all_uploads();
    VIEWER_OPEN_REQUEST.set(None);
}

fn context(area_height: u16) -> EntryRenderContext {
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
}

impl Harness {
    fn new(vm: TuiRenderUnit) -> Self {
        Self {
            snapshot: ViewModelsSnapshot {
                generation: 1,
                items: vec![vm].into(),
            },
            transcript: Transcript::default(),
            caches: Vec::new(),
            grid: GridSpec::grid_for(WIDTH),
            context: context(HEIGHT),
        }
    }

    fn layout(&mut self, scroll_y: usize) -> Arc<SlotIndex> {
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
            usize::from(HEIGHT),
            false,
        );
        self.transcript.warm_visible(
            &self.snapshot,
            &mut self.caches,
            scroll_y,
            usize::from(HEIGHT),
        )
    }
}

fn png_base64(width: u32, height: u32) -> String {
    use base64::Engine as _;
    let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        width,
        height,
        image::Rgba([90, 40, 200, 255]),
    ));
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )
    .expect("label fixtures must encode");
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn retained_png(width: u32, height: u32) -> (String, UploadId) {
    let payload = png_base64(width, height);
    let id = UploadId::from_payload(&payload, "image/png");
    image_view::retain_upload(id, Arc::from(payload.as_str()));
    (payload, id)
}

fn content_cols() -> u16 {
    u16::try_from(GridSpec::grid_for(WIDTH).content_width()).expect("content width fits u16")
}

/// 短回复走过程带（`is_brief`），图片列宽与预算都用过程区内容宽度。
fn process_cols() -> u16 {
    u16::try_from(GridSpec::grid_for(WIDTH).process_content_width())
        .expect("process width fits u16")
}

/// 请求与渲染共用同一行预算（`HEIGHT` 由 Harness 写入渲染上下文）。
fn request_ready(source: ImageSource<'_>, cols: u16) -> bool {
    image_view::request_until_ready(
        source,
        inline_image::single_budget(cols, HEIGHT),
        std::time::Duration::from_secs(5),
    )
}

fn image_bubble(source: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: format!("![a]({source})\n\nnext paragraph line A"),
            reasoning: None,
            message_id: Some("inline-image-action".to_string()),
            content_hash: 11,
        }
        .into(),
    )
}

fn fence_key(name: &str, open_start: usize) -> MermaidFenceKey {
    MermaidFenceKey {
        message: MermaidMessageIdentity {
            session_id: "session".to_string(),
            message: MermaidMessageRef::Persistent(name.to_string()),
        },
        open_start,
    }
}

fn fence_span(
    name: &str,
    open_start: usize,
    start: usize,
    end: usize,
) -> crate::kit::mermaid::FenceSpan {
    crate::kit::mermaid::FenceSpan {
        key: fence_key(name, open_start),
        fence: Arc::new(MermaidFence {
            kind: FenceKind::Backtick,
            marker_len: 3,
            language: "mermaid".to_string(),
            info: "mermaid".to_string(),
            open_start,
            body_start: 0,
            body_end: 0,
            end: 0,
            close: FenceClose::Closed,
            opener_confirmed: true,
            opening_line: "```mermaid".to_string(),
            raw: String::new(),
            source: "graph TD\nA-->B".to_string(),
        }),
        width: 80,
        frozen: true,
        logical: start..end,
        layout_bytes: 0,
        prefix: 4,
        h_view: None,
    }
}

fn label_info(
    logical_idx: usize,
    image_ordinal: usize,
    text: &str,
    source: ViewerSourceId,
) -> ImageLineInfo {
    ImageLineInfo {
        logical_idx,
        image_ordinal,
        path: String::new(),
        managed: false,
        size_text: String::new(),
        inline: Some(InlineImagePlacement::status_label(
            60,
            4,
            text.to_string(),
            source,
        )),
    }
}

#[test]
#[serial_test::serial]
fn action_sequence_orders_mermaid_and_images_by_document_line() {
    init();
    let mut cache = VmCacheSlot {
        content_hash: 7,
        visual_rows: 30,
        ..VmCacheSlot::default()
    };
    // @image meta 行（inline = None）走系统打开，不进动作序列。
    cache.entry.artifacts.image_lines = vec![
        ImageLineInfo {
            logical_idx: 1,
            image_ordinal: 0,
            path: "a.png".to_string(),
            managed: false,
            size_text: "1 KB".to_string(),
            inline: None,
        },
        label_info(
            4,
            1,
            "label",
            ViewerSourceId::File("/tmp/a.png".to_string()),
        ),
        label_info(
            12,
            2,
            "label",
            ViewerSourceId::File("/tmp/b.png".to_string()),
        ),
    ];
    cache.entry.artifacts.mermaid_fences = vec![fence_span("m", 10, 8, 10)];

    let key = |ordinal| {
        TranscriptAction::Image(ImageActionKey {
            slot_index: 0,
            vm_hash: 7,
            ordinal,
        })
    };
    assert_eq!(
        action_sequence(0, &cache),
        vec![key(1), TranscriptAction::Mermaid(0), key(2)],
        "按逻辑行排序，meta 行不参与"
    );

    let sequence = action_sequence(0, &cache);
    assert_eq!(
        cycle_action(&sequence, None),
        Some(key(1)),
        "首次 Tab 选中第一项"
    );
    assert_eq!(
        cycle_action(&sequence, Some(key(1))),
        Some(TranscriptAction::Mermaid(0))
    );
    assert_eq!(
        cycle_action(&sequence, Some(key(2))),
        Some(key(1)),
        "末项之后回绕到首项（循环语义，与 Mermaid Tab 一致）"
    );
    assert_eq!(cycle_action::<TranscriptAction>(&[], None), None);
}

#[test]
#[serial_test::serial]
fn selected_image_enter_opens_viewer_with_source_and_restore() {
    init();
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("pick.png");
    image::RgbaImage::from_pixel(320, 240, image::Rgba([20, 140, 60, 255]))
        .save(&file)
        .expect("png fixture");
    let source = file.to_str().expect("utf8").replace('\\', "/");
    assert!(request_ready(ImageSource::File(&source), process_cols()));

    let mut harness = Harness::new(image_bubble(&source));
    let index = harness.layout(0);
    let cache = &harness.caches[0];
    let sequence = action_sequence(0, cache);
    assert_eq!(
        sequence,
        vec![TranscriptAction::Image(ImageActionKey {
            slot_index: 0,
            vm_hash: cache.content_hash,
            ordinal: 0,
        })],
        "只有一张内联图"
    );

    let action = cycle_action(&sequence, None).expect("Tab 应选中图片");

    // 非图片动作 / 越界序号 / 空 cache 都不写请求（Enter 交回折叠/提交语义）。
    assert!(!open_selected_image(0, action, &[], 0, false, None));
    assert!(!open_selected_image(
        9,
        action,
        &harness.caches,
        0,
        false,
        None
    ));
    assert!(!open_selected_image(
        0,
        TranscriptAction::Mermaid(0),
        &harness.caches,
        0,
        false,
        None
    ));
    assert!(VIEWER_OPEN_REQUEST.state().read().is_none());

    assert!(
        open_selected_image(0, action, &harness.caches, 0, false, None),
        "Enter 应打开选中的内联图片"
    );
    let request: ViewerOpenRequest = VIEWER_OPEN_REQUEST
        .state()
        .read()
        .clone()
        .expect("请求槽应写入打开请求");
    assert_eq!(request.source, ViewerSourceId::File(source.clone()));
    assert_eq!(request.restore.follow, ViewerFollow::BrowseHistory);
    assert_eq!(
        request.restore.anchor.as_ref().map(|a| a.entry.clone()),
        Some(format!("0:{}", cache.content_hash)),
        "阅读锚点绑定顶部条目身份"
    );
    assert_eq!(request.restore.anchor.as_ref().map(|a| a.row), Some(0));
    assert!(request.restore.input_focus, "无条目焦点时输入区持有焦点");
    assert_eq!(request.restore.focused_entry, None);
    // 图片在 slot 内第 0 视觉段；索引存在即可恢复。
    assert!(index.slot_visual_start(0).is_some());
}

#[test]
#[serial_test::serial]
fn over_budget_attachment_draws_clickable_label_and_hit() {
    init();
    // 两张 800×1000 竖图：单图行预算按 18 行计，第一张吃掉 18 行，
    // 多图预算 24 行只剩 6 行 → 第二张只能显示 1 行可点击标签。
    let (payload, _) = retained_png(800, 1000);
    let attachment = UserAttachment::from_base64_payload(&payload, "image/png");
    let id = attachment.upload_id();
    assert!(request_ready(ImageSource::Uploaded(id), content_cols()));

    let vm = TuiRenderUnit::TuiUserBubble(TuiUserBubble::with_attachments(
        "two shots".into(),
        vec![attachment, attachment],
    ));
    let mut harness = Harness::new(vm);
    let index = harness.layout(0);
    let cache = &harness.caches[0];
    assert_eq!(
        cache.entry.artifacts.image_lines.len(),
        2,
        "两张图都有放置信息"
    );
    let first = cache.entry.artifacts.image_lines[0]
        .inline
        .as_ref()
        .expect("第一张像素放置");
    assert!(first.rows > 1 && first.image.is_some());
    let second = cache.entry.artifacts.image_lines[1]
        .inline
        .as_ref()
        .expect("第二张标签放置");
    assert_eq!(second.rows, 1, "超预算标签只占 1 行");
    assert!(second.image.is_none(), "标签没有像素帧");
    assert!(
        second
            .label
            .as_deref()
            .is_some_and(|text| text.contains("row budget")),
        "标签文案应可读：{:?}",
        second.label
    );
    assert_eq!(
        second.source,
        ViewerSourceId::Uploaded(id),
        "标签仍绑定图源（可打开查看器）"
    );

    // 绘制：标签行画可读文案、无协议转义，命中标 label=true。
    let draws = collect(&harness.caches, &index, 0, HEIGHT);
    assert_eq!(draws.len(), 2);
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut buf = Buffer::empty(area);
    let hits = draw_placements_selected(&mut buf, area, 0, &draws, None);
    assert_eq!(hits.len(), 2);
    let label_hit = hits
        .iter()
        .find(|hit| hit.label)
        .expect("超预算标签应产生带 label 的命中");
    assert_eq!(label_hit.rect.height, 1);
    assert_eq!(label_hit.source, ViewerSourceId::Uploaded(id));
    let row: String = (label_hit.rect.x..label_hit.rect.right())
        .map(|x| buf[(x, label_hit.rect.y)].symbol().to_string())
        .collect();
    assert!(row.contains("row budget"), "标签行文案：{row:?}");
    assert!(!row.contains('\u{1b}'), "标签行不得写入像素协议转义");

    // 键盘动作序列同样可聚焦/打开这张标签：Enter 请求槽指向同一上传图源。
    let sequence = action_sequence(0, cache);
    let second = TranscriptAction::Image(ImageActionKey {
        slot_index: 0,
        vm_hash: cache.content_hash,
        ordinal: 1,
    });
    assert_eq!(
        sequence,
        vec![
            TranscriptAction::Image(ImageActionKey {
                slot_index: 0,
                vm_hash: cache.content_hash,
                ordinal: 0,
            }),
            second,
        ]
    );
    VIEWER_OPEN_REQUEST.set(None);
    assert!(open_selected_image(
        0,
        second,
        &harness.caches,
        0,
        false,
        None
    ));
    assert_eq!(
        VIEWER_OPEN_REQUEST
            .state()
            .read()
            .as_ref()
            .map(|request| request.source.clone()),
        Some(ViewerSourceId::Uploaded(id)),
        "超预算标签 Enter 打开同一查看器"
    );
}

#[test]
#[serial_test::serial]
fn encoding_tool_image_keeps_clickable_label() {
    init();
    // 渲染断言的是「有协议但尚未编码完成」：显式声明 Kitty 能力位。
    let _caps = crate::kit::terminal_caps::TestGraphicsCaps::set(
        crate::kit::terminal_caps::GraphicsProtocol::Kitty,
    );
    let (_, id) = retained_png(64, 64);
    let vm = TuiRenderUnit::TuiToolCard(TuiToolCard {
        tool_id: "tc-encoding".into(),
        tool_name: "Read".into(),
        input_summary: "shot.png".into(),
        output_summary: "Image read\n[image: image/png]".into(),
        is_error: false,
        is_running: false,
        running_duration_ms: None,
        completed_duration_ms: Some(12),
        diff: None,
        presentation: TuiToolPresentation::Generic,
        fold: crate::kit::tui_render_unit::FoldState::Collapsed,
        user_modified: false,
        images: vec![id],
        images_omitted: 0,
        content_hash: 0,
        tool_calls_count: 0,
    });
    let grid = GridSpec::grid_for(WIDTH);
    let (lines, _, _, image_lines) = render::vm_to_lines_cached(
        &vm,
        &grid,
        &mut crate::kit::markdown::MarkdownRenderCache::default(),
        false,
    );
    let text: String = lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect();
    assert!(
        text.contains("encoding"),
        "编码中应有可读标签而不是静默 0 行：{text:?}"
    );
    assert_eq!(image_lines.len(), 1);
    let placement = image_lines[0].inline.as_ref().expect("标签放置");
    assert_eq!(placement.rows, 1, "标签只占 1 行（完成后原位换像素）");
    assert!(placement.image.is_none());
    assert_eq!(placement.source, ViewerSourceId::Uploaded(id));
    assert!(
        placement
            .label
            .as_deref()
            .is_some_and(|text| text.contains("encoding")),
        "标签文案应说明编码中：{:?}",
        placement.label
    );
}

#[test]
#[serial_test::serial]
fn focus_marker_is_drawn_left_of_the_selected_image() {
    init();
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("focus.png");
    image::RgbaImage::from_pixel(160, 120, image::Rgba([200, 120, 20, 255]))
        .save(&file)
        .expect("png fixture");
    let source = file.to_str().expect("utf8").replace('\\', "/");
    assert!(request_ready(ImageSource::File(&source), process_cols()));

    let mut harness = Harness::new(image_bubble(&source));
    let index = harness.layout(0);
    let draws = collect(&harness.caches, &index, 0, HEIGHT);
    let draw = draws.first().expect("一张内联图");
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut buf = Buffer::empty(area);
    let key = ImageActionKey {
        slot_index: draw.slot_index,
        vm_hash: draw.vm_hash,
        ordinal: draw.image_ordinal,
    };
    let hits = draw_placements_selected(&mut buf, area, 0, &draws, Some(key));
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert!(
        hit.rect.x > 1,
        "焦点标记需要正文列左侧空格：x={}",
        hit.rect.x
    );
    assert_eq!(
        buf[(hit.rect.x - 1, hit.rect.y)].symbol(),
        "\u{25b8}",
        "选中图片首行左侧应画出焦点标记"
    );
}

// ── 稳定选择身份：前置图片由 pending 变 ready/failed 后仍指向同一张图 ──────────

/// 写一张实心 PNG 文件，返回可在 Markdown 里引用的路径。
fn png_file(dir: &tempfile::TempDir, name: &str, size: (u32, u32), color: [u8; 4]) -> String {
    let file = dir.path().join(name);
    image::RgbaImage::from_pixel(size.0, size.1, image::Rgba(color))
        .save(&file)
        .expect("png fixture");
    file.to_str().expect("utf8").replace('\\', "/")
}

/// 长回复（正文 ≥ 120 字符，走 content 区宽）：两行独占图片 + 尾部正文。
fn two_image_bubble(first: &str, second: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: format!(
                "![a]({first})\n\n![b]({second})\n\n{}",
                "tail paragraph keeps this a long reply. ".repeat(4)
            ),
            reasoning: None,
            message_id: Some("inline-image-identity".to_string()),
            content_hash: 23,
        }
        .into(),
    )
}

/// 选中第二张图后，前一张图由 pending 变 ready（插入一条放置、下标整体位移）：
/// Enter 仍打开被选中的那张；焦点标记跟随同一逻辑图片。
///
/// 原缺陷：选择存 `image_lines` 下标，前置图就绪后下标 1 指向了另一张图。
#[test]
#[serial_test::serial]
fn selection_identity_survives_previous_image_becoming_ready() {
    init();
    let dir = tempfile::tempdir().expect("tempdir");
    let a = png_file(&dir, "first.png", (800, 1000), [200, 40, 40, 255]);
    let b = png_file(&dir, "second.png", (800, 1000), [40, 40, 200, 255]);
    // 只有第二张就绪：第一张仍是 pending（渲染原文，没有放置信息）。
    assert!(request_ready(ImageSource::File(&b), content_cols()));

    let mut harness = Harness::new(two_image_bubble(&a, &b));
    harness.layout(0);
    let (selected, logical_before, vm_hash) = {
        let cache_before = &harness.caches[0];
        assert_eq!(
            cache_before.entry.artifacts.image_lines.len(),
            1,
            "pending 图片没有放置条目"
        );
        assert_eq!(
            cache_before.entry.artifacts.image_lines[0].image_ordinal, 1,
            "唯一可选的图是文档里的第二张（序号 1）"
        );
        let sequence = action_sequence(0, cache_before);
        let selected = cycle_action(&sequence, None).expect("Tab 选中第二张");
        (
            selected,
            cache_before.entry.artifacts.image_lines[0].logical_idx,
            cache_before.content_hash,
        )
    };

    // 第一张随后编码完成：重排插入序号 0 的放置，第二张的 logical_idx 与下标都位移。
    assert!(request_ready(ImageSource::File(&a), content_cols()));
    harness.layout(0);
    {
        let cache_after = &harness.caches[0];
        assert_eq!(
            cache_after.entry.artifacts.image_lines.len(),
            2,
            "第一张就绪后两条放置"
        );
        assert_eq!(
            cache_after.entry.artifacts.image_lines[0].image_ordinal, 0,
            "按下标取第 0 条现在是**另一张**图（原缺陷会打开它）"
        );
        assert!(
            cache_after.entry.artifacts.image_lines[1].logical_idx > logical_before,
            "前置图片就绪把后面的逻辑行整体推后"
        );
        assert!(
            action_sequence(0, cache_after).contains(&selected),
            "稳定身份在新布局里仍指向同一张图"
        );
    }

    // 绘制：焦点标记跟随同一逻辑图片（序号 1），不在第一张上。
    let index = harness.layout(0);
    let draws = collect(&harness.caches, &index, 0, HEIGHT);
    assert_eq!(draws.len(), 2);
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut buf = Buffer::empty(area);
    let key = ImageActionKey {
        slot_index: 0,
        vm_hash,
        ordinal: 1,
    };
    let hits = draw_placements_selected(&mut buf, area, 0, &draws, Some(key));
    assert_eq!(hits.len(), 2);
    let focused = hits
        .iter()
        .find(|hit| hit.image_ordinal == 1)
        .expect("第二张的命中");
    assert_eq!(
        buf[(focused.rect.x - 1, focused.rect.y)].symbol(),
        "\u{25b8}",
        "焦点标记应在第二张图首行左侧"
    );
    let first = hits
        .iter()
        .find(|hit| hit.image_ordinal == 0)
        .expect("第一张的命中");
    assert_ne!(
        buf[(first.rect.x - 1, first.rect.y)].symbol(),
        "\u{25b8}",
        "第一张不应出现焦点标记"
    );

    // Enter：打开的是被选中的第二张，不是同下标的第一张。
    VIEWER_OPEN_REQUEST.set(None);
    assert!(
        open_selected_image(0, selected, &harness.caches, 0, false, None),
        "选中身份仍可解析"
    );
    assert_eq!(
        VIEWER_OPEN_REQUEST
            .state()
            .read()
            .as_ref()
            .map(|request| request.source.clone()),
        Some(ViewerSourceId::File(b)),
        "Enter 打开的必须是被选中的第二张"
    );
}

/// 三张图的助手回复：中间一张失败时序号 1 不指向第三张（旧实现会打开它）。
fn three_image_bubble(first: &str, second: &str, third: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text: format!(
                "![a]({first})\n\n![b]({second})\n\n![c]({third})\n\n{}",
                "tail paragraph keeps this a long reply. ".repeat(4)
            ),
            reasoning: None,
            message_id: Some("inline-image-three".to_string()),
            content_hash: 31,
        }
        .into(),
    )
}

/// 选中项失效（载荷/文件变成失败态）后：Enter 不打开同序号的其他图片。
///
/// 三张图、中间 B 失败：文档序号 A=0、B=1、C=2，`image_lines` 只剩 A/C。
/// 旧实现按 `image_lines` 下标寻址，B 的序号 1 会落到 C（下标 1）；稳定身份
/// 必须拒绝并保持请求槽为空。
#[test]
#[serial_test::serial]
fn selection_does_not_fall_back_when_selected_image_disappears() {
    init();
    let dir = tempfile::tempdir().expect("tempdir");
    let a = png_file(&dir, "keep.png", (800, 1000), [40, 160, 40, 255]);
    let b = png_file(&dir, "lost.png", (800, 1000), [160, 160, 40, 255]);
    let c = png_file(&dir, "third.png", (800, 1000), [40, 40, 160, 255]);
    assert!(request_ready(ImageSource::File(&a), content_cols()));
    assert!(request_ready(ImageSource::File(&c), content_cols()));

    // B 的文件内容被改成非图片：重新编码确定失败，放置条目消失。
    std::fs::write(&b, b"not-an-image").expect("overwrite fixture");
    let caps = crate::kit::terminal_caps::TerminalCaps {
        graphics: crate::kit::terminal_caps::GraphicsProtocol::Kitty,
        ..crate::kit::terminal_caps::TerminalCaps::default()
    };
    crate::kit::image_view::request(
        ImageSource::File(&b),
        inline_image::single_budget(content_cols(), HEIGHT),
        &caps,
        Some((10, 20)),
    );
    assert!(
        !crate::kit::image_view::wait_ready(
            ImageSource::File(&b),
            inline_image::single_budget(content_cols(), HEIGHT),
            std::time::Duration::from_secs(5),
        ),
        "坏载荷应落入 Failed"
    );

    let mut harness = Harness::new(three_image_bubble(&a, &b, &c));
    harness.layout(0);
    let cache = &harness.caches[0];
    assert_eq!(
        cache.entry.artifacts.image_lines.len(),
        2,
        "失败的中间图没有放置（只剩 A/C）"
    );
    assert_eq!(
        cache
            .entry
            .artifacts
            .image_lines
            .iter()
            .map(|info| info.image_ordinal)
            .collect::<Vec<_>>(),
        vec![0, 2],
        "文档序号在失败后保持 A=0 / C=2（不重新编号）"
    );
    assert_eq!(
        cache.entry.artifacts.image_lines[1].image_ordinal, 2,
        "第三张的稳定序号是 2（旧下标是 1）"
    );
    // 旧实现把 ordinal 当 `image_lines` 下标：索引 1 是 C（会打开第三张）。
    let old_shape = TranscriptAction::Image(ImageActionKey {
        slot_index: 0,
        vm_hash: cache.content_hash,
        ordinal: 1,
    });
    VIEWER_OPEN_REQUEST.set(None);
    assert!(
        !open_selected_image(0, old_shape, &harness.caches, 0, false, None),
        "失败图片的序号不得解析到同序号的其他图片"
    );
    assert!(
        VIEWER_OPEN_REQUEST.state().read().is_none(),
        "请求槽必须保持为空"
    );

    // 对照：C 的真实序号 2 仍可打开，证明拒绝来自身份而不是请求路径。
    let third = TranscriptAction::Image(ImageActionKey {
        slot_index: 0,
        vm_hash: cache.content_hash,
        ordinal: 2,
    });
    assert!(open_selected_image(
        0,
        third,
        &harness.caches,
        0,
        false,
        None
    ));
    assert_eq!(
        VIEWER_OPEN_REQUEST
            .state()
            .read()
            .as_ref()
            .map(|request| request.source.clone()),
        Some(ViewerSourceId::File(c)),
        "序号 2 打开第三张"
    );
}

/// 用户气泡本地 Markdown 图：预算内像素、超预算 1 行可点击标签（File 源）。
///
/// 规格 §1 把「用户上传与本地 Markdown 图」并列为同一入口；标签必须与上传附件/
/// 工具图一致：可绘制、有命中区、Tab/Enter 能打开同一图源。
#[test]
#[serial_test::serial]
fn user_markdown_image_over_budget_draws_clickable_label_and_enter_opens() {
    init();
    let dir = tempfile::tempdir().expect("tempdir");
    let first = png_file(&dir, "m1.png", (800, 1000), [30, 90, 200, 255]);
    let second = png_file(&dir, "m2.png", (800, 1000), [200, 90, 30, 255]);
    assert!(request_ready(ImageSource::File(&first), content_cols()));
    assert!(request_ready(ImageSource::File(&second), content_cols()));

    let vm = TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(format!(
        "![a]({first})\n\n![b]({second})"
    )));
    let mut harness = Harness::new(vm);
    let index = harness.layout(0);
    let cache = &harness.caches[0];
    assert_eq!(cache.entry.artifacts.image_lines.len(), 2, "两张图都有放置");

    let first_info = &cache.entry.artifacts.image_lines[0];
    assert_eq!(first_info.image_ordinal, 0);
    let first_placement = first_info.inline.as_ref().expect("第一张像素放置");
    assert!(
        first_placement.image.is_some() && first_placement.rows > 1,
        "预算内的图仍按像素渲染（不变）"
    );

    let second_info = &cache.entry.artifacts.image_lines[1];
    assert_eq!(second_info.image_ordinal, 1);
    let second_placement = second_info.inline.as_ref().expect("第二张标签放置");
    assert_eq!(second_placement.rows, 1, "超预算标签只占 1 行");
    assert!(second_placement.image.is_none(), "标签没有像素帧");
    assert_eq!(
        second_placement.source,
        ViewerSourceId::File(second.clone()),
        "标签绑定本地 Markdown 图源"
    );
    assert!(
        second_placement
            .label
            .as_deref()
            .is_some_and(|text| text.contains("row budget")),
        "标签文案应可读：{:?}",
        second_placement.label
    );
    let budget_rows = crate::kit::inline_image::group_image_rows(HEIGHT);
    let used: u16 = cache
        .entry
        .artifacts
        .image_lines
        .iter()
        .map(|info| info.inline.as_ref().map_or(0, |p| p.rows))
        .sum();
    assert!(
        used <= budget_rows,
        "像素 + 标签不得突破多图总行数上限：{used} > {budget_rows}"
    );

    // 绘制 → 命中：标签行画可读文案、无协议转义，命中携带 File 源。
    let draws = collect(&harness.caches, &index, 0, HEIGHT);
    assert_eq!(draws.len(), 2);
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut buf = Buffer::empty(area);
    let hits = draw_placements_selected(&mut buf, area, 0, &draws, None);
    let label_hit = hits
        .iter()
        .find(|hit| hit.label && hit.source == ViewerSourceId::File(second.clone()))
        .expect("超预算标签应产生带 label 的命中");
    assert_eq!(label_hit.rect.height, 1);
    assert_eq!(label_hit.image_ordinal, 1);
    let row: String = (label_hit.rect.x..label_hit.rect.right())
        .map(|x| buf[(x, label_hit.rect.y)].symbol().to_string())
        .collect();
    assert!(row.contains("row budget"), "标签行文案：{row:?}");
    assert!(!row.contains('\u{1b}'), "标签行不得写入像素协议转义");

    // Tab 序列包含它；Enter 打开同一 File 图源。
    let sequence = action_sequence(0, cache);
    assert_eq!(sequence.len(), 2, "像素图与标签都进入动作序列");
    VIEWER_OPEN_REQUEST.set(None);
    assert!(open_selected_image(
        0,
        sequence[1],
        &harness.caches,
        0,
        false,
        None
    ));
    assert_eq!(
        VIEWER_OPEN_REQUEST
            .state()
            .read()
            .as_ref()
            .map(|request| request.source.clone()),
        Some(ViewerSourceId::File(second)),
        "超预算的本地 Markdown 图 Enter 打开同一查看器"
    );
}

/// 行预算用尽（0 行）时不再挤入标签：多图总行数是硬上限。
#[test]
#[serial_test::serial]
fn exhausted_group_budget_skips_labels_instead_of_exceeding_cap() {
    init();
    let (payload, id) = retained_png(800, 1000);
    let attachment = UserAttachment::from_base64_payload(&payload, "image/png");
    assert!(request_ready(ImageSource::Uploaded(id), content_cols()));

    // 单图 8 行、多图 12 行（H=20）：第 1 张像素（剩 4 行）→ 4 张标签用尽预算，
    // 第 6 张只剩附件记录行（不可点），总行数正好 12。
    let vm = TuiRenderUnit::TuiUserBubble(TuiUserBubble::with_attachments(
        "six shots".into(),
        vec![attachment; 6],
    ));
    let mut harness = Harness::new(vm);
    harness.layout(0);
    let cache = &harness.caches[0];
    let budget_rows = crate::kit::inline_image::group_image_rows(HEIGHT);
    let used: u16 = cache
        .entry
        .artifacts
        .image_lines
        .iter()
        .map(|info| info.inline.as_ref().map_or(0, |p| p.rows))
        .sum();
    assert!(
        used <= budget_rows,
        "总行数不得突破多图上限：{used} > {budget_rows}"
    );
    let labels = cache
        .entry
        .artifacts
        .image_lines
        .iter()
        .filter(|info| {
            info.inline
                .as_ref()
                .is_some_and(|placement| placement.rows == 1)
        })
        .count();
    assert_eq!(
        labels, 4,
        "预算用尽后不再添加标签（1 张像素 + 4 行标签 = 12 行）"
    );
    assert!(
        !cache
            .entry
            .artifacts
            .image_lines
            .iter()
            .any(|info| info.image_ordinal == 5),
        "第 6 张没有放置（只剩不可点的附件记录行）"
    );
}
