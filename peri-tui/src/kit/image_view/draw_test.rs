//! 共享绘制几何：水平居中、区域越界拒绝、视口矩形折算与可见裁切。

use ratatui::layout::Rect;

use super::draw::{VisibleRect, centered_rect, centered_x, visible_rect};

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
fn visible_rect_maps_viewport_rows_and_clips_vertical_edges() {
    let area = Rect::new(2, 4, 60, 20);
    assert_eq!(
        visible_rect(area, 6, 3, 10, 20, 3),
        Some(VisibleRect {
            rect: Rect::new(12, 7, 20, 3),
            skip_rows: 0,
        }),
        "屏幕行 = 区域顶 + 视觉行 - 滚动偏移"
    );
    assert_eq!(
        visible_rect(area, 2, 3, 0, 20, 3),
        Some(VisibleRect {
            rect: Rect::new(2, 4, 20, 2),
            skip_rows: 1,
        }),
        "上方部分可见：裁到可见区并从第 1 行开始画"
    );
    assert_eq!(
        visible_rect(area, 25, 7, 0, 20, 3),
        Some(VisibleRect {
            rect: Rect::new(2, 22, 20, 2),
            skip_rows: 0,
        }),
        "下方部分可见：高度裁到区域底"
    );
    assert_eq!(visible_rect(area, 2, 5, 0, 20, 3), None, "滚出视口上方不画");
    assert_eq!(
        visible_rect(area, 22, 0, 0, 20, 3),
        None,
        "越过区域底部不画"
    );
    assert_eq!(
        visible_rect(area, 4, 0, 50, 20, 3),
        None,
        "越过区域右侧不画"
    );
    assert_eq!(visible_rect(area, 4, 0, 0, 0, 3), None);
}
