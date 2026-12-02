//! 查看器渲染：外壳/工具栏/状态文案与当前图片帧。

use std::sync::Arc;

use image::{DynamicImage, RgbaImage};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::kit::image_preview::InlineImageEncoder;
use crate::kit::terminal_caps::{GraphicsProtocol, TerminalCaps};

use serial_test::serial;

use super::*;
use crate::kit::image_viewer::model::ViewerStatus;
use crate::kit::image_viewer::state::{ImageViewer, ViewerOpen};
use crate::kit::image_viewer::{RestoreTarget, ViewerSourceId};

fn kitty() -> TerminalCaps {
    TerminalCaps {
        graphics: GraphicsProtocol::Kitty,
        ..TerminalCaps::default()
    }
}

fn solid(width: u32, height: u32) -> Arc<DynamicImage> {
    Arc::new(DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        width,
        height,
        image::Rgba([30, 160, 80, 255]),
    )))
}

fn viewer_with_image() -> ImageViewer {
    let mut viewer = ImageViewer::new();
    let restore = RestoreTarget::default();
    viewer.open_with_image_for_test(
        ViewerOpen {
            source: ViewerSourceId::File("/tmp/demo.png".to_string()),
            source_version: 1,
            session: 1,
            restore,
        },
        Rect::new(0, 0, 80, 24),
        (10, 20),
        kitty(),
        solid(80, 40),
    );
    viewer
}

fn buffer_text(buf: &Buffer, row: u16) -> String {
    (0..buf.area.width)
        .map(|x| {
            buf.cell((x, row))
                .map(|cell| cell.symbol().to_string())
                .unwrap_or_else(|| " ".to_string())
        })
        .collect()
}

fn count_transmit(buf: &Buffer) -> usize {
    buf.content()
        .iter()
        .filter(|cell| cell.symbol().contains("\x1b_G"))
        .count()
}

#[serial]
#[test]
fn draws_frame_title_toolbar_and_percent() {
    let viewer = viewer_with_image();
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
    draw_viewer(&mut buf, &viewer);

    let title_row = buffer_text(&buf, 1);
    assert!(
        title_row.contains("Image viewer") && title_row.contains("demo.png"),
        "标题应包含查看器与文件名: {title_row:?}"
    );
    let toolbar_row = buffer_text(&buf, 21);
    for expected in ["[−]", "100%", "[+]", "[Fit]", "[×]"] {
        assert!(
            toolbar_row.contains(expected),
            "工具栏缺少 {expected:?}: {toolbar_row:?}"
        );
    }
}

#[serial]
#[test]
fn draws_encoded_pixels_in_canvas() {
    let mut viewer = viewer_with_image();
    let encoder = InlineImageEncoder::for_caps(&kitty(), Some((10, 20))).expect("Kitty 编码器");
    let encoded = Arc::new(
        encoder
            .encode_scaled((*solid(80, 40)).clone(), 8, 4)
            .expect("编码"),
    );
    viewer.install_encoded_for_test(encoded, Rect::new(10, 5, 8, 4));

    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
    draw_viewer(&mut buf, &viewer);
    assert!(count_transmit(&buf) > 0, "应绘制 Kitty 占位符");
}

#[serial]
#[test]
fn draws_loading_status_until_frame_ready() {
    let viewer = viewer_with_image();
    assert_eq!(viewer.status(), ViewerStatus::Loading);
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
    draw_viewer(&mut buf, &viewer);
    let canvas = viewer.canvas_rect().expect("画布");
    let text = buffer_text(&buf, canvas.y + canvas.height / 2);
    assert!(
        text.contains("Loading image"),
        "加载状态应显示在画布中央: {text:?}"
    );
}

#[serial]
#[test]
fn draws_no_protocol_status() {
    let mut viewer = ImageViewer::new();
    viewer.open(
        ViewerOpen {
            source: ViewerSourceId::File("/tmp/demo.png".to_string()),
            source_version: 1,
            session: 1,
            restore: RestoreTarget::default(),
        },
        Rect::new(0, 0, 80, 24),
        None,
        TerminalCaps::default(),
    );
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
    draw_viewer(&mut buf, &viewer);
    let canvas = viewer.canvas_rect().expect("画布");
    let text = buffer_text(&buf, canvas.y + canvas.height / 2);
    assert!(
        text.contains("close the viewer"),
        "无协议应给出明确文字状态: {text:?}"
    );
}

#[serial]
#[test]
fn too_small_terminal_draws_nothing_without_panicking() {
    let mut viewer = ImageViewer::new();
    viewer.open(
        ViewerOpen {
            source: ViewerSourceId::File("/tmp/demo.png".to_string()),
            source_version: 1,
            session: 1,
            restore: RestoreTarget::default(),
        },
        Rect::new(0, 0, 20, 6),
        Some((10, 20)),
        kitty(),
    );
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
    draw_viewer(&mut buf, &viewer);
    assert!(buffer_text(&buf, 0).trim().is_empty());
}

#[serial]
#[test]
fn cleanup_notice_text_only_for_repaint_required() {
    assert_eq!(cleanup_text(ViewerCleanup::Automatic), None);
    assert_eq!(cleanup_text(ViewerCleanup::Nothing), None);
    let text = cleanup_text(ViewerCleanup::Repaint).expect("Sixel 需要说明文案");
    assert!(text.contains("cleanup"), "清理说明应可读: {text:?}");
}
