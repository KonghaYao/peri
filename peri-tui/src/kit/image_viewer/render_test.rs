//! 查看器渲染：外壳/工具栏/状态文案与当前图片帧。

use std::sync::Arc;

use image::{DynamicImage, RgbaImage};
use peri_theme::atoms::THEME_ATOM;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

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
    let mut search_from = 0;
    for expected in [" − ", "100%", " + ", " Fit ", " × "] {
        let Some(offset) = toolbar_row[search_from..].find(expected) else {
            panic!("工具栏缺少或乱序 {expected:?}: {toolbar_row:?}");
        };
        search_from += offset + expected.len();
    }

    let layout = super::super::layout::layout(viewer.term_rect(), &viewer.chrome()).expect("布局");
    let toolbar = layout.toolbar;
    let theme = THEME_ATOM.state().read().clone();
    for rect in [
        toolbar.zoom_out,
        toolbar.zoom_in,
        toolbar.fit,
        toolbar.close,
    ] {
        let style = buf.cell((rect.x, rect.y)).expect("动作按钮单元格").style();
        assert_eq!(style.fg, Some(theme.semantic.accent), "动作按钮使用强调色");
        assert!(
            style.add_modifier.contains(Modifier::REVERSED),
            "动作按钮使用反色填充"
        );
    }
    let percent_style = buf
        .cell((toolbar.percent.x, toolbar.percent.y))
        .expect("比例标签单元格")
        .style();
    assert_eq!(percent_style.fg, Some(theme.semantic.text.primary));
    assert!(!percent_style.add_modifier.contains(Modifier::REVERSED));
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

/// 查看器先按主题背景清空外框内区：下层聊天文字不得从画布/空白处透出。
#[serial]
#[test]
fn viewer_clears_overlay_background_before_drawing() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let viewer = viewer_with_image();
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 24));
    for y in 0..24 {
        buf.set_string(
            0,
            y,
            "underlying chat text must not show through",
            Style::default(),
        );
    }
    draw_viewer(&mut buf, &viewer);

    let layout = super::super::layout::layout(viewer.term_rect(), &viewer.chrome()).expect("布局");
    let inner = Rect::new(
        layout.frame.x,
        layout.frame.y.saturating_add(1),
        layout.frame.width,
        layout.frame.height.saturating_sub(2),
    );
    let bg = THEME_ATOM.state().read().component.popup.bg;
    let row: String = (inner.left()..inner.right())
        .filter_map(|x| buf.cell((x, inner.y)).map(|cell| cell.symbol().to_string()))
        .collect();
    assert!(
        !row.contains("underlying"),
        "外框内区不应透出下层聊天文字：{row:?}"
    );
    let cell = buf.cell((inner.x, inner.y)).expect("内区单元格");
    assert_eq!(cell.symbol(), " ", "内区先清空再绘制");
    assert_eq!(cell.style().bg, Some(bg), "内区使用弹窗背景色");
    // 遮罩区域（外框之外）仍保留底层内容，点击语义由命中层负责。
    assert!(
        buf[(0, 0)].symbol().contains('u'),
        "外框之外不清屏：{:?}",
        buf[(0, 0)].symbol()
    );
}

/// 退化态：清屏 + 状态文案 + 关闭提示（Esc/点击），保证小窗口仍可退出。
#[serial]
#[test]
fn degenerate_draw_shows_status_and_close_hint_on_theme_background() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let term = Rect::new(0, 0, 30, 8);
    let mut buf = Buffer::empty(term);
    for y in 0..8 {
        buf.set_string(0, y, "chat underneath", Style::default());
    }
    draw_degenerate(&mut buf, term, ViewerStatus::TooSmall);

    let rows: Vec<String> = (0..8).map(|y| buffer_text(&buf, y)).collect();
    assert!(
        rows.iter().any(|row| row.contains("too small")),
        "退化态保留状态文案：{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("Esc") && row.contains("close")),
        "退化态显示关闭提示：{rows:?}"
    );
    let cell = buf.cell((0, 0)).expect("终端单元格");
    assert_eq!(cell.symbol(), " ", "退化态先清屏");
    let bg = THEME_ATOM.state().read().component.popup.bg;
    assert_eq!(cell.style().bg, Some(bg));
}
