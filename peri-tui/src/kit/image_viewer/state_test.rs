//! 查看器状态机、版本门与关闭恢复目标。
//!
//! 保护点：
//! - 打开适应 ≤100%，滚轮范围 `[适应, 400%]`，四角可平移到达；
//! - 会话重置/切图/字体或协议变化后，旧完成事件（含失败回写）被版本门拒绝；
//! - 关闭返回打开前的阅读锚点、跟随模式与焦点；
//! - 解码/编码真实后台链路能到达 Ready（表驱动之外的集成检查）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use fluent_bundle::FluentValue;
use image::{DynamicImage, RgbaImage};
use serial_test::serial;

use crate::i18n;
use crate::kit::image_viewer::ReadingAnchorKey;
use crate::kit::image_viewer::geometry::{canvas_center, canvas_pixels, source_at};
use crate::kit::terminal_caps::{GraphicsProtocol, TerminalCaps};

use super::*;

fn solid(width: u32, height: u32) -> Arc<DynamicImage> {
    Arc::new(DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        width,
        height,
        image::Rgba([200, 40, 40, 255]),
    )))
}

fn caps(graphics: GraphicsProtocol) -> TerminalCaps {
    TerminalCaps {
        graphics,
        ..TerminalCaps::default()
    }
}

fn kitty() -> TerminalCaps {
    caps(GraphicsProtocol::Kitty)
}

fn no_protocol() -> TerminalCaps {
    caps(GraphicsProtocol::None)
}

fn term() -> Rect {
    Rect::new(0, 0, 80, 24)
}

fn open(source: &str, version: u64, session: u64, restore: RestoreTarget) -> ViewerOpen {
    open_request(
        ViewerSourceId::File(source.to_string()),
        version,
        session,
        restore,
    )
}

fn viewer_with(width: u32, height: u32, caps: TerminalCaps, restore: RestoreTarget) -> ImageViewer {
    let mut viewer = ImageViewer::new();
    viewer.open_with_image_for_test(
        open("/tmp/demo.png", 1, 7, restore),
        term(),
        (10, 20),
        caps,
        solid(width, height),
    );
    viewer
}

fn approx(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.01,
        "expected {expected}, got {actual}"
    );
}

#[serial]
#[test]
fn initial_view_fits_canvas_and_never_exceeds_100_percent() {
    // 大图：适应比例 0.36（74×18 格 × 10×20 像素 = 740×360）。
    let viewer = viewer_with(1600, 1000, no_protocol(), RestoreTarget::default());
    approx(viewer.scale(), 0.36);
    approx(viewer.fit().expect("应有适应比例"), 0.36);
    assert_eq!(viewer.zoom_percent(), Some(36));
    approx(viewer.origin().0, 82.0);
    approx(viewer.origin().1, 0.0);

    // 小图：适应比例 3.6，但初始比例截到 100%。
    let viewer = viewer_with(100, 100, no_protocol(), RestoreTarget::default());
    approx(viewer.scale(), 1.0);
    assert_eq!(viewer.zoom_percent(), Some(100));
    approx(viewer.origin().0, 320.0);
    approx(viewer.origin().1, 130.0);
}

#[serial]
#[test]
fn wheel_zoom_clamps_to_fit_and_400_percent() {
    let mut viewer = viewer_with(1600, 1000, no_protocol(), RestoreTarget::default());
    for _ in 0..64 {
        viewer.wheel(true, None);
    }
    approx(viewer.scale(), 4.0);
    assert_eq!(viewer.zoom_percent(), Some(400));
    for _ in 0..64 {
        viewer.wheel(false, None);
    }
    approx(viewer.scale(), 0.36);

    // 小图缩小不回到适应尺寸（>100%），而是停在初始 100%。
    let mut viewer = viewer_with(100, 100, no_protocol(), RestoreTarget::default());
    for _ in 0..8 {
        viewer.wheel(false, None);
    }
    approx(viewer.scale(), 1.0);
}

#[serial]
#[test]
fn wheel_outside_image_uses_canvas_center_anchor() {
    let mut viewer = viewer_with(100, 100, no_protocol(), RestoreTarget::default());
    let canvas = viewer.canvas_rect().expect("画布");
    // 空白角落：图片只有 10×5 格，位于画布中央。
    viewer.wheel(true, Some((canvas.x, canvas.y)));
    let blank = (viewer.scale(), viewer.origin());
    viewer.fit_to_canvas();
    viewer.wheel(true, None);
    let center = (viewer.scale(), viewer.origin());
    approx(blank.0, center.0);
    approx(blank.1.0, center.1.0);
    approx(blank.1.1, center.1.1);
}

#[serial]
#[test]
fn wheel_over_image_uses_pointer_anchor() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    viewer.force_scale_for_test(1.0, (-400.0, -300.0));
    let canvas = viewer.canvas_rect().expect("画布");
    viewer.wheel(true, Some((canvas.x + 5, canvas.y + 5)));
    let pointer = (viewer.scale(), viewer.origin());
    viewer.force_scale_for_test(1.0, (-400.0, -300.0));
    viewer.wheel(true, None);
    let center = (viewer.scale(), viewer.origin());
    approx(pointer.0, center.0);
    assert!(
        (pointer.1.0 - center.1.0).abs() > 10.0 || (pointer.1.1 - center.1.1).abs() > 10.0,
        "图片外的中心锚点不应与指针锚点相同: pointer={pointer:?} center={center:?}"
    );
}

#[serial]
#[test]
fn wheel_step_is_times_or_div_1_2() {
    let mut viewer = viewer_with(1600, 1000, no_protocol(), RestoreTarget::default());
    viewer.force_scale_for_test(1.0, (-400.0, -300.0));
    assert!(viewer.wheel(true, None));
    approx(viewer.scale(), 1.2);
    assert!(viewer.wheel(false, None));
    approx(viewer.scale(), 1.0);
}

#[serial]
#[test]
fn keyboard_actions_match_toolbar_actions() {
    let mut by_key = viewer_with(1600, 1000, no_protocol(), RestoreTarget::default());
    let mut by_api = viewer_with(1600, 1000, no_protocol(), RestoreTarget::default());
    assert!(by_key.apply_key(ViewerKey::ZoomIn));
    assert!(by_api.zoom_in());
    approx(by_key.scale(), by_api.scale());
    approx(by_key.origin().0, by_api.origin().0);
    approx(by_key.origin().1, by_api.origin().1);

    assert!(by_key.apply_key(ViewerKey::Fit));
    assert!(by_api.fit_to_canvas());
    approx(by_key.scale(), by_api.scale());
    approx(by_key.origin().0, by_api.origin().0);
    approx(by_key.origin().1, by_api.origin().1);

    // 方向键平移与 API 等价（先放大到两轴都可平移）。
    by_key.force_scale_for_test(1.0, (-400.0, -300.0));
    by_api.force_scale_for_test(1.0, (-400.0, -300.0));
    assert!(by_key.apply_key(ViewerKey::PanRight));
    assert!(by_api.pan_cells(1, 0));
    approx(by_key.origin().0, by_api.origin().0);
    approx(by_key.origin().0, -390.0);
    assert!(by_key.apply_key(ViewerKey::PanDown));
    assert!(by_api.pan_cells(0, 1));
    approx(by_key.origin().1, by_api.origin().1);
    approx(by_key.origin().1, -280.0);
}

#[serial]
#[test]
fn drag_pans_and_clamps_four_corners_then_releases() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    viewer.force_scale_for_test(1.0, (-400.0, -300.0));
    viewer.begin_drag((10, 10));
    assert!(viewer.drag_to((20, 15)));
    approx(viewer.origin().0, -300.0);
    approx(viewer.origin().1, -200.0);
    // 正向拖到边界 → 钳在左上可达位置 (0, 0)。
    assert!(viewer.drag_to((1000, 1000)));
    approx(viewer.origin().0, 0.0);
    approx(viewer.origin().1, 0.0);
    // 从右下按下向左上拖 → 钳在右下可达位置。
    assert!(viewer.end_drag());
    viewer.begin_drag((1000, 1000));
    assert!(viewer.drag_to((0, 0)));
    approx(viewer.origin().0, -860.0);
    approx(viewer.origin().1, -640.0);
    assert!(viewer.end_drag());
    assert_eq!(viewer.gesture(), ViewerGesture::Idle);
    assert!(!viewer.drag_to((10, 10)), "松手后不再平移");
}

#[serial]
#[test]
fn cancel_gesture_stops_drag_without_moving_image() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    viewer.force_scale_for_test(1.0, (-400.0, -300.0));
    viewer.begin_drag((10, 10));
    viewer.cancel_gesture();
    assert_eq!(viewer.gesture(), ViewerGesture::Idle);
    assert!(!viewer.drag_to((20, 20)));
    approx(viewer.origin().0, -400.0);
    approx(viewer.origin().1, -300.0);
}

#[serial]
#[test]
fn open_zoom_pan_close_state_machine() {
    let restore = RestoreTarget {
        follow: ViewerFollow::BrowseHistory,
        anchor: Some(ReadingAnchorKey {
            entry: "assistant:42".to_string(),
            row: 3,
        }),
        focused_entry: Some(4),
        input_focus: false,
    };
    let mut viewer = viewer_with(1600, 1000, no_protocol(), restore.clone());
    assert!(viewer.is_open());
    viewer.apply_key(ViewerKey::ZoomIn);
    viewer.apply_key(ViewerKey::PanRight);
    assert!(viewer.zoom_percent().expect("比例") > 36);

    let close = viewer.close();
    assert_eq!(close.restore, Some(restore));
    assert!(!viewer.is_open());
    assert_eq!(viewer.status(), ViewerStatus::Idle);
    assert_eq!(viewer.zoom_percent(), None);
    // 重复关闭：幂等，不再返回恢复目标。
    let close = viewer.close();
    assert_eq!(close.restore, None);
    assert_eq!(close.cleanup, ViewerCleanup::Nothing);
}

#[serial]
#[test]
fn close_reports_backend_cleanup_plan() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    assert_eq!(viewer.cleanup_plan(), ViewerCleanup::Automatic);
    let close = viewer.close();
    assert_eq!(close.cleanup, ViewerCleanup::Automatic);

    let mut viewer = ImageViewer::new();
    assert_eq!(
        viewer.on_session_reset(1),
        ViewerCleanup::Nothing,
        "未打开时没有像素层"
    );
}

#[serial]
#[test]
fn session_reset_closes_and_rejects_stale_completion() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    let stamp = viewer.current_decode_stamp().expect("解码戳");
    let cleanup = viewer.on_session_reset(99);
    assert_eq!(cleanup, ViewerCleanup::Automatic);
    assert!(!viewer.is_open());
    assert_eq!(viewer.session(), 99);
    assert_eq!(viewer.status(), ViewerStatus::Idle);

    // 迟到的成功/失败回写都被拒绝。
    assert!(!viewer.apply_decode(DecodeOutcome {
        stamp: stamp.clone(),
        result: Ok(solid(10, 10)),
    }));
    assert!(!viewer.apply_decode(DecodeOutcome {
        stamp,
        result: Err("io"),
    }));
    assert_eq!(viewer.status(), ViewerStatus::Idle);
    assert_eq!(viewer.last_error(), None);
    assert_eq!(viewer.close().restore, None, "会话重置丢弃恢复目标");
}

#[serial]
#[test]
fn close_rejects_late_decode_and_encode_results() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    let decode_stamp = viewer.current_decode_stamp().expect("解码戳");
    let encode_stamp = viewer.current_encode_stamp().expect("编码戳");
    let _ = viewer.close();
    assert!(!viewer.apply_decode(DecodeOutcome {
        stamp: decode_stamp,
        result: Ok(solid(10, 10)),
    }));
    assert!(!viewer.apply_encode(EncodeOutcome {
        stamp: encode_stamp,
        rect: Rect::new(0, 0, 1, 1),
        result: Err("io"),
    }));
    assert_eq!(viewer.status(), ViewerStatus::Idle);
    assert!(!viewer.is_open());
}

#[serial]
#[test]
fn switch_source_rejects_old_decode_and_encode() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    let decode_stamp = viewer.current_decode_stamp().expect("解码戳");
    let encode_stamp = viewer.current_encode_stamp().expect("编码戳");
    viewer.switch_source(ViewerSourceId::File("/tmp/new.png".to_string()), 2);
    assert_eq!(
        viewer.source(),
        Some(&ViewerSourceId::File("/tmp/new.png".to_string()))
    );
    assert!(!viewer.apply_decode(DecodeOutcome {
        stamp: decode_stamp,
        result: Ok(solid(10, 10)),
    }));
    assert!(!viewer.apply_encode(EncodeOutcome {
        stamp: encode_stamp,
        rect: Rect::new(0, 0, 1, 1),
        result: Err("io"),
    }));
    assert_ne!(viewer.status(), ViewerStatus::Failed);
}

#[serial]
#[test]
fn font_or_protocol_change_invalidates_old_encode_failure() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    let old_stamp = viewer.current_encode_stamp().expect("编码戳");
    let _ = viewer.on_backend(term(), Some((12, 24)), kitty());
    assert!(!viewer.apply_encode(EncodeOutcome {
        stamp: old_stamp,
        rect: Rect::new(0, 0, 1, 1),
        result: Err("io"),
    }));
    assert_ne!(viewer.last_error(), Some("io"));

    let old_stamp = viewer.current_encode_stamp().expect("编码戳");
    let cleanup = viewer.on_backend(term(), Some((12, 24)), no_protocol());
    assert_eq!(cleanup, ViewerCleanup::Automatic);
    assert_eq!(viewer.status(), ViewerStatus::NoProtocol);
    assert!(!viewer.apply_encode(EncodeOutcome {
        stamp: old_stamp,
        rect: Rect::new(0, 0, 1, 1),
        result: Err("io"),
    }));
}

#[serial]
#[test]
fn backend_change_keeps_center_source_when_not_clamped() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    viewer.force_scale_for_test(1.0, (-400.0, -300.0));
    let before_canvas = viewer.canvas_rect().expect("旧画布");
    let before_px = canvas_pixels(before_canvas, (10, 20)).expect("旧画布像素");
    let before = source_at(viewer.origin(), viewer.scale(), canvas_center(before_px));

    let cleanup = viewer.on_backend(Rect::new(0, 0, 100, 30), Some((10, 20)), kitty());
    assert_eq!(cleanup, ViewerCleanup::Automatic);
    let after_canvas = viewer.canvas_rect().expect("新画布");
    let after_px = canvas_pixels(after_canvas, (10, 20)).expect("新画布像素");
    let after = source_at(viewer.origin(), viewer.scale(), canvas_center(after_px));
    approx(after.0, before.0);
    approx(after.1, before.1);
}

#[serial]
#[test]
fn encode_failure_is_rejected_after_transform_changes() {
    let mut viewer = viewer_with(1600, 1000, kitty(), RestoreTarget::default());
    let stamp = viewer.current_encode_stamp().expect("编码戳");
    assert!(viewer.apply_encode(EncodeOutcome {
        stamp: stamp.clone(),
        rect: Rect::new(0, 0, 1, 1),
        result: Err("encode"),
    }));
    assert_eq!(viewer.status(), ViewerStatus::Failed);
    assert_eq!(viewer.last_error(), Some("encode"));

    // 变换后旧失败戳失效，新的失败回写才能生效。
    viewer.force_scale_for_test(1.0, (-400.0, -300.0));
    assert!(!viewer.apply_encode(EncodeOutcome {
        stamp,
        rect: Rect::new(0, 0, 1, 1),
        result: Err("stale"),
    }));
    assert_eq!(viewer.last_error(), Some("encode"));
}

#[serial]
#[test]
fn request_pipeline_reaches_ready_and_reencodes_after_zoom() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("viewer.png");
    DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        80,
        40,
        image::Rgba([10, 120, 220, 255]),
    ))
    .save(&path)
    .expect("写 PNG");
    let source = ViewerSourceId::File(path.to_string_lossy().into_owned());
    let version =
        crate::kit::image_view::source_version(source.as_image_source()).expect("文件来源应有版本");

    let mut viewer = ImageViewer::new();
    viewer.open(
        open_request(source, version, 11, RestoreTarget::default()),
        term(),
        Some((10, 20)),
        kitty(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && viewer.status() != ViewerStatus::Ready {
        viewer.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        viewer.status(),
        ViewerStatus::Ready,
        "后台解码+编码应到达 Ready（last_error={:?}）",
        viewer.last_error()
    );
    let (_, rect) = viewer.current_image().expect("Ready 应有一帧");
    let canvas = viewer.canvas_rect().expect("画布");
    assert!(rect.width > 0 && rect.height > 0);
    assert!(rect.x >= canvas.x && rect.right() <= canvas.right());

    let before = viewer.zoom_percent().expect("比例");
    assert!(viewer.wheel(
        true,
        Some((canvas.x + canvas.width / 2, canvas.y + canvas.height / 2))
    ));
    assert!(viewer.zoom_percent().expect("比例") > before);
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && viewer.status() != ViewerStatus::Ready {
        viewer.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        viewer.status(),
        ViewerStatus::Ready,
        "缩放后应重新编码（last_error={:?}）",
        viewer.last_error()
    );
    let _ = viewer.close();
}

#[serial]
#[test]
fn no_protocol_viewer_does_not_request_decode() {
    let mut viewer = ImageViewer::new();
    viewer.open(
        open("/tmp/missing.png", 1, 1, RestoreTarget::default()),
        term(),
        None,
        no_protocol(),
    );
    assert_eq!(viewer.status(), ViewerStatus::NoProtocol);
    assert!(!viewer.poll(), "无协议时不应有后台结果");
    assert!(viewer.current_image().is_none());
}

#[serial]
#[test]
fn too_small_terminal_reports_status_and_does_not_request() {
    let mut viewer = ImageViewer::new();
    viewer.open(
        open("/tmp/missing.png", 1, 1, RestoreTarget::default()),
        Rect::new(0, 0, 20, 6),
        Some((10, 20)),
        kitty(),
    );
    assert_eq!(viewer.status(), ViewerStatus::TooSmall);
    assert_eq!(viewer.canvas_rect(), None);
}

#[serial]
#[test]
fn viewer_i18n_keys_exist_in_both_locales() {
    for lang in ["en", "zh-CN"] {
        let lc = i18n::LcRegistry::new(Some(lang));
        for key in [
            "image-viewer-upload-name",
            "image-viewer-action-zoom-out",
            "image-viewer-action-zoom-in",
            "image-viewer-action-fit",
            "image-viewer-action-close",
            "image-viewer-status-loading",
            "image-viewer-status-error",
            "image-viewer-status-no-protocol",
            "image-viewer-status-too-small",
            "image-viewer-cleanup-repaint",
        ] {
            assert_ne!(lc.tr(key), key, "{lang}: 缺少 {key}");
        }
        let title = lc.tr_args(
            "image-viewer-title",
            &[("name".to_string(), FluentValue::from("demo.png"))],
        );
        assert!(title.contains("demo.png"), "{lang}: 标题缺少名称 {title}");
        let percent = lc.tr_args(
            "image-viewer-zoom-percent",
            &[("percent".to_string(), FluentValue::from(120u64))],
        );
        assert!(percent.contains("120"), "{lang}: 比例缺少数值 {percent}");
    }
}
