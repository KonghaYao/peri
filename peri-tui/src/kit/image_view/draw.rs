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

/// 当帧可绘制区域：纵向可见裁剪 + 横向是否越界。
///
/// 协议切片只能纵向裁切（`SlicedImage` 的 `SignedPosition` 不支持负 x），
/// 因此横向越界时 `rect` 是可见交集，调用方不得把原图塞进这个矩形（会被
/// 协议缩放到错误宽度），而应改画可读状态标签并提供打开动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DrawRegion {
    /// 与 `area` 的可见交集（纵向已裁切；横向越界时比编码宽度窄）。
    pub rect: Rect,
    pub skip_rows: u16,
    /// 编码宽度超出可见区：`rect` 只是交集，不能安全横向裁切协议图片。
    pub horizontal_overflow: bool,
}

/// 把槽内视觉行折算成当帧可见区域；完全不可见或与 `area` 无交集返回 `None`。
///
/// 部分可见时返回裁剪后的矩形与跳过行数；横向越界时仍返回交集并标记
/// [`DrawRegion::horizontal_overflow`]，由调用方降级为状态标签。
#[must_use]
pub(crate) fn draw_region(
    area: Rect,
    vis_row: usize,
    scroll_y: usize,
    x: u16,
    cols: u16,
    rows: u16,
) -> Option<DrawRegion> {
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
    let x_abs = i64::from(area.x) + i64::from(x);
    let x_right = x_abs + i64::from(cols);
    let left = x_abs.max(i64::from(area.x));
    let right = x_right.min(i64::from(area.right()));
    if left >= right {
        return None;
    }
    let skip_rows = u16::try_from(start - top).ok()?;
    let visible_rows = u16::try_from(end - start).ok()?;
    let visible_cols = u16::try_from(right - left).ok()?;
    Some(DrawRegion {
        rect: Rect::new(
            u16::try_from(left).ok()?,
            u16::try_from(start).ok()?,
            visible_cols,
            visible_rows,
        ),
        skip_rows,
        horizontal_overflow: left > x_abs || right < x_right,
    })
}
