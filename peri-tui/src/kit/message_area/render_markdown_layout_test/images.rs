//! 消息区内联图片：段间隙规则与终端像素协议（原始 RGBA 上传）。

use super::*;

/// 独占图片段：渲染输出带 │ 前缀、独占段前后各有一空行（§3.5 间隙规则）。
#[test]
fn test_image_standalone_segment_rendering() {
    let vm = super::assistant_bubble_with_text("before\n\n![a](u)\n\nafter", 7);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let img_idx = texts
        .iter()
        .position(|t| t.contains("[Image: a] (u)"))
        .expect("应渲染出降级行 [Image: a] (u)");
    assert!(
        texts[img_idx].contains('\u{2502}'),
        "Image 段行应带 │ 前缀，实际: {:?}",
        texts[img_idx]
    );
    assert!(
        super::is_blank_separator(&lines[img_idx - 1]),
        "独占段前应有空行"
    );
    assert!(
        super::is_blank_separator(&lines[img_idx + 1]),
        "独占段后应有空行"
    );
}

/// 行内图片段：前后无空行（拆段后仍属同一视觉段落，§3.5 行内规则）。
#[test]
fn test_image_inline_segment_no_gap() {
    let vm = super::assistant_bubble_with_text("before ![a](u) after", 8);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let img_idx = texts
        .iter()
        .position(|t| t.contains("[Image: a] (u)"))
        .expect("应渲染出降级行");
    assert!(
        !super::is_blank_separator(&lines[img_idx - 1]),
        "行内图片段前不应有空行，实际: {:?}",
        texts[img_idx - 1]
    );
    assert!(
        !super::is_blank_separator(&lines[img_idx + 1]),
        "行内图片段后不应有空行，实际: {:?}",
        texts[img_idx + 1]
    );
    // 前后文本保留在同一连续流中（无竖线之外的内容丢失）
    assert!(
        texts[img_idx - 1].contains("before "),
        "行内图片前文本应保留"
    );
    assert!(
        texts[img_idx + 1].contains(" after"),
        "行内图片后文本应保留"
    );
}

/// [P1-1 回归] 跨段独立图片 `![a](u)\n\n![b](v)`：两降级行之间必须有空行
/// （§3.5「独占段前后有空行」）——同段多图已在 convert 层合并为单段，
/// 此处 [Image, Image] 跨段走默认 gap 规则。
#[test]
fn test_image_cross_paragraph_rendering() {
    let vm = super::assistant_bubble_with_text("![a](u)\n\n![b](v)", 7);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let a_idx = texts
        .iter()
        .position(|t| t.contains("[Image: a] (u)"))
        .expect("应渲染出第一张降级行");
    let b_idx = texts
        .iter()
        .position(|t| t.contains("[Image: b] (v)"))
        .expect("应渲染出第二张降级行");
    assert_eq!(
        b_idx - a_idx,
        2,
        "两降级行之间应有恰好 1 空行，实际: {:?}",
        &texts[a_idx..b_idx]
    );
    assert!(
        super::is_blank_separator(&lines[a_idx + 1]),
        "跨段独立图片之间应有空行（P1-1）"
    );
}

/// [P1-1] 同段多图 `![a](u) ![b](v)`：合并为单段 → 两降级行连续无空行
/// （convert 层合并，render 层默认规则不误加空行）。
#[test]
fn test_image_same_paragraph_multiple_no_gap() {
    let vm = super::assistant_bubble_with_text("![a](u) ![b](v)", 7);
    let mut cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, _) =
        render::vm_to_lines_cached(&vm, &GridSpec::grid_for(80), &mut cache, true);

    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let a_idx = texts
        .iter()
        .position(|t| t.contains("[Image: a] (u)"))
        .expect("应渲染出第一张降级行");
    let b_idx = texts
        .iter()
        .position(|t| t.contains("[Image: b] (v)"))
        .expect("应渲染出第二张降级行");
    assert_eq!(b_idx - a_idx, 1, "同段多图之间无空行（P1-1）");
}

/// 本地 PNG 缓存命中后，assistant 独占图片段输出「真实编码尺寸的行占位 +
/// 内联放置」，不再输出 `[Image: …]` 降级文本或半块字符；行数受单图预算上限约束。
fn write_red_png(path: &std::path::Path) {
    let image = image::RgbaImage::from_pixel(4, 4, image::Rgba([220, 30, 30, 255]));
    image
        .save_with_format(path, image::ImageFormat::Png)
        .expect("inline image render: png fixture must encode");
}

#[test]
fn test_assistant_local_image_renders_pixel_placement() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("assistant local image: tempdir must exist");
    let file = dir.path().join("red.png");
    write_red_png(&file);
    // markdown 链接里反斜杠是转义符（`\.` 会丢反斜杠），Windows 路径统一用正斜杠。
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let source = source.as_str();
    let grid = GridSpec::grid_for(120);
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(
                u16::try_from(grid.content_width()).expect("content width fits u16"),
                crate::kit::inline_image::MAX_ROWS
            ),
            std::time::Duration::from_secs(5)
        ),
        "图片缓存应在渲染前就绪"
    );

    let text = format!("{}\n\n![a]({source})\n\nafter", "x".repeat(100));
    let vm = super::assistant_bubble_with_text(&text, 71);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);

    let rendered = super::all_text(&lines);
    assert!(
        !rendered.contains("[Image: a]"),
        "命中缓存后不应保留降级文本，实际 {rendered:?}"
    );
    assert_eq!(image_lines.len(), 1, "独占图片应产出一处内联放置");
    let info = &image_lines[0];
    let placement = info.inline.as_ref().expect("图片段应携带内联放置");
    assert!(
        placement.rows >= 1 && placement.rows <= crate::kit::inline_image::MAX_ROWS,
        "占位行数受单图预算上限约束，实际 {}",
        placement.rows
    );
    // 等比铺满后在正文宽内水平居中：x = 正文列起点 + (正文宽 - 图片宽)/2。
    let body_cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    let prefix = u16::try_from(grid.cont_prefix_width()).expect("prefix fits u16");
    assert_eq!(
        placement.x_offset,
        prefix + (body_cols - placement.cols) / 2,
        "图片在正文列内居中"
    );
    assert!(
        placement.cols <= body_cols && placement.rows <= crate::kit::inline_image::MAX_ROWS,
        "几何不得越过预算：cols={} rows={}",
        placement.cols,
        placement.rows
    );
    // 占位行只有网格前缀，不含半块/方块字符。
    assert!(
        (info.logical_idx..info.logical_idx + usize::from(placement.rows)).all(|idx| {
            lines
                .get(idx)
                .is_some_and(|line| !line.spans.iter().any(|span| span.content.contains('█')))
        }),
        "像素路径不得再输出半块字符"
    );
}

/// 验收表第一例：30 行消息区、10×20 像素单元格、100 列内容区中，1600×1000
/// 图占 384×240 像素 / 39×12 格，正文只预留实际行数。
#[test]
#[serial_test::serial]
fn test_assistant_image_uses_message_area_height_budget() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("message area budget: tempdir must exist");
    let file = dir.path().join("wide.png");
    let image = image::RgbaImage::from_pixel(1600, 1000, image::Rgba([40, 120, 200, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("message area budget: png fixture must encode");
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let grid = GridSpec::with_content(100);
    let budget = crate::kit::inline_image::single_budget(100, 30);
    assert!(crate::kit::image_view::request_until_ready(
        crate::kit::image_view::ImageSource::File(&source),
        budget,
        std::time::Duration::from_secs(10),
    ));

    let vm = super::assistant_bubble_with_text(&format!("before\n\n![a]({source})\n\nafter"), 7);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines, _, _, _, _) = render::vm_to_lines_with_options(
        &vm,
        &grid,
        &mut md_cache,
        None,
        EntryRenderOptions::timeline(ZoneTransition::None, None).with_image_area_height(30),
    );
    assert_eq!(image_lines.len(), 1, "独占图片应产出一处放置");
    let placement = image_lines[0].inline.as_ref().expect("inline placement");
    assert_eq!(placement.pixels, (384, 240), "像素目标按原图比例向下取整");
    assert_eq!((placement.cols, placement.rows), (39, 12), "格数向上取整");
    let prefix = u16::try_from(grid.cont_prefix_width()).expect("prefix fits u16");
    assert_eq!(
        placement.x_offset,
        prefix + 30,
        "100 列内容区中 39 列图水平居中（30 列左侧留白）"
    );
    let texts: Vec<String> = lines.iter().map(super::line_text).collect();
    let image_start = image_lines[0].logical_idx;
    let after_idx = texts
        .iter()
        .position(|text| text.contains("after"))
        .expect("后续段落仍在渲染输出中");
    assert_eq!(
        after_idx,
        image_start + usize::from(placement.rows) + 1,
        "图片后就隔一个正常段距空行，没有额外空白：{:?}",
        &texts[image_start..=after_idx]
    );
}

#[test]
fn test_remote_image_keeps_degraded_line() {
    crate::i18n::init(Some("en"));
    let vm = super::assistant_bubble_with_text("![a](https://example.com/a.png)", 72);
    let lines = render::vm_to_lines(&vm, &GridSpec::grid_for(100));
    let rendered = super::all_text(&lines);
    assert!(
        rendered.contains("[Remote image: a]"),
        "远程图片保持降级文本，实际 {rendered:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.content.contains('█'))),
        "远程图片不得渲染半块行"
    );
}

/// 未就绪/降级的文件源图片：降级标签保留源路径（点击打开沿用 markdown 链接），
/// 同时登记图片位置供阅读锚点使用。
#[test]
fn test_degraded_image_keeps_open_path_anchor() {
    crate::i18n::init(Some("en"));
    let source = "/definitely/missing-inline-image.png";
    let vm = super::assistant_bubble_with_text(&format!("![a]({source})"), 77);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines, _, _, _, image_anchors) = render::vm_to_lines_with_options(
        &vm,
        &GridSpec::grid_for(80),
        &mut md_cache,
        None,
        EntryRenderOptions::timeline(ZoneTransition::None, None),
    );
    assert!(image_lines.is_empty(), "未命中的图片不产生内联放置");
    let rendered = super::all_text(&lines);
    assert!(
        rendered.contains(&format!("[Image: a] ({source})")),
        "降级标签保留可打开路径，实际 {rendered:?}"
    );
    assert_eq!(image_anchors.len(), 1, "图片位置仍需登记供阅读锚点使用");
    assert!(
        image_anchors[0].logical_rows > 0,
        "降级标签的视觉行数参与阅读锚点定位"
    );
}

/// 本地校验/解码失败：缓存进入 Failed，渲染保留原 `[Image: …]` 降级行。
#[test]
fn test_local_image_failure_keeps_degraded_line() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("local image failure: tempdir must exist");
    let file = dir.path().join("bad.png");
    std::fs::write(&file, b"not an image").expect("local image failure: fixture write");
    // markdown 链接里反斜杠是转义符（`\.` 会丢反斜杠），Windows 路径统一用正斜杠。
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let source = source.as_str();
    let grid = GridSpec::grid_for(120);
    // 短回复走 brief 形态：与渲染侧 wrap 宽度对齐，确保命中 Failed 缓存而非未请求。
    let cols = u16::try_from(grid.process_content_width()).expect("content width fits u16");
    assert!(
        !crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS,),
            std::time::Duration::from_secs(5),
        ),
        "坏图不应进入 Ready"
    );

    let vm = super::assistant_bubble_with_text(&format!("![a]({source})"), 73);
    let lines = render::vm_to_lines(&vm, &grid);
    let rendered = super::all_text(&lines);
    assert!(
        rendered.contains("[Image: a]"),
        "失败回落降级文本，实际 {rendered:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.spans.iter().any(|span| span.content.contains('█'))),
        "失败时不得渲染半块行"
    );
}

/// 宽图铺满：等比缩到正文宽（受限轴贴边），高度按比例，不越预算。
#[test]
fn test_assistant_wide_image_fills_body_width() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("wide image: tempdir must exist");
    let file = dir.path().join("wide.png");
    let image = image::RgbaImage::from_pixel(1600, 200, image::Rgba([30, 120, 200, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("wide png fixture must encode");
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let grid = GridSpec::grid_for(120);
    let body_cols = u16::try_from(grid.content_width()).expect("content width fits u16");
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(&source),
            crate::kit::image_view::Budget::new(body_cols, crate::kit::inline_image::MAX_ROWS,),
            std::time::Duration::from_secs(5),
        ),
        "宽图应编码就绪"
    );
    let vm = super::assistant_bubble_with_text(
        &format!(
            "{}

![a]({source})

after",
            "x".repeat(100)
        ),
        72,
    );
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (_, _, _, image_lines) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let placement = image_lines
        .first()
        .and_then(|info| info.inline.as_ref())
        .expect("宽图应产出内联放置");
    assert_eq!(placement.cols, body_cols, "宽度受限轴必须贴满正文宽");
    assert!(placement.rows <= crate::kit::inline_image::MAX_ROWS);
}

/// 同段多图：一张命中本地缓存时，其余图片仍保留各自的降级行（不丢内容）。
#[test]
fn test_multi_image_segment_keeps_unmatched_fallbacks() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("multi image: tempdir must exist");
    let file = dir.path().join("red.png");
    write_red_png(&file);
    // markdown 链接里反斜杠是转义符（`\.` 会丢反斜杠），Windows 路径统一用正斜杠。
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let source = source.as_str();
    let grid = GridSpec::grid_for(120);
    let text = format!("![a]({source}) ![b](https://example.com/b.png)");
    let vm = super::assistant_bubble_with_text(&text, 74);
    // 短回复走 brief 形态：正文 wrap 宽度是过程区列宽，缓存键必须与之对齐。
    let cols = u16::try_from(grid.process_content_width()).expect("content width fits u16");
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
            std::time::Duration::from_secs(5)
        ),
        "图片缓存应在渲染前就绪"
    );
    assert!(
        crate::kit::image_view::lookup(
            &crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
        )
        .is_some(),
        "缓存查表应命中（诊断为渲染侧问题）"
    );
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let rendered = super::all_text(&lines);

    assert!(
        !rendered.contains("[Image: a]"),
        "命中的本地图不应保留降级文本，实际 {rendered:?}"
    );
    assert!(
        rendered.contains("[Remote image: b]"),
        "未命中的同段图片必须保留降级行，实际 {rendered:?}"
    );
    assert_eq!(image_lines.len(), 1, "同段只有命中的图产生内联放置");
    assert!(image_lines[0].inline.is_some(), "命中的图片应携带协议句柄");
}

/// 短回复（brief）正文在过程带宽度内渲染：图片放置从过程区正文列起画，
/// 预留行数同样等于真实编码行数。
#[test]
fn test_assistant_brief_local_image_uses_process_prefix() {
    crate::i18n::init(Some("en"));
    let dir = tempfile::tempdir().expect("assistant brief image: tempdir must exist");
    let file = dir.path().join("red.png");
    let image = image::RgbaImage::from_pixel(64, 64, image::Rgba([220, 30, 30, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("assistant brief image: png fixture must encode");
    // markdown 链接里反斜杠是转义符（`\.` 会丢反斜杠），Windows 路径统一用正斜杠。
    let source = file.to_str().expect("utf8 path").replace('\\', "/");
    let source = source.as_str();
    let grid = GridSpec::grid_for(120);
    let cols = u16::try_from(grid.process_content_width()).expect("process width fits u16");
    assert!(
        crate::kit::image_view::request_until_ready(
            crate::kit::image_view::ImageSource::File(source),
            crate::kit::image_view::Budget::new(cols, crate::kit::inline_image::MAX_ROWS),
            std::time::Duration::from_secs(5)
        ),
        "图片缓存应在渲染前就绪"
    );

    let vm = super::assistant_bubble_with_text(&format!("![a]({source})"), 75);
    let mut md_cache = crate::kit::markdown::MarkdownRenderCache::default();
    let (lines, _, _, image_lines) = render::vm_to_lines_cached(&vm, &grid, &mut md_cache, false);
    let info = image_lines.first().expect("短回复图片应产出内联放置");
    let placement = info.inline.as_ref().expect("inline placement");
    let body_cols = u16::try_from(grid.process_content_width()).expect("width fits u16");
    let prefix = u16::try_from(grid.process_prefix_width()).expect("prefix fits u16");
    assert_eq!(
        placement.x_offset,
        prefix + (body_cols - placement.cols) / 2,
        "短回复图片在过程区正文列内居中"
    );
    assert!(
        lines.len() >= info.logical_idx + usize::from(placement.rows),
        "占位行必须完整落在消息行内"
    );
    assert!(
        (info.logical_idx..info.logical_idx + usize::from(placement.rows)).all(|idx| {
            lines[idx]
                .spans
                .iter()
                .all(|span| span.content.trim().is_empty() || span.content == "│")
        }),
        "占位行只含网格前缀"
    );
    let rendered = super::all_text(&lines);
    assert!(!rendered.contains("[Image: a]"), "实际 {rendered:?}");
}
