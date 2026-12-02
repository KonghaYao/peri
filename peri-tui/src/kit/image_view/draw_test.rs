//! 共享绘制几何：水平居中、区域越界拒绝、视口矩形折算与可见裁切。

use ratatui::layout::Rect;

use super::draw::{DrawRegion, centered_rect, centered_x, draw_region};

#[test]
fn centered_rect_centers_horizontally_and_aligns_top() {
    let area = Rect::new(5, 3, 40, 10);
    assert_eq!(
        centered_rect(area, 20, 4),
        Some(Rect::new(15, 3, 20, 4)),
        "水平居中、顶部对齐"
    );
    assert_eq!(centered_x(40, 20), 10);
    assert_eq!(centered_x(20, 40), 0, "不产生负偏移");
}

#[test]
fn centered_rect_rejects_overflow_and_empty() {
    let area = Rect::new(0, 0, 10, 4);
    assert_eq!(centered_rect(area, 11, 2), None, "宽超出区域");
    assert_eq!(centered_rect(area, 2, 5), None, "高超出区域");
    assert_eq!(centered_rect(area, 0, 2), None);
    assert_eq!(centered_rect(area, 2, 0), None);
}

#[test]
fn draw_region_maps_viewport_rows_and_clips_vertical_edges() {
    let area = Rect::new(2, 4, 60, 20);
    assert_eq!(
        draw_region(area, 6, 3, 10, 20, 3),
        Some(DrawRegion {
            rect: Rect::new(12, 7, 20, 3),
            skip_rows: 0,
            horizontal_overflow: false,
        }),
        "屏幕行 = 区域顶 + 视觉行 - 滚动偏移"
    );
    assert_eq!(
        draw_region(area, 2, 3, 0, 20, 3),
        Some(DrawRegion {
            rect: Rect::new(2, 4, 20, 2),
            skip_rows: 1,
            horizontal_overflow: false,
        }),
        "上方部分可见：裁到可见区并从第 1 行开始画"
    );
    assert_eq!(
        draw_region(area, 25, 7, 0, 20, 3),
        Some(DrawRegion {
            rect: Rect::new(2, 22, 20, 2),
            skip_rows: 0,
            horizontal_overflow: false,
        }),
        "下方部分可见：高度裁到区域底"
    );
    assert_eq!(draw_region(area, 2, 5, 0, 20, 3), None, "滚出视口上方不画");
    assert_eq!(draw_region(area, 22, 0, 0, 20, 3), None, "越过区域底部不画");
    assert_eq!(draw_region(area, 4, 0, 0, 0, 3), None);
}

/// 横向越界不再整图跳过：返回可见交集并标记，调用方据此画状态标签。
#[test]
fn draw_region_reports_horizontal_overflow_with_visible_rect() {
    let area = Rect::new(2, 4, 60, 20);
    assert_eq!(
        draw_region(area, 4, 0, 50, 20, 3),
        Some(DrawRegion {
            rect: Rect::new(52, 8, 10, 3),
            skip_rows: 0,
            horizontal_overflow: true,
        }),
        "右侧越界：保留可见列并标记横向越界"
    );
    assert_eq!(
        draw_region(area, 4, 0, 0, 20, 3),
        Some(DrawRegion {
            rect: Rect::new(2, 8, 20, 3),
            skip_rows: 0,
            horizontal_overflow: false,
        }),
        "完整可见不标记越界"
    );
    assert_eq!(
        draw_region(area, 2, 3, 0, 20, 3),
        Some(DrawRegion {
            rect: Rect::new(2, 4, 20, 2),
            skip_rows: 1,
            horizontal_overflow: false,
        }),
        "纵向裁切保持原语义"
    );
    assert_eq!(
        draw_region(area, 4, 0, 100, 20, 3),
        None,
        "完全落在区域右侧外不画"
    );
}
