//! 工具结果图片的渲染状态：像素 / 等待编码 / 超预算标签 / 总行数上限 / 终态 meta。
//!
//! 从 `render_tool_activity_test` 拆出：该文件已超过 STD-SIZE-001 阈值，图片相关
//! 用例独立成模块，避免继续加长。父模块提供 `all_text` 与渲染类型导入。

use super::{FoldState, TuiRenderUnit, TuiToolCard, TuiToolPresentation};

use crate::kit::message_area::grid::GridSpec;
use crate::kit::message_area::render;

// ── 工具结果图片（agent 回复图片）─────────────────────────────────────

fn upload_png(width: u32, height: u32) -> crate::kit::image_view::UploadId {
    use base64::Engine as _;
    let image = image::RgbaImage::from_pixel(width, height, image::Rgba([30, 120, 200, 255]));
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .expect("tool image fixture must encode");
    let payload = base64::engine::general_purpose::STANDARD.encode(bytes);
    let id = crate::kit::image_view::UploadId::from_payload(&payload, "image/png");
    crate::kit::image_view::retain_upload(id, std::sync::Arc::from(payload.as_str()));
    id
}

fn tool_card_with_images(
    images: Vec<crate::kit::image_view::UploadId>,
    fold: FoldState,
) -> TuiToolCard {
    TuiToolCard {
        tool_id: "tc-img".into(),
        tool_name: "Read".into(),
        input_summary: "shot.png".into(),
        output_summary: "Image read\n[image: image/png]".into(),
        is_error: false,
        is_running: false,
        running_duration_ms: None,
        completed_duration_ms: Some(12),
        diff: None,
        presentation: TuiToolPresentation::Generic,
        fold,
        user_modified: false,
        images,
        images_omitted: 0,
        content_hash: 0,
        tool_calls_count: 0,
    }
}

/// 工具卡在折叠态也渲染结果图片（agent 回复的一部分，不依赖展开输出）。
#[test]
#[serial_test::serial]
fn test_tool_card_renders_result_image_even_when_collapsed() {
    crate::i18n::init(Some("en"));
    crate::kit::image_view::release_all_uploads();
    let id = upload_png(64, 64);
    let grid = GridSpec::grid_for(80);
    let cols = u16::try_from(grid.process_content_width()).expect("width fits u16");
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::Uploaded(id),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
            std::time::Duration::from_secs(5),
        ),
        "工具图片应能编码就绪"
    );
    let ready_rows = crate::kit::image_view::lookup(
        &crate::kit::image_view::ImageSource::Uploaded(id),
        crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
    )
    .expect("Ready")
    .rows;

    let card = tool_card_with_images(vec![id], FoldState::Collapsed);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) =
        render::vm_to_lines_cached(&TuiRenderUnit::TuiToolCard(card), &grid, &mut cache, false);
    assert_eq!(image_lines.len(), 1, "工具结果图片应产出一处内联放置");
    let placement = image_lines[0].inline.as_ref().expect("inline placement");
    assert_eq!(placement.rows, ready_rows, "占位行数 == 实际编码行数");
    assert!(
        placement.rows <= crate::kit::inline_image::MAX_ROWS,
        "单图不超过消息区派生的行上限"
    );
    assert!(
        lines.len() >= image_lines[0].logical_idx + usize::from(placement.rows),
        "占位行必须完整落在卡片行内"
    );
    crate::kit::image_view::release_all_uploads();
}

/// 工具图片总预算 24 行、最多 4 张：第 4 张 1 行可点击标签，第 5 张降级 meta。
#[test]
#[serial_test::serial]
fn test_tool_card_images_beyond_budget_fall_back_to_meta_rows() {
    crate::i18n::init(Some("en"));
    let _caps = crate::kit::terminal_caps::TestGraphicsCaps::set(
        crate::kit::terminal_caps::GraphicsProtocol::Kitty,
    );
    crate::kit::image_view::release_all_uploads();
    let id = upload_png(64, 64);
    let grid = GridSpec::grid_for(80);
    let cols = u16::try_from(grid.process_content_width()).expect("width fits u16");
    assert!(crate::kit::image_view::request_until_ready(
        crate::kit::image_view::ImageSource::Uploaded(id),
        crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
        std::time::Duration::from_secs(5),
    ));

    let card = tool_card_with_images(vec![id, id, id, id, id], FoldState::Collapsed);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) =
        render::vm_to_lines_cached(&TuiRenderUnit::TuiToolCard(card), &grid, &mut cache, false);
    let rows: usize = image_lines
        .iter()
        .map(|info| usize::from(info.inline.as_ref().map_or(0, |p| p.rows)))
        .sum();
    assert!(
        rows <= usize::from(crate::kit::inline_image::group_image_rows(
            crate::kit::inline_image::DEFAULT_AREA_HEIGHT
        )),
        "工具图片总行数不得超过 24 行，实际 {rows}"
    );
    assert_eq!(image_lines.len(), 4, "三张像素 + 1 行超预算标签");
    // 第 4 张：有源但多图行预算放不下 → 1 行可点击标签（不是像素）。
    let fourth = image_lines
        .iter()
        .find(|info| info.image_ordinal == 3)
        .and_then(|info| info.inline.as_ref())
        .expect("第 4 张应产出标签放置");
    assert_eq!(fourth.rows, 1, "超预算标签只占 1 行");
    assert!(fourth.image.is_none(), "标签没有像素帧");
    assert!(
        fourth
            .label
            .as_deref()
            .is_some_and(|text| text.contains("over the inline row budget")),
        "标签文案应说明超出预算：{:?}",
        fourth.label
    );
    assert_eq!(
        fourth.source,
        crate::kit::image_viewer::ViewerSourceId::Uploaded(id)
    );
    // 第 5 张：有源但超过 `TOOL_IMAGE_MAX`（数量上限，不是「无源」）→ 不可点 meta。
    assert!(
        !image_lines.iter().any(|info| info.image_ordinal == 4),
        "第 5 张不产生放置（Tab/点击都打不开）"
    );
    let text = super::all_text(&lines);
    assert!(
        text.contains("[Image 4] image/png") && text.contains("over the inline row budget"),
        "超出预算的图片保留可点击标签：{text:?}"
    );
    assert!(
        text.contains("[Image 5] image/png") && !text.contains("[Image 5] image/png · over"),
        "第 5 张是数量上限的 meta 行（不可点，不是超预算标签）：{text:?}"
    );
    crate::kit::image_view::release_all_uploads();
}

/// 无图形协议：工具图给**终态** meta（说明当前终端不支持），不会永久「编码中」。
#[test]
#[serial_test::serial]
fn test_tool_card_without_graphics_protocol_shows_terminal_meta() {
    crate::i18n::init(Some("en"));
    let _caps = crate::kit::terminal_caps::TestGraphicsCaps::set(
        crate::kit::terminal_caps::GraphicsProtocol::None,
    );
    crate::kit::image_view::release_all_uploads();
    let id = upload_png(64, 64);
    let grid = GridSpec::grid_for(80);
    let card = tool_card_with_images(vec![id], FoldState::Collapsed);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) =
        render::vm_to_lines_cached(&TuiRenderUnit::TuiToolCard(card), &grid, &mut cache, false);
    let text = super::all_text(&lines);
    assert!(
        text.contains("[Image 1] image/png") && text.contains("unavailable in this terminal"),
        "无协议应给终态文案：{text:?}"
    );
    assert!(
        !text.contains("encoding"),
        "无协议不得显示「编码中」：{text:?}"
    );
    assert!(
        image_lines.is_empty(),
        "终态 meta 没有可点/可聚焦的放置（查看器同样无法画像素）"
    );
    crate::kit::image_view::release_all_uploads();
}

/// M1：服务端展示预算省略的图片没有载荷，只有计数——卡片必须给出明确 meta 行，
/// 不能静默少一张图。
#[test]
#[serial_test::serial]
fn test_tool_card_renders_omitted_images_meta_row() {
    crate::i18n::init(Some("en"));
    let grid = GridSpec::grid_for(80);
    let mut card = tool_card_with_images(Vec::new(), FoldState::Collapsed);
    card.images_omitted = 2;
    card.recompute_hash();
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, ..) =
        render::vm_to_lines_cached(&TuiRenderUnit::TuiToolCard(card), &grid, &mut cache, false);
    let text = super::all_text(&lines);
    assert!(
        text.contains("Image not shown: 2"),
        "省略图片必须有明确 meta 行：{text:?}"
    );
}

/// m2：`is_error` 的工具结果同样展示图片——错误卡片只看错误文本会漏掉结果图。
#[test]
#[serial_test::serial]
fn test_tool_card_error_still_renders_result_image() {
    crate::i18n::init(Some("en"));
    crate::kit::image_view::release_all_uploads();
    let id = upload_png(64, 64);
    let grid = GridSpec::grid_for(80);
    let cols = u16::try_from(grid.process_content_width()).expect("width fits u16");
    assert!(crate::kit::image_view::request_until_ready(
        crate::kit::image_view::ImageSource::Uploaded(id),
        crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
        std::time::Duration::from_secs(5),
    ));
    let mut card = tool_card_with_images(vec![id], FoldState::Collapsed);
    card.is_error = true;
    card.recompute_hash();
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (_, _, _, image_lines) =
        render::vm_to_lines_cached(&TuiRenderUnit::TuiToolCard(card), &grid, &mut cache, false);
    assert_eq!(image_lines.len(), 1, "错误卡片也要产出内联图片放置");
    crate::kit::image_view::release_all_uploads();
}

/// m3：Pending 显示 1 行「编码中」标签（不再静默 0 行）；失败/载荷缺失降级 meta。
#[test]
#[serial_test::serial]
fn test_tool_card_pending_skips_but_failed_and_missing_show_meta() {
    crate::i18n::init(Some("en"));
    let _caps = crate::kit::terminal_caps::TestGraphicsCaps::set(
        crate::kit::terminal_caps::GraphicsProtocol::Kitty,
    );
    crate::kit::image_view::release_all_uploads();
    let grid = GridSpec::grid_for(80);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();

    // Pending：载荷在仓库、尚未请求 → 1 行可读等待标签（就绪后原位换像素行）。
    // 强断言：等待态必须**有**编码中标签（不是静默 0 行），且不是失败/超预算的
    // meta 行。
    let pending = upload_png(64, 64);
    let card = tool_card_with_images(vec![pending], FoldState::Collapsed);
    let (lines, _, _, image_lines) =
        render::vm_to_lines_cached(&TuiRenderUnit::TuiToolCard(card), &grid, &mut cache, false);
    let text = super::all_text(&lines);
    assert!(
        text.contains("[Image 1]") && text.contains("encoding"),
        "等待态必须渲染 1 行「编码中」标签：{text:?}"
    );
    assert!(
        !text.contains("[Image 1] image/png"),
        "等待态不是失败/超预算的 meta 行：{text:?}"
    );
    let pending_placement = image_lines
        .first()
        .and_then(|info| info.inline.as_ref())
        .expect("等待态保留可打开放置");
    assert_eq!(pending_placement.rows, 1, "标签只占 1 行");
    assert!(pending_placement.image.is_none());

    // Failed：载荷不是图片 → 解码确定性失败 → meta 行。
    let payload = std::sync::Arc::<str>::from("not-an-image");
    let failed_id = crate::kit::image_view::UploadId::from_payload(&payload, "image/png");
    crate::kit::image_view::retain_upload(failed_id, std::sync::Arc::clone(&payload));
    let cols = u16::try_from(grid.process_content_width()).expect("width fits u16");
    crate::kit::image_view::request(
        crate::kit::image_view::ImageSource::Uploaded(failed_id),
        crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
        &crate::kit::terminal_caps::TerminalCaps {
            graphics: crate::kit::terminal_caps::GraphicsProtocol::Kitty,
            ..crate::kit::terminal_caps::TerminalCaps::default()
        },
        Some((10, 20)),
    );
    assert!(
        !crate::kit::image_view::wait_ready(
            crate::kit::image_view::ImageSource::Uploaded(failed_id),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
            std::time::Duration::from_secs(5),
        ),
        "坏载荷应落入 Failed"
    );
    let card = tool_card_with_images(vec![failed_id], FoldState::Collapsed);
    let (lines, ..) =
        render::vm_to_lines_cached(&TuiRenderUnit::TuiToolCard(card), &grid, &mut cache, false);
    let text = super::all_text(&lines);
    assert!(
        text.contains("[Image 1] image/png"),
        "编码失败必须给出 meta 行：{text:?}"
    );

    // 无载荷：摘要未登记 → 永远不会就绪 → meta 行。
    let missing = crate::kit::image_view::UploadId::from_payload("AAAA", "image/png");
    let card = tool_card_with_images(vec![missing], FoldState::Collapsed);
    let (lines, ..) =
        render::vm_to_lines_cached(&TuiRenderUnit::TuiToolCard(card), &grid, &mut cache, false);
    let text = super::all_text(&lines);
    assert!(
        text.contains("[Image 1] image/png"),
        "载荷缺失必须给出 meta 行：{text:?}"
    );
    crate::kit::image_view::release_all_uploads();
}

/// 多图行预算用尽（0 行）时工具图不再挤入标签：总行数不突破上限。
///
/// H=10 → 单图 4 行、多图 6 行：4 张图 = 1 张像素（4 行）+ 2 行标签，第 4 张
/// 降级 meta（不是第 3 行标签）。旧算术会多出 1 行（7 > 6）。
#[test]
#[serial_test::serial]
fn test_tool_card_stops_labels_when_group_budget_is_exhausted() {
    crate::i18n::init(Some("en"));
    let _caps = crate::kit::terminal_caps::TestGraphicsCaps::set(
        crate::kit::terminal_caps::GraphicsProtocol::Kitty,
    );
    crate::kit::image_view::release_all_uploads();
    let id = upload_png(800, 1000);
    let grid = GridSpec::grid_for(80);
    let cols = u16::try_from(grid.process_content_width()).expect("width fits u16");
    let height = 10u16;
    assert!(crate::kit::image_view::request_until_ready(
        crate::kit::image_view::ImageSource::Uploaded(id),
        crate::kit::image_view::Budget::new(
            cols,
            crate::kit::inline_image::single_budget(cols, height).max_rows
        ),
        std::time::Duration::from_secs(5),
    ));

    let card = tool_card_with_images(vec![id, id, id, id], FoldState::Collapsed);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let mut options = crate::kit::entry_render_cache::EntryRenderOptions::timeline(
        crate::kit::message_area::grid::ZoneTransition::None,
        None,
    );
    options.image_area_height = height;
    let (lines, _, _, image_lines, _, _, _, _) = render::vm_to_lines_with_options(
        &TuiRenderUnit::TuiToolCard(card),
        &grid,
        &mut md_cache,
        None,
        options,
    );
    let budget_rows = crate::kit::inline_image::group_image_rows(height);
    let used: u16 = image_lines
        .iter()
        .map(|info| info.inline.as_ref().map_or(0, |p| p.rows))
        .sum();
    assert!(
        used <= budget_rows,
        "工具图片总行数不得突破多图上限：{used} > {budget_rows}"
    );
    assert_eq!(
        image_lines.len(),
        3,
        "1 张像素 + 2 行标签；预算用尽后第 4 张不再加标签"
    );
    assert!(
        !image_lines.iter().any(|info| info.image_ordinal == 3),
        "第 4 张降级为不可点 meta"
    );
    let text = super::all_text(&lines);
    assert!(
        text.contains("[Image 4] image/png") && !text.contains("[Image 4] image/png · over"),
        "第 4 张是 meta 行：{text:?}"
    );
    crate::kit::image_view::release_all_uploads();
}
