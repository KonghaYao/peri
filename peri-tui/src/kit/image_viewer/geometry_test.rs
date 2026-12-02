//! 查看器纯几何：表驱动保护验收条件。
//!
//! 保护点（spec「交互和抢占」）：
//! - 初始适应 ≤ 原图 100%，滚轮范围 `[适应, 400%]`；
//! - 未触及钳制边界时锚点误差 ≤1 格；
//! - 400% 时四角都可达；
//! - 图外滚轮以画布中心为锚（`pointer_anchor` 返回 `None`）。

use ratatui::layout::Rect;

use super::*;

fn approx(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-4,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn fit_scale_matches_acceptance_table() {
    struct Case {
        image: (u32, u32),
        canvas: (u32, u32),
        expected: Option<f32>,
    }
    let cases = [
        // 30 行消息区、10×20 单元格、100 列内容区的 1600×1000 图：占 39×12 格
        // 的面积预算 390×240 像素 → 适应比例 0.24。
        Case {
            image: (1600, 1000),
            canvas: (390, 240),
            expected: Some(0.24),
        },
        // 小图适应比例 >1；初始比例由 `initial_scale` 截到 100%。
        Case {
            image: (100, 100),
            canvas: (400, 200),
            expected: Some(2.0),
        },
        // 宽图受高度限制，纵图受宽度限制。
        Case {
            image: (4000, 100),
            canvas: (800, 600),
            expected: Some(0.2),
        },
        Case {
            image: (100, 4000),
            canvas: (800, 600),
            expected: Some(0.15),
        },
        Case {
            image: (0, 10),
            canvas: (800, 600),
            expected: None,
        },
        Case {
            image: (10, 10),
            canvas: (0, 600),
            expected: None,
        },
    ];
    for case in cases {
        match case.expected {
            Some(expected) => approx(
                fit_scale(case.image, case.canvas).expect("应得到适应比例"),
                expected,
            ),
            None => assert_eq!(fit_scale(case.image, case.canvas), None),
        }
    }
}

#[test]
fn zoom_bounds_start_at_fit_and_cap_at_400_percent() {
    // 大图：下界 = 适应比例。
    let (min, max) = scale_bounds(0.24);
    approx(min, 0.24);
    approx(max, 4.0);
    // 小图：初始比例最高 100%，缩小也不低于 100%。
    let (min, max) = scale_bounds(2.0);
    approx(min, 1.0);
    approx(max, 4.0);
    approx(initial_scale(2.0), 1.0);
    approx(initial_scale(0.24), 0.24);
    // 钳制两端。
    approx(clamp_scale(0.01, (0.24, 4.0)), 0.24);
    approx(clamp_scale(99.0, (0.24, 4.0)), 4.0);
    approx(clamp_scale(f32::NAN, (0.24, 4.0)), 0.24);
}

#[test]
fn clamp_origin_centers_small_images_and_pins_large_ones() {
    // 小图：无论传入多少，都居中。
    assert_eq!(
        clamp_origin((999.0, -999.0), (100, 100), (400, 200), 1.0),
        (150.0, 50.0)
    );
    // 大图：允许范围 [canvas - scaled, 0]。
    let clamped = clamp_origin((100.0, 100.0), (1000, 1000), (400, 200), 1.0);
    assert_eq!(clamped, (0.0, 0.0));
    let clamped = clamp_origin((-9999.0, -9999.0), (1000, 1000), (400, 200), 1.0);
    assert_eq!(clamped, (-600.0, -800.0));
}

#[test]
fn zoom_keeps_pointer_anchor_within_one_cell_when_not_clamped() {
    // 先放大到两轴都超出画布、且远离四边；此时缩放不应触发任何钳制。
    let image = (1600, 1000);
    let canvas = (1000, 800);
    let scale = 1.0;
    let origin = (-300.0, -100.0); // x ∈ [-600, 0], y ∈ [-200, 0]，均不在边界
    let bounds = scale_bounds(fit_scale(image, canvas).expect("适应比例"));

    let pointers = [
        (500.0, 400.0), // 中心
        (300.0, 300.0), // 左上附近
        (700.0, 500.0), // 右下附近
    ];
    for pointer in pointers {
        let before = source_at(origin, scale, pointer);
        let (new_scale, new_origin) =
            zoom_at(origin, scale, image, canvas, pointer, ZOOM_STEP, bounds);
        approx(new_scale, scale * ZOOM_STEP);
        let after_screen = screen_at(new_origin, new_scale, before);
        let error_cells = (
            (after_screen.0 - pointer.0).abs() / 10.0,
            (after_screen.1 - pointer.1).abs() / 20.0,
        );
        assert!(
            error_cells.0 <= 1.0 && error_cells.1 <= 1.0,
            "锚点误差超过 1 格: pointer={pointer:?} error={error_cells:?}"
        );
    }
}

#[test]
fn zoom_at_fit_keeps_center_anchor() {
    // 初始适应时一轴居中、一轴贴边；以画布中心为锚不会触发边界误差。
    let image = (1600, 1000);
    let canvas = (1000, 800);
    let fit = fit_scale(image, canvas).expect("适应比例");
    let scale = initial_scale(fit);
    let origin = clamp_origin(centered_origin(image, canvas, scale), image, canvas, scale);
    let bounds = scale_bounds(fit);
    let center = canvas_center(canvas);
    let before = source_at(origin, scale, center);
    let (new_scale, new_origin) = zoom_at(origin, scale, image, canvas, center, ZOOM_STEP, bounds);
    let after = source_at(new_origin, new_scale, center);
    approx(after.0, before.0);
    approx(after.1, before.1);
}

#[test]
fn zoom_repeated_steps_clamp_at_range_ends() {
    let image = (1600, 1000);
    let canvas = (390, 240);
    let fit = fit_scale(image, canvas).expect("适应比例");
    let mut scale = initial_scale(fit);
    let mut origin = centered_origin(image, canvas, scale);
    let bounds = scale_bounds(fit);
    for _ in 0..64 {
        let (next_scale, next_origin) = zoom_at(
            origin,
            scale,
            image,
            canvas,
            canvas_center(canvas),
            1.0 / ZOOM_STEP,
            bounds,
        );
        scale = next_scale;
        origin = next_origin;
    }
    approx(scale, fit);
    for _ in 0..64 {
        let (next_scale, next_origin) = zoom_at(
            origin,
            scale,
            image,
            canvas,
            canvas_center(canvas),
            ZOOM_STEP,
            bounds,
        );
        scale = next_scale;
        origin = next_origin;
    }
    approx(scale, MAX_SCALE);
}

#[test]
fn pointer_anchor_returns_none_outside_image_and_clamps_edges() {
    let canvas = Rect::new(0, 0, 40, 10); // 400×200 像素
    let image = (100, 100);
    let origin = (150.0, 50.0);
    let cell = (10, 20);

    // 单元格中心 (155, 50) 在图片内。
    let anchor = pointer_anchor(canvas, (15, 2), origin, 1.0, image, cell).expect("图片内");
    assert_eq!(anchor, (155.0, 50.0));
    // 空白画布 → None（调用方改用画布中心）。
    assert_eq!(
        pointer_anchor(canvas, (0, 0), origin, 1.0, image, cell),
        None
    );
    // 紧贴图片左边的单元格：中心仍在图外 → None。
    assert_eq!(
        pointer_anchor(canvas, (14, 2), origin, 1.0, image, cell),
        None
    );
    // 画布外 → None。
    assert_eq!(
        pointer_anchor(canvas, (99, 2), origin, 1.0, image, cell),
        None
    );
}

#[test]
fn source_window_covers_image_or_visible_slice() {
    // 小图完整落在画布内。
    let window = source_window((100, 100), (150.0, 50.0), 1.0, (400, 200)).expect("窗口");
    assert!(window.is_full_image((100, 100)));
    assert_eq!(
        (window.dest_x, window.dest_y, window.dest_w, window.dest_h),
        (150, 50, 100, 100)
    );

    // 放大后只编码画布可见区域（800×600 像素）。
    let window = source_window((4000, 2000), (-100.0, -50.0), 1.0, (800, 600)).expect("窗口");
    assert_eq!(
        (
            window.source_x,
            window.source_y,
            window.source_w,
            window.source_h
        ),
        (100, 50, 800, 600)
    );
    assert_eq!(
        (window.dest_x, window.dest_y, window.dest_w, window.dest_h),
        (0, 0, 800, 600)
    );

    // 完全在画布外 → None。
    assert_eq!(
        source_window((100, 100), (500.0, 500.0), 1.0, (400, 200)),
        None
    );
}

#[test]
fn four_corners_reachable_at_400_percent() {
    let image = (4000, 2000);
    let canvas = (800, 600);
    let scale = MAX_SCALE;
    let bounds = scale_bounds(0.1);
    assert_eq!(scale, bounds.1);

    // 画布水平/垂直都能到达首/尾源像素。
    let corners = [
        ((0.0, 0.0), true, true, false, false),
        ((-(4000.0 * scale - 800.0), 0.0), false, true, true, false),
        ((0.0, -(2000.0 * scale - 600.0)), true, false, false, true),
        (
            (-(4000.0 * scale - 800.0), -(2000.0 * scale - 600.0)),
            false,
            false,
            true,
            true,
        ),
    ];
    for (origin, left, top, right, bottom) in corners {
        let origin = clamp_origin(origin, image, canvas, scale);
        let window = source_window(image, origin, scale, canvas).expect("窗口");
        assert_eq!(window.source_x == 0, left, "origin={origin:?}");
        assert_eq!(window.source_y == 0, top, "origin={origin:?}");
        assert_eq!(
            window.source_x + window.source_w == image.0,
            right,
            "origin={origin:?}"
        );
        assert_eq!(
            window.source_y + window.source_h == image.1,
            bottom,
            "origin={origin:?}"
        );
    }
}

#[test]
fn destination_cells_fits_encoded_frame_inside_canvas() {
    let canvas = Rect::new(10, 5, 80, 30);
    let cell = (10, 20);
    let window = SourceWindow {
        source_x: 0,
        source_y: 0,
        source_w: 800,
        source_h: 600,
        dest_x: 0,
        dest_y: 0,
        dest_w: 800,
        dest_h: 600,
    };
    assert_eq!(
        destination_cells(&window, canvas, cell),
        Some(Rect::new(10, 5, 80, 30))
    );
    // 非格对齐的目标矩形：向上取整后越过右/下边缘，整体左/上移一格。
    let window = SourceWindow {
        dest_x: 15,
        dest_y: 10,
        dest_w: 795,
        dest_h: 590,
        ..window
    };
    assert_eq!(
        destination_cells(&window, canvas, cell),
        Some(Rect::new(10, 5, 80, 30))
    );
}

#[test]
fn image_cells_reports_visible_image_rect() {
    let canvas = Rect::new(2, 3, 40, 10);
    let rect = image_cells((150.0, 50.0), 1.0, (100, 100), canvas, (10, 20)).expect("图片矩形");
    assert_eq!(rect, Rect::new(17, 5, 10, 6));
    assert_eq!(
        image_cells((500.0, 500.0), 1.0, (100, 100), canvas, (10, 20)),
        None,
        "完全在画布外"
    );
}
