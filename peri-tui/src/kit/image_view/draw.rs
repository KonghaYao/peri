//! 图片绘制的共享几何：居中放置 + 视口内屏幕矩形。
//!
//! 各 surface 的布局/滚动/命中语义留在调用方；这里只处理「给定区域与图片格数，
//! 往哪里画」——composer 预览、转录区/工具卡的 draw hook、@image 浮层共用。

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::kit::image_preview::InlineImage;

/// 水平居中偏移（`cols` 大于区域宽度时为 0）。
#[must_use]
pub(crate) fn centered_x(area_width: u16, cols: u16) -> u16 {
    area_width.saturating_sub(cols) / 2
}

/// 在区域内水平居中、顶部对齐的矩形；图片超出区域时返回 `None`（调用方降级）。
#[must_use]
pub(crate) fn centered_rect(area: Rect, cols: u16, rows: u16) -> Option<Rect> {
    if cols == 0 || rows == 0 || cols > area.width || rows > area.height {
        return None;
    }
    Some(Rect::new(
        area.x.saturating_add(centered_x(area.width, cols)),
        area.y,
        cols,
        rows,
    ))
}

/// 绘制已编码图片；面积必须不小于编码尺寸（不足时调用方应先裁剪）。
pub(crate) fn draw(buf: &mut Buffer, rect: Rect, image: &InlineImage) {
    image.render(rect, buf);
}

/// 一张图片在当帧可见区内的绘制矩形 + 上方需跳过的编码行数。
///
/// 命中测试与绘制共用同一份 `placement` 格数；此处只负责把「槽内视觉行」
/// 折算成屏幕矩形。部分可见时矩形被裁到可见区，`skip_rows` 告诉编码协议
/// 从第几行开始画。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VisibleRect {
    pub rect: Rect,
    pub skip_rows: u16,
}

/// 把槽内视觉行折算成屏幕矩形；完全不可见、越界（区域缩小/滚动偏移变化）
/// 或横向越界返回 `None`。部分可见时返回裁剪后的矩形与跳过行数。
#[must_use]
pub(crate) fn visible_rect(
    area: Rect,
    vis_row: usize,
    scroll_y: usize,
    x: u16,
    cols: u16,
    rows: u16,
) -> Option<VisibleRect> {
    if cols == 0 || rows == 0 {
        return None;
    }
    let top = i64::from(area.y) + vis_row as i64 - scroll_y as i64;
    let bottom = top + i64::from(rows);
    let clip_top = i64::from(area.y);
    let clip_bottom = i64::from(area.bottom());
    let start = top.max(clip_top);
    let end = bottom.min(clip_bottom);
    if start >= end {
        return None;
    }
    let x = i64::from(area.x) + i64::from(x);
    if x + i64::from(cols) > i64::from(area.right()) {
        return None;
    }
    let skip_rows = u16::try_from(start - top).ok()?;
    let visible_rows = u16::try_from(end - start).ok()?;
    Some(VisibleRect {
        rect: Rect::new(
            u16::try_from(x).ok()?,
            u16::try_from(start).ok()?,
            cols,
            visible_rows,
        ),
        skip_rows,
    })
}
