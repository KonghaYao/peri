//! Tests for kit::image_preview（image-p0-p1-spec §6.5 验收断言）。
//!
//! TestBackend 不做终端解释，buffer cell 的 symbol 原样保留 escape 序列
//! （S2 §8）：首帧 kitty transmit 以 `\x1b_G` 开头，恰好 1 处（y==0 首行
//! cell，kitty.rs:180-184）；第二帧同 `&Protocol` 0 处、占位符 U+10EEEE 仍在
//! （AtomicBool 跨帧持久化，S2 §4）。

use super::AsyncImage;
use super::GraphicsProtocol;
use super::Resize;
use super::TerminalCaps;

use image::{DynamicImage, ImageBuffer, Rgba};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size};

/// 构造 w×h 纯色 RGBA 图片。
fn solid_image(w: u32, h: u32) -> DynamicImage {
    ImageBuffer::<Rgba<u8>, _>::from_pixel(w, h, Rgba([255, 0, 0, 255])).into()
}

/// 仅覆盖 graphics 字段的能力集合（其余默认全能力）。
#[must_use]
fn caps(graphics: GraphicsProtocol) -> TerminalCaps {
    TerminalCaps {
        graphics,
        ..Default::default()
    }
}

/// 统计 buffer 中所有 cell symbol 里的 kitty transmit 序列数。
/// transmit 序列以 `\x1b_G` 开头；占位符序列只含 `\x1b[s` / `\x1b[38;2;..m` /
/// `\x1b[u`，不含 `_G`。
fn count_transmit(buf: &Buffer) -> usize {
    buf.content()
        .iter()
        .filter(|c| c.symbol().contains("\x1b_G"))
        .count()
}

/// 轮询后台 resize 线程直至结果应用；超时返回 false（正常环境 <100ms）。
fn wait_for_resize(async_img: &mut AsyncImage) -> bool {
    for _ in 0..200 {
        if async_img.poll_completed() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

// ── 协议门控（§6.5 第一组）───────────────────────────────────────────

#[test]
fn supported_gates_on_capability_bit() {
    assert!(super::supported(&caps(GraphicsProtocol::Kitty)));
    assert!(
        super::supported_with_cell_size(&caps(GraphicsProtocol::Sixel), Some((8, 16))),
        "Sixel 有真实单元格尺寸时应启用像素渲染"
    );
    assert!(
        !super::supported_with_cell_size(&caps(GraphicsProtocol::Sixel), None),
        "拿不到单元格尺寸时 Sixel 必须文本降级（像素会溢出预留区）"
    );
    assert!(
        !super::supported_with_cell_size(&caps(GraphicsProtocol::Sixel), Some((0, 16))),
        "零尺寸单元格不是有效信号"
    );
    assert!(
        !super::supported(&caps(GraphicsProtocol::ITerm2)),
        "ITerm2 检测但 disabled：未验证不启用"
    );
    assert!(
        !super::supported(&TerminalCaps::default()),
        "None 安全默认：未探测/未知环境无像素渲染"
    );
}

#[test]
fn picker_for_maps_caps_to_protocol_type() {
    use ratatui_image::picker::ProtocolType;

    assert_eq!(
        super::picker_for(&caps(GraphicsProtocol::Kitty)).protocol_type(),
        ProtocolType::Kitty
    );
    let sixel = super::picker_for_with_cell_size(&caps(GraphicsProtocol::Sixel), Some((8, 16)));
    assert_eq!(sixel.protocol_type(), ProtocolType::Sixel);
    assert_eq!(
        (sixel.font_size().width, sixel.font_size().height),
        (8, 16),
        "Sixel 必须用真实单元格尺寸换算像素，不能用 halfblocks 的 10×20 默认值"
    );
    assert_eq!(
        super::picker_for_with_cell_size(&caps(GraphicsProtocol::Sixel), None).protocol_type(),
        ProtocolType::Halfblocks,
        "无单元格尺寸时不切换 Sixel"
    );
    // ITerm2 / None 不强制像素协议（halfblocks 安全态，像素渲染由 supported 门控）。
    assert_eq!(
        super::picker_for(&caps(GraphicsProtocol::ITerm2)).protocol_type(),
        ProtocolType::Halfblocks
    );
    assert_eq!(
        super::picker_for(&TerminalCaps::default()).protocol_type(),
        ProtocolType::Halfblocks
    );
}

/// 真实单元格像素必须同时用于 Kitty：编码像素网格与终端单元格一致，
/// 否则图片会被拉伸（宽高比失真）；Sixel 保持同一规则。
#[test]
fn picker_uses_probed_cell_size_for_kitty_and_sixel() {
    use ratatui_image::picker::ProtocolType;
    let kitty = super::picker_for_with_cell_size(&caps(GraphicsProtocol::Kitty), Some((8, 17)));
    assert_eq!(kitty.protocol_type(), ProtocolType::Kitty);
    assert_eq!(
        (kitty.font_size().width, kitty.font_size().height),
        (8, 17),
        "Kitty 也必须用真实单元格像素计算编码密度/宽高比"
    );
    let sixel = super::picker_for_with_cell_size(&caps(GraphicsProtocol::Sixel), Some((8, 17)));
    assert_eq!((sixel.font_size().width, sixel.font_size().height), (8, 17));
    // 无单元格像素时保持 halfblocks 默认字体（只影响清晰度）。
    let fallback = super::picker_for_with_cell_size(&caps(GraphicsProtocol::Kitty), None);
    assert_eq!(
        (fallback.font_size().width, fallback.font_size().height),
        (10, 20)
    );
}

#[test]
fn cell_pixel_size_prefers_tiocgwinsz_then_probe_fallback() {
    assert_eq!(
        super::resolve_cell_pixel_size(Some((10, 20)), Some((16, 34))),
        Some((10, 20)),
        "TIOCGWINSZ 有效值优先"
    );
    assert_eq!(
        super::resolve_cell_pixel_size(None, Some((16, 34))),
        Some((16, 34)),
        "TIOCGWINSZ 像素字段为 0（None）时使用 CSI 16t 探针值"
    );
    assert_eq!(
        super::resolve_cell_pixel_size(Some((0, 20)), Some((16, 34))),
        Some((16, 34)),
        "TIOCGWINSZ 零值不是有效信号"
    );
    assert_eq!(
        super::resolve_cell_pixel_size(None, Some((0, 16))),
        None,
        "非法探针值忽略并保留 None 降级"
    );
    assert_eq!(super::resolve_cell_pixel_size(None, None), None);
}

#[test]
fn probe_cache_reuses_first_reply_without_requerying() {
    use std::cell::Cell;

    let cache = super::CellPixelCache::new();
    let calls = Cell::new(0);
    let first = cache.get_or_probe(|| {
        calls.set(calls.get() + 1);
        Some((16, 34))
    });
    let second = cache.get_or_probe(|| {
        calls.set(calls.get() + 1);
        Some((20, 40))
    });
    assert_eq!(first, Some((16, 34)));
    assert_eq!(second, Some((16, 34)), "应答复用缓存，不重复查询终端");
    assert_eq!(calls.get(), 1);
    assert_eq!(cache.cached(), Some((16, 34)));

    let none_cache = super::CellPixelCache::new();
    assert_eq!(none_cache.get_or_probe(|| None), None);
    assert_eq!(none_cache.cached(), None);
    assert_eq!(
        none_cache.get_or_probe(|| Some((16, 34))),
        None,
        "无应答缓存 None，不再查询"
    );

    let invalid_cache = super::CellPixelCache::new();
    assert_eq!(invalid_cache.get_or_probe(|| Some((0, 16))), None);
    assert_eq!(invalid_cache.cached(), None);
}

#[test]
fn real_cell_pixels_reach_picker_sizing_and_placement() {
    use crate::kit::image_view::sizing::{Budget, Fill, placement};
    use crate::kit::inline_image::single_budget;

    let caps = caps(GraphicsProtocol::Kitty);
    let picker = super::picker_for_with_cell_size(&caps, Some((16, 34)));
    assert_eq!(
        (picker.font_size().width, picker.font_size().height),
        (16, 34),
        "真实 cell 像素必须进入 Picker"
    );
    assert_eq!(
        picker.protocol_type(),
        ratatui_image::picker::ProtocolType::Kitty
    );

    // #658 高度预算不变：30 行消息区 → 单图 12 行。
    let budget = single_budget(100, 30);
    assert_eq!(budget, Budget::new(100, 12));
    let fake = placement(1600, 1000, (10, 20), budget, Fill::Upscale2x).expect("fake cell");
    let real = placement(1600, 1000, (16, 34), budget, Fill::Upscale2x).expect("real cell");
    assert_eq!(fake.pixels, (384, 240));
    assert_eq!((fake.cols, fake.rows), (39, 12));
    assert_eq!(real.pixels, (652, 408));
    assert_eq!((real.cols, real.rows), (41, 12));
    assert!(
        real.pixels.0 > fake.pixels.0 && real.cols > fake.cols,
        "真实 16×34 单元格下目标像素与占格宽度应大于 10×20 假设"
    );

    let encoder = super::InlineImageEncoder::for_caps(&caps, Some((16, 34))).expect("encoder");
    assert_eq!(encoder.font_size(), (16, 34));
    let small = placement(160, 100, (16, 34), budget, Fill::Upscale2x).expect("small placement");
    let encoded = encoder
        .encode_placement(solid_image(160, 100), &small)
        .expect("encode placement");
    assert_eq!(encoded.pixel_size(), small.pixels);
    assert_eq!((encoded.cols(), encoded.rows()), (small.cols, small.rows));
}

#[test]
fn herdr_sized_image_width_increases_with_real_cell_pixels() {
    use crate::kit::image_view::sizing::{Budget, Fill, placement};

    // 实测终端 102×45，消息区约 45 行 → 单图 18 行；原图 1558×730。
    let budget = Budget::new(102, 18);
    let fake = placement(1558, 730, (10, 20), budget, Fill::Upscale2x).expect("fake cell");
    let real = placement(1558, 730, (16, 34), budget, Fill::Upscale2x).expect("real cell");
    assert_eq!(fake.pixels, (768, 360));
    assert_eq!((fake.cols, fake.rows), (77, 18));
    assert_eq!(real.pixels, (1306, 612));
    assert_eq!((real.cols, real.rows), (82, 18));
    assert!(real.cols > fake.cols);
    assert_eq!(fake.x_offset, 12);
    assert_eq!(real.x_offset, 10);
}

/// `Resize::Scale` 允许放大到目标格数；`Resize::Fit` 不放大（保持旧契约）。
#[test]
fn encode_scaled_upscales_to_target_while_fit_does_not() {
    let picker = super::picker_for_with_cell_size(&caps(GraphicsProtocol::Kitty), Some((10, 20)));
    let img = solid_image(8, 8);
    let fitted = super::InlineImage::encode(&picker, img.clone(), 12, 6).expect("fit");
    assert_eq!((fitted.cols(), fitted.rows()), (1, 1), "Fit 不放大");

    let scaled =
        super::InlineImage::encode_with(&picker, img, 12, 6, Resize::Scale(None)).expect("scale");
    assert_eq!(
        (scaled.cols(), scaled.rows()),
        (12, 6),
        "Scale 按目标格数放大（像素按比例填充）"
    );
}

// ── static_protocol 跨帧 transmit（§6.5 第二组）───────────────────────

#[test]
fn static_protocol_transmit_once_across_frames() {
    let picker = super::picker_for(&caps(GraphicsProtocol::Kitty));
    let proto = super::static_protocol(
        &picker,
        solid_image(64, 64),
        Size::new(8, 8),
        Resize::Fit(None),
    )
    .expect("static protocol 构造失败");

    let mut term = Terminal::new(TestBackend::new(20, 12)).expect("static protocol transmit once across frames: fixture parameters must construct a valid value");
    let area = Rect::new(0, 0, 8, 8);

    // 首帧：transmit 恰好 1 次（整张图一个 transmit，写在 y==0 首行 cell）。
    term.draw(|f| f.render_widget(ratatui_image::Image::new(&proto), area))
        .expect("static protocol transmit once across frames: fixture parameters must construct a valid value");
    assert_eq!(count_transmit(term.backend().buffer()), 1);

    // 第二帧（同一 &Protocol，未重建）：transmit 不再出现，只有占位符。
    term.draw(|f| f.render_widget(ratatui_image::Image::new(&proto), area))
        .expect("static protocol transmit once across frames: fixture parameters must construct a valid value");
    assert_eq!(
        count_transmit(term.backend().buffer()),
        0,
        "第二帧不应再 transmit（AtomicBool 已置位）"
    );
    assert!(
        term.backend()
            .buffer()
            .content()
            .iter()
            .any(|c| c.symbol().contains('\u{10EEEE}')),
        "第二帧应仍有占位符渲染"
    );
}

// ── Sixel 协议（§6.5 协议选择）────────────────────────────────────────

#[test]
fn sixel_protocol_encodes_pixels_for_picker() {
    let picker = super::picker_for_with_cell_size(&caps(GraphicsProtocol::Sixel), Some((8, 16)));
    let proto = super::static_protocol(
        &picker,
        solid_image(8, 8),
        Size::new(4, 2),
        Resize::Fit(None),
    )
    .expect("Sixel static protocol 构造失败");
    let mut term = Terminal::new(TestBackend::new(10, 4)).expect("Sixel test backend");
    term.draw(|f| f.render_widget(ratatui_image::Image::new(&proto), Rect::new(0, 0, 4, 2)))
        .expect("Sixel frame 渲染失败");
    assert!(
        term.backend()
            .buffer()
            .content()
            .iter()
            .any(|cell| cell.symbol().contains("\x1bP")),
        "Sixel 协议应把 DCS 数据写入首格"
    );
}

// ── AsyncImage 后台重编码（§6.5 第三组）───────────────────────────────

#[test]
fn async_image_resizes_off_thread_and_renders() {
    let picker = super::picker_for(&caps(GraphicsProtocol::Kitty));
    let mut async_img = AsyncImage::new(&picker, solid_image(64, 64));
    let mut buf = Buffer::empty(Rect::new(0, 0, 20, 12));
    let area = Rect::new(0, 0, 8, 8);
    let resize = Resize::Fit(None);

    // 初始：协议未编码 → needs_resize 触发。
    assert!(
        async_img.needs_resize(&resize, area.into()).is_some(),
        "新构造的 AsyncImage 应需要首帧 resize"
    );

    // 渲染：非阻塞发出请求（该帧可能暂无编码帧）。
    async_img.render_at(area, &mut buf);

    // 后台线程完成 → 结果应用。
    assert!(
        wait_for_resize(&mut async_img),
        "后台 resize 应在超时内完成"
    );

    // 同尺寸：不再需要 resize。
    assert!(
        async_img.needs_resize(&resize, area.into()).is_none(),
        "已编码尺寸下不应重复 resize"
    );

    // 渲染：首帧 transmit 可见。
    async_img.render_at(area, &mut buf);
    assert_eq!(count_transmit(&buf), 1, "首帧渲染应恰好 transmit 一次");

    // 面积变化 → 再次触发 resize（尺寸变化帧重传整图，协议必需）。
    let smaller = Rect::new(0, 0, 4, 4);
    assert!(
        async_img.needs_resize(&resize, smaller.into()).is_some(),
        "面积变化应触发 resize"
    );
    async_img.render_at(smaller, &mut buf);
    assert!(
        wait_for_resize(&mut async_img),
        "面积变化后的后台 resize 应在超时内完成"
    );
    async_img.render_at(smaller, &mut buf);
    assert_eq!(count_transmit(&buf), 1, "尺寸变化后首帧重新 transmit 一次");
    assert!(
        async_img.needs_resize(&resize, smaller.into()).is_none(),
        "新尺寸下不再重复 resize"
    );
}

#[test]
fn async_image_poll_completed_reports_update() {
    let picker = super::picker_for(&caps(GraphicsProtocol::Kitty));
    let mut async_img = AsyncImage::new(&picker, solid_image(32, 32));
    let mut buf = Buffer::empty(Rect::new(0, 0, 20, 12));
    let area = Rect::new(0, 0, 8, 8);

    // 无请求发出时：无更新。
    assert!(!async_img.poll_completed());

    async_img.render_at(area, &mut buf);
    assert!(wait_for_resize(&mut async_img), "发出请求后应能取回更新");
    // 已取回：再次轮询无更新。
    assert!(!async_img.poll_completed());
}
