//! 查看器纯几何：适应、缩放锚点、平移钳制与可见源窗口。
//!
//! 坐标系约定（避免两套口径）：
//! - `scale` = 屏幕上每个源像素占多少屏幕像素；`1.0` 即原图 100%；
//! - `origin` = 源图左上角在**画布像素坐标**中的位置（可为负，表示图被放大后
//!   左上角移出画布）；
//! - 画布像素尺寸 = 画布格数 × 单元格像素，恒为整数。
//!
//! 所有界面消费同一份 [`SourceWindow`]：编码只处理可见源区域，目标像素与
//! 目标格数由同一次计算给出，绘制与命中不再二次推导。浮点只用于交互手势
//! 的连续位置；最终编码/绘制矩形都落在整数像素/格上。

use ratatui::layout::Rect;

/// 每步滚轮/按键缩放倍率。
pub(crate) const ZOOM_STEP: f32 = 1.2;
/// 缩放上限：原图 400%。
pub(crate) const MAX_SCALE: f32 = 4.0;
/// 终端不报告单元格像素时的回退值（与 `image_preview` halfblocks 默认一致）。
pub(crate) const DEFAULT_CELL_PX: (u16, u16) = (10, 20);
/// 浮点比较容差（缩放结果只用于判断「是否真的变化」）。
const EPSILON: f32 = 0.0005;

/// 画布像素尺寸；任一维为零时返回 `None`。
#[must_use]
pub(crate) fn canvas_pixels(canvas: Rect, cell_px: (u16, u16)) -> Option<(u32, u32)> {
    let (cell_w, cell_h) = cell_px;
    if canvas.width == 0 || canvas.height == 0 || cell_w == 0 || cell_h == 0 {
        return None;
    }
    Some((
        u32::from(canvas.width) * u32::from(cell_w),
        u32::from(canvas.height) * u32::from(cell_h),
    ))
}

/// 等比适应比例：整张图放进画布所需的最小缩放。
#[must_use]
pub(crate) fn fit_scale(image: (u32, u32), canvas_px: (u32, u32)) -> Option<f32> {
    let (image_w, image_h) = image;
    let (canvas_w, canvas_h) = canvas_px;
    if image_w == 0 || image_h == 0 || canvas_w == 0 || canvas_h == 0 {
        return None;
    }
    let scale = (canvas_w as f32 / image_w as f32).min(canvas_h as f32 / image_h as f32);
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

/// 缩放范围 `[适应尺寸, 原图 400%]`。
///
/// 初始比例上限为 100%：小图的适应比例可能大于 1，此时下界取 100%，保证
/// `min ≤ 初始 ≤ max`，滚轮缩小不会把图缩到比打开时更小。
#[must_use]
pub(crate) fn scale_bounds(fit: f32) -> (f32, f32) {
    let min = if fit.is_finite() {
        fit.clamp(f32::MIN_POSITIVE, 1.0)
    } else {
        1.0
    };
    (min, MAX_SCALE.max(min))
}

/// 打开时的初始比例：适应尺寸与 100% 取小。
#[must_use]
pub(crate) fn initial_scale(fit: f32) -> f32 {
    scale_bounds(fit).0
}

#[must_use]
pub(crate) fn clamp_scale(scale: f32, bounds: (f32, f32)) -> f32 {
    if !scale.is_finite() {
        return bounds.0;
    }
    scale.clamp(bounds.0, bounds.1)
}

/// 图在画布中居中时的源图左上角。
#[must_use]
pub(crate) fn centered_origin(image: (u32, u32), canvas_px: (u32, u32), scale: f32) -> (f32, f32) {
    (
        (canvas_px.0 as f32 - image.0 as f32 * scale) / 2.0,
        (canvas_px.1 as f32 - image.1 as f32 * scale) / 2.0,
    )
}

/// 边界钳制：轴向上图小于画布时强制居中；大于画布时保证四边都能到达。
#[must_use]
pub(crate) fn clamp_origin(
    origin: (f32, f32),
    image: (u32, u32),
    canvas_px: (u32, u32),
    scale: f32,
) -> (f32, f32) {
    let (image_w, image_h) = image;
    let (canvas_w, canvas_h) = canvas_px;
    let scaled_w = image_w as f32 * scale;
    let scaled_h = image_h as f32 * scale;
    let x = if scaled_w <= canvas_w as f32 {
        (canvas_w as f32 - scaled_w) / 2.0
    } else {
        origin.0.clamp(canvas_w as f32 - scaled_w, 0.0)
    };
    let y = if scaled_h <= canvas_h as f32 {
        (canvas_h as f32 - scaled_h) / 2.0
    } else {
        origin.1.clamp(canvas_h as f32 - scaled_h, 0.0)
    };
    (x, y)
}

/// 画布像素点对应的源图像素点（浮点，允许落在图外）。
#[must_use]
pub(crate) fn source_at(origin: (f32, f32), scale: f32, point: (f32, f32)) -> (f32, f32) {
    if scale <= 0.0 || !scale.is_finite() {
        return (0.0, 0.0);
    }
    ((point.0 - origin.0) / scale, (point.1 - origin.1) / scale)
}

/// 源图像素点对应的画布像素点（几何测试用）。
#[cfg(test)]
#[must_use]
pub(crate) fn screen_at(origin: (f32, f32), scale: f32, source: (f32, f32)) -> (f32, f32) {
    (origin.0 + source.0 * scale, origin.1 + source.1 * scale)
}

/// 围绕画布内一点缩放：该点下的源图位置在缩放前后保持不动。
///
/// 触边后由 [`clamp_origin`] 钳制；未触边时锚点误差仅来自浮点，远小于 1 格。
#[must_use]
pub(crate) fn zoom_at(
    origin: (f32, f32),
    scale: f32,
    image: (u32, u32),
    canvas_px: (u32, u32),
    anchor_px: (f32, f32),
    factor: f32,
    bounds: (f32, f32),
) -> (f32, (f32, f32)) {
    let anchor_source = source_at(origin, scale, anchor_px);
    let new_scale = clamp_scale(scale * factor, bounds);
    let new_origin = (
        anchor_px.0 - anchor_source.0 * new_scale,
        anchor_px.1 - anchor_source.1 * new_scale,
    );
    (
        new_scale,
        clamp_origin(new_origin, image, canvas_px, new_scale),
    )
}

/// 平移：位移为屏幕像素，结果钳制在边界内。
#[must_use]
pub(crate) fn pan_by(
    origin: (f32, f32),
    image: (u32, u32),
    canvas_px: (u32, u32),
    scale: f32,
    delta_px: (f32, f32),
) -> (f32, f32) {
    clamp_origin(
        (origin.0 + delta_px.0, origin.1 + delta_px.1),
        image,
        canvas_px,
        scale,
    )
}

/// 画布中心（像素）。
#[must_use]
pub(crate) fn canvas_center(canvas_px: (u32, u32)) -> (f32, f32) {
    (canvas_px.0 as f32 / 2.0, canvas_px.1 as f32 / 2.0)
}

/// 指针所在单元格是否覆盖图片；覆盖时返回该单元格中心对应的画布像素锚点。
///
/// 指针落在空白画布上返回 `None`，调用方改用画布中心（规格：图外滚轮以
/// 画布中心为锚）。锚点会钳到图片像素范围内，避免在边缘单元格把图片外的
/// 空白也当作源图坐标。
#[must_use]
pub(crate) fn pointer_anchor(
    canvas: Rect,
    pointer: (u16, u16),
    origin: (f32, f32),
    scale: f32,
    image: (u32, u32),
    cell_px: (u16, u16),
) -> Option<(f32, f32)> {
    let (cell_w, cell_h) = (f32::from(cell_px.0), f32::from(cell_px.1));
    if cell_w <= 0.0 || cell_h <= 0.0 || scale <= 0.0 {
        return None;
    }
    let local_x = f32::from(pointer.0.checked_sub(canvas.x)?);
    let local_y = f32::from(pointer.1.checked_sub(canvas.y)?);
    if local_x >= f32::from(canvas.width) || local_y >= f32::from(canvas.height) {
        return None;
    }
    let left = origin.0.max(0.0);
    let top = origin.1.max(0.0);
    let right = (origin.0 + image.0 as f32 * scale).min(f32::from(canvas.width) * cell_w);
    let bottom = (origin.1 + image.1 as f32 * scale).min(f32::from(canvas.height) * cell_h);
    if !(right > left && bottom > top) {
        return None;
    }
    let cell_left = local_x * cell_w;
    let cell_top = local_y * cell_h;
    let cell_right = cell_left + cell_w;
    let cell_bottom = cell_top + cell_h;
    if cell_right <= left || cell_left >= right || cell_bottom <= top || cell_top >= bottom {
        return None;
    }
    let center = (cell_left + cell_w / 2.0, cell_top + cell_h / 2.0);
    Some((center.0.clamp(left, right), center.1.clamp(top, bottom)))
}

/// 源图可见窗口与画布像素目标矩形。
///
/// `source_*` 是原图像素中的半开区间，`dest_*` 是画布像素坐标中的半开区间；
/// 编码只处理 `source`，缩放到 `dest_w × dest_h`，因此内存与画布面积有界。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceWindow {
    pub source_x: u32,
    pub source_y: u32,
    pub source_w: u32,
    pub source_h: u32,
    pub dest_x: u32,
    pub dest_y: u32,
    pub dest_w: u32,
    pub dest_h: u32,
}

impl SourceWindow {
    /// 可见源区域覆盖整张图（未放大到超出画布；几何测试用）。
    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_full_image(self, image: (u32, u32)) -> bool {
        self.source_x == 0
            && self.source_y == 0
            && self.source_w == image.0
            && self.source_h == image.1
    }
}

/// 由当前变换计算可见源窗口；完全在画布外或参数非法时返回 `None`。
#[must_use]
pub(crate) fn source_window(
    image: (u32, u32),
    origin: (f32, f32),
    scale: f32,
    canvas_px: (u32, u32),
) -> Option<SourceWindow> {
    let (image_w, image_h) = (image.0 as f32, image.1 as f32);
    if image_w <= 0.0 || image_h <= 0.0 || scale <= 0.0 || !scale.is_finite() {
        return None;
    }
    let (canvas_w, canvas_h) = (canvas_px.0 as f32, canvas_px.1 as f32);
    if canvas_w <= 0.0 || canvas_h <= 0.0 {
        return None;
    }
    let left = origin.0.max(0.0);
    let top = origin.1.max(0.0);
    let right = (origin.0 + image_w * scale).min(canvas_w);
    let bottom = (origin.1 + image_h * scale).min(canvas_h);
    if right <= left || bottom <= top {
        return None;
    }
    // 目标矩形向外取整，保证覆盖所有被图片触碰的屏幕像素。
    let dest_x = left.floor().max(0.0) as u32;
    let dest_y = top.floor().max(0.0) as u32;
    let dest_right = right.ceil().min(canvas_w) as u32;
    let dest_bottom = bottom.ceil().min(canvas_h) as u32;
    if dest_right <= dest_x || dest_bottom <= dest_y {
        return None;
    }
    // 反算源区域并向外取整；像素级取整误差远小于 1 格。
    let source_x =
        (((dest_x as f32 - origin.0) / scale).floor() as i64).clamp(0, i64::from(image.0)) as u32;
    let source_y =
        (((dest_y as f32 - origin.1) / scale).floor() as i64).clamp(0, i64::from(image.1)) as u32;
    let source_right = (((dest_right as f32 - origin.0) / scale).ceil() as i64)
        .clamp(0, i64::from(image.0)) as u32;
    let source_bottom = (((dest_bottom as f32 - origin.1) / scale).ceil() as i64)
        .clamp(0, i64::from(image.1)) as u32;
    if source_right <= source_x || source_bottom <= source_y {
        return None;
    }
    Some(SourceWindow {
        source_x,
        source_y,
        source_w: source_right - source_x,
        source_h: source_bottom - source_y,
        dest_x,
        dest_y,
        dest_w: dest_right - dest_x,
        dest_h: dest_bottom - dest_y,
    })
}

/// 可见窗口在画布内的绘制格矩形（绝对终端坐标）。
///
/// 目标像素先向上取整为格；若取整后越过画布右/下边缘（最多 1 格），整体
/// 左/上移一格而不是裁掉图片内容。返回矩形一定是编码时的 `cols × rows`。
#[must_use]
pub(crate) fn destination_cells(
    window: &SourceWindow,
    canvas: Rect,
    cell_px: (u16, u16),
) -> Option<Rect> {
    let (cell_w, cell_h) = (u32::from(cell_px.0), u32::from(cell_px.1));
    if cell_w == 0 || cell_h == 0 || window.dest_w == 0 || window.dest_h == 0 {
        return None;
    }
    let cols = u16::try_from(window.dest_w.div_ceil(cell_w)).ok()?;
    let rows = u16::try_from(window.dest_h.div_ceil(cell_h)).ok()?;
    if cols == 0 || rows == 0 || cols > canvas.width || rows > canvas.height {
        return None;
    }
    let cell_x = u16::try_from(window.dest_x / cell_w).unwrap_or(u16::MAX);
    let cell_y = u16::try_from(window.dest_y / cell_h).unwrap_or(u16::MAX);
    let x = cell_x.min(canvas.width.saturating_sub(cols));
    let y = cell_y.min(canvas.height.saturating_sub(rows));
    Some(Rect::new(
        canvas.x.saturating_add(x),
        canvas.y.saturating_add(y),
        cols,
        rows,
    ))
}

/// 图片当前在画布内的格矩形（向外取整并裁到画布），用于指针命中/光标反馈。
#[must_use]
pub(crate) fn image_cells(
    origin: (f32, f32),
    scale: f32,
    image: (u32, u32),
    canvas: Rect,
    cell_px: (u16, u16),
) -> Option<Rect> {
    let (canvas_w, canvas_h) = canvas_pixels(canvas, cell_px)?;
    let (cell_w, cell_h) = (f32::from(cell_px.0), f32::from(cell_px.1));
    let left = origin.0.max(0.0).min(canvas_w as f32);
    let top = origin.1.max(0.0).min(canvas_h as f32);
    let right = (origin.0 + image.0 as f32 * scale)
        .max(0.0)
        .min(canvas_w as f32);
    let bottom = (origin.1 + image.1 as f32 * scale)
        .max(0.0)
        .min(canvas_h as f32);
    if right <= left || bottom <= top {
        return None;
    }
    let x0 = (left / cell_w).floor() as u32;
    let y0 = (top / cell_h).floor() as u32;
    let x1 = (right / cell_w).ceil() as u32;
    let y1 = (bottom / cell_h).ceil() as u32;
    let cols = u16::try_from(x1.saturating_sub(x0)).ok()?.min(canvas.width);
    let rows = u16::try_from(y1.saturating_sub(y0))
        .ok()?
        .min(canvas.height);
    if cols == 0 || rows == 0 {
        return None;
    }
    Some(Rect::new(
        canvas.x.saturating_add(u16::try_from(x0).ok()?),
        canvas.y.saturating_add(u16::try_from(y0).ok()?),
        cols,
        rows,
    ))
}

/// 缩放是否与目标值实质相同（避免触边后仍反复请求编码）。
#[must_use]
pub(crate) fn same_scale(a: f32, b: f32) -> bool {
    (a - b).abs() <= EPSILON
}

#[cfg(test)]
#[path = "geometry_test.rs"]
mod tests;
