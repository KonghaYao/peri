//! 图片查看器状态机：打开/关闭/缩放/平移/手势与版本门。
//!
//! 边界：
//! - 本类型只做状态与几何决策，不读全局 atom、不注册鼠标/键盘路由（阶段 3b）；
//! - 后台请求经 [`super::request`] 合并，完成事件必须在 effect 边界用
//!   [`ImageViewer::poll`] 取回；render body 只读；
//! - 结果是否接受由 [`DecodeStamp`]/[`EncodeStamp`] 统一判定：会话、图源版本、
//!   查看器代次、变换、单元格像素或协议任一变化，旧结果（含失败回写）都被拒绝。

use std::path::Path;
use std::sync::Arc;

use fluent_bundle::FluentValue;
use image::DynamicImage;
use ratatui::layout::Rect;

use crate::i18n;
use crate::kit::image_preview::InlineImage;
use crate::kit::image_preview::protocol_available;
use crate::kit::image_safety::sanitize_for_terminal;
use crate::kit::terminal_caps::TerminalCaps;

use super::geometry::{
    DEFAULT_CELL_PX, MAX_SCALE, ZOOM_STEP, canvas_center, canvas_pixels, centered_origin,
    clamp_origin, clamp_scale, destination_cells, fit_scale, initial_scale, pan_by, pointer_anchor,
    same_scale, scale_bounds, source_at, source_window, zoom_at,
};
use super::layout::{ViewerChrome, ViewerLayout};
use super::model::{
    DecodeStamp, EncodeStamp, RestoreTarget, ViewerCleanup, ViewerClose, ViewerFollow,
    ViewerSourceId, ViewerStatus,
};
use super::request::{self, DecodeOutcome, EncodeOutcome};

/// 键盘动作：与工具栏 `− / + / 适应` 及方向键一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewerKey {
    ZoomOut,
    ZoomIn,
    Fit,
    PanLeft,
    PanRight,
    PanUp,
    PanDown,
}

/// 打开请求。`restore` 由阶段 3b 捕获，关闭时原样交还。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewerOpen {
    pub source: ViewerSourceId,
    pub source_version: u64,
    pub session: u64,
    pub restore: RestoreTarget,
}

/// 交互手势：拖拽期间保存按下位置与按下时的源图原点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ViewerGesture {
    #[default]
    Idle,
    Panning {
        press: (u16, u16),
        origin: (i32, i32),
    },
}

#[derive(Debug)]
struct Decoded {
    stamp: DecodeStamp,
    image: Arc<DynamicImage>,
    px: (u32, u32),
}

#[derive(Debug)]
struct Encoded {
    stamp: EncodeStamp,
    image: Arc<InlineImage>,
    rect: Rect,
}

/// 查看器本体。字段只通过方法迁移；外部（阶段 3b）只读状态与几何。
#[derive(Debug)]
pub(crate) struct ImageViewer {
    open: bool,
    session: u64,
    /// 打开/关闭/切图/会话重置递增；旧解码结果据此失效。
    epoch: u64,
    /// 缩放/平移/画布变化递增；旧编码帧据此失效。
    transform: u64,
    source: Option<ViewerSourceId>,
    source_version: u64,
    term: Rect,
    cell_px: (u16, u16),
    caps: TerminalCaps,
    pixel_enabled: bool,
    canvas: Option<Rect>,
    decoded: Option<Decoded>,
    encoded: Option<Encoded>,
    failed_decode: Option<DecodeStamp>,
    failed_encode: Option<EncodeStamp>,
    scale: f32,
    origin: (f32, f32),
    fit: Option<f32>,
    gesture: ViewerGesture,
    status: ViewerStatus,
    last_error: Option<&'static str>,
    restore: Option<RestoreTarget>,
}

impl Default for ImageViewer {
    fn default() -> Self {
        Self {
            open: false,
            session: 0,
            epoch: 0,
            transform: 0,
            source: None,
            source_version: 0,
            term: Rect::default(),
            cell_px: DEFAULT_CELL_PX,
            caps: TerminalCaps::default(),
            pixel_enabled: false,
            canvas: None,
            decoded: None,
            encoded: None,
            failed_decode: None,
            failed_encode: None,
            scale: 0.0,
            origin: (0.0, 0.0),
            fit: None,
            gesture: ViewerGesture::Idle,
            status: ViewerStatus::Idle,
            last_error: None,
            restore: None,
        }
    }
}

impl ImageViewer {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    #[must_use]
    pub(crate) fn status(&self) -> ViewerStatus {
        self.status
    }

    #[cfg(test)]
    pub(crate) fn gesture(&self) -> ViewerGesture {
        self.gesture
    }

    /// 图源身份（诊断/后续多图切换用；当前唯一查看器不读取）。
    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn source(&self) -> Option<&ViewerSourceId> {
        self.source.as_ref()
    }

    #[must_use]
    pub(crate) fn session(&self) -> u64 {
        self.session
    }

    /// 当前缩放百分比（相对源图像素；未打开/未解码时 `None`）。
    #[must_use]
    pub(crate) fn zoom_percent(&self) -> Option<u32> {
        (self.scale > 0.0).then(|| (self.scale * 100.0).round() as u32)
    }

    /// 当前可绘制帧；仅 [`ViewerStatus::Ready`] 时存在。
    ///
    /// `encoded` 只在通过 `current_encode_stamp` 后写入，且任何变换/后端/图源
    /// 变化都会清空它，因此这里不再逐帧重建版本戳。
    #[must_use]
    pub(crate) fn current_image(&self) -> Option<(&InlineImage, Rect)> {
        if self.status != ViewerStatus::Ready {
            return None;
        }
        let encoded = self.encoded.as_ref()?;
        Some((encoded.image.as_ref(), encoded.rect))
    }

    /// 画布格矩形（指针换算与命中由阶段 3b 使用）。
    ///
    /// 当前接线直接从 `layout().canvas` 取几何；保留此访问器供诊断/测试。
    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn canvas_rect(&self) -> Option<Rect> {
        self.canvas
    }

    /// 图片当前在画布内的格矩形；落在画布外或未解码时 `None`。
    #[must_use]
    pub(crate) fn image_rect(&self) -> Option<Rect> {
        let decoded = self.decoded.as_ref()?;
        let canvas = self.canvas?;
        super::geometry::image_cells(self.origin, self.scale, decoded.px, canvas, self.cell_px)
    }

    /// 当前能力下的图形后端清理计划（诊断/测试；接线层使用 close/on_backend 返回值）。
    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn cleanup_plan(&self) -> ViewerCleanup {
        ViewerCleanup::for_caps(&self.caps)
    }

    /// 最近一次内部失败原因（仅诊断/测试；用户文案走 [`ViewerStatus`]）。
    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn last_error(&self) -> Option<&'static str> {
        self.last_error
    }

    // ── 生命周期 ────────────────────────────────────────────────────────

    /// 打开查看器。返回旧图形层的清理计划（覆盖前一个查看器/图片时）。
    pub(crate) fn open(
        &mut self,
        open: ViewerOpen,
        term: Rect,
        cell_px: Option<(u16, u16)>,
        caps: TerminalCaps,
    ) -> ViewerCleanup {
        let cleanup = self.begin_open(open, term, cell_px, caps);
        self.request();
        cleanup
    }

    /// 打开查看器并为来源解析当前版本（文件 mtime+len / 上传 epoch）。
    ///
    /// 来源不可用（载荷已淘汰、路径无法解析）时返回 `None`，调用方应保留原
    /// 位置并显示降级动作，而不是打开一个永远等待的查看器。
    pub(crate) fn open_for_source(
        &mut self,
        source: ViewerSourceId,
        session: u64,
        restore: RestoreTarget,
        term: Rect,
        cell_px: Option<(u16, u16)>,
        caps: TerminalCaps,
    ) -> Option<ViewerCleanup> {
        let version = crate::kit::image_view::source_version(source.as_image_source())?;
        Some(self.open(
            open_request(source, version, session, restore),
            term,
            cell_px,
            caps,
        ))
    }

    fn begin_open(
        &mut self,
        open: ViewerOpen,
        term: Rect,
        cell_px: Option<(u16, u16)>,
        caps: TerminalCaps,
    ) -> ViewerCleanup {
        let cleanup = ViewerCleanup::for_caps(&self.caps);
        request::reset();
        self.open = true;
        self.session = open.session;
        self.epoch = self.epoch.wrapping_add(1);
        self.transform = self.transform.wrapping_add(1);
        self.source = Some(open.source);
        self.source_version = open.source_version;
        self.restore = Some(open.restore);
        self.term = term;
        self.caps = caps;
        self.cell_px = effective_cell_px(cell_px);
        self.pixel_enabled = protocol_available(&caps, cell_px);
        self.canvas = super::layout::frame_and_canvas(term).map(|(_, canvas)| canvas);
        self.decoded = None;
        self.encoded = None;
        self.failed_decode = None;
        self.failed_encode = None;
        self.scale = 0.0;
        self.origin = (0.0, 0.0);
        self.fit = None;
        self.gesture = ViewerGesture::Idle;
        self.last_error = None;
        self.status = if self.canvas.is_none() {
            ViewerStatus::TooSmall
        } else if !self.pixel_enabled {
            ViewerStatus::NoProtocol
        } else {
            ViewerStatus::Loading
        };
        cleanup
    }

    /// 关闭并交还恢复目标；重复关闭返回 `None` 并保持幂等。
    pub(crate) fn close(&mut self) -> ViewerClose {
        if !self.open {
            return ViewerClose {
                restore: None,
                cleanup: ViewerCleanup::Nothing,
            };
        }
        let cleanup = ViewerCleanup::for_caps(&self.caps);
        let restore = self.restore.take();
        self.open = false;
        self.epoch = self.epoch.wrapping_add(1);
        self.transform = self.transform.wrapping_add(1);
        self.source = None;
        self.source_version = 0;
        self.decoded = None;
        self.encoded = None;
        self.failed_decode = None;
        self.failed_encode = None;
        self.scale = 0.0;
        self.origin = (0.0, 0.0);
        self.fit = None;
        self.gesture = ViewerGesture::Idle;
        self.status = ViewerStatus::Idle;
        self.last_error = None;
        request::reset();
        ViewerClose { restore, cleanup }
    }

    /// 切换图源（保持打开与恢复目标）；旧解码/编码结果全部失效。
    ///
    /// 当前 UI 尚无查看器内切图入口；保留核心能力与版本门测试。
    #[allow(dead_code)]
    pub(crate) fn switch_source(
        &mut self,
        source: ViewerSourceId,
        source_version: u64,
    ) -> ViewerCleanup {
        let cleanup = ViewerCleanup::for_caps(&self.caps);
        if !self.open {
            return cleanup;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.transform = self.transform.wrapping_add(1);
        self.source = Some(source);
        self.source_version = source_version;
        self.decoded = None;
        self.encoded = None;
        self.failed_decode = None;
        self.failed_encode = None;
        self.scale = 0.0;
        self.origin = (0.0, 0.0);
        self.fit = None;
        self.gesture = ViewerGesture::Idle;
        self.last_error = None;
        self.status = if self.canvas.is_none() {
            ViewerStatus::TooSmall
        } else if !self.pixel_enabled {
            ViewerStatus::NoProtocol
        } else {
            ViewerStatus::Loading
        };
        request::reset();
        self.request();
        cleanup
    }

    /// 会话重置：关闭查看器、丢弃恢复目标，并让所有在途结果失效。
    pub(crate) fn on_session_reset(&mut self, session: u64) -> ViewerCleanup {
        self.session = session;
        if !self.open {
            return ViewerCleanup::Nothing;
        }
        let cleanup = ViewerCleanup::for_caps(&self.caps);
        self.open = false;
        self.epoch = self.epoch.wrapping_add(1);
        self.transform = self.transform.wrapping_add(1);
        self.source = None;
        self.source_version = 0;
        self.decoded = None;
        self.encoded = None;
        self.failed_decode = None;
        self.failed_encode = None;
        self.scale = 0.0;
        self.origin = (0.0, 0.0);
        self.fit = None;
        self.gesture = ViewerGesture::Idle;
        self.status = ViewerStatus::Idle;
        self.last_error = None;
        self.restore = None;
        request::reset();
        cleanup
    }

    /// 终端尺寸、单元格像素或图形协议变化：重算画布并让旧帧失效。
    ///
    /// 以旧画布中心下的源图位置为新画布中心（未触边时保持阅读位置），再按新
    /// 边界钳制。返回旧图形层的清理计划。
    pub(crate) fn on_backend(
        &mut self,
        term: Rect,
        cell_px: Option<(u16, u16)>,
        caps: TerminalCaps,
    ) -> ViewerCleanup {
        let cleanup = ViewerCleanup::for_caps(&self.caps);
        let center_source = self.center_source();
        self.term = term;
        self.caps = caps;
        self.cell_px = effective_cell_px(cell_px);
        self.pixel_enabled = protocol_available(&caps, cell_px);
        self.canvas = super::layout::frame_and_canvas(term).map(|(_, canvas)| canvas);
        self.gesture = ViewerGesture::Idle;
        if !self.open {
            return cleanup;
        }
        self.transform = self.transform.wrapping_add(1);
        self.encoded = None;
        self.failed_encode = None;
        let Some(canvas) = self.canvas else {
            self.status = ViewerStatus::TooSmall;
            return cleanup;
        };
        if !self.pixel_enabled {
            self.status = ViewerStatus::NoProtocol;
            return cleanup;
        }
        let Some(decoded) = self.decoded.as_ref() else {
            self.status = ViewerStatus::Loading;
            self.request();
            return cleanup;
        };
        let px = decoded.px;
        let Some(canvas_px) = canvas_pixels(canvas, self.cell_px) else {
            self.status = ViewerStatus::TooSmall;
            return cleanup;
        };
        let Some(fit) = fit_scale(px, canvas_px) else {
            self.status = ViewerStatus::TooSmall;
            return cleanup;
        };
        self.fit = Some(fit);
        let bounds = scale_bounds(fit);
        let scale = if self.scale > 0.0 {
            clamp_scale(self.scale, bounds)
        } else {
            initial_scale(fit)
        };
        let new_origin = match center_source {
            Some(source) => (
                canvas_center(canvas_px).0 - source.0 * scale,
                canvas_center(canvas_px).1 - source.1 * scale,
            ),
            None => centered_origin(px, canvas_px, scale),
        };
        self.scale = scale;
        self.origin = clamp_origin(new_origin, px, canvas_px, scale);
        self.status = ViewerStatus::Loading;
        self.request();
        cleanup
    }

    /// 审批/OAuth 等前景接管：取消进行中的手势（不改变缩放/位置）。
    pub(crate) fn cancel_gesture(&mut self) {
        self.gesture = ViewerGesture::Idle;
    }

    // ── 缩放与平移 ──────────────────────────────────────────────────────

    /// 滚轮缩放：`zoom_in` 为真时 ×1.2，否则 ÷1.2。
    ///
    /// `pointer` 为终端单元格坐标；落在图片外或为 `None` 时以画布中心为锚。
    pub(crate) fn wheel(&mut self, zoom_in: bool, pointer: Option<(u16, u16)>) -> bool {
        let factor = if zoom_in { ZOOM_STEP } else { 1.0 / ZOOM_STEP };
        self.zoom(factor, pointer)
    }

    /// 键盘/按钮：放大（画布中心为锚）。
    pub(crate) fn zoom_in(&mut self) -> bool {
        self.zoom(ZOOM_STEP, None)
    }

    /// 键盘/按钮：缩小（画布中心为锚）。
    pub(crate) fn zoom_out(&mut self) -> bool {
        self.zoom(1.0 / ZOOM_STEP, None)
    }

    /// 恢复适应尺寸（`0` 键/适应按钮）。
    pub(crate) fn fit_to_canvas(&mut self) -> bool {
        if !self.open {
            return false;
        }
        let (Some(decoded), Some(canvas)) = (self.decoded.as_ref(), self.canvas) else {
            return false;
        };
        let Some(canvas_px) = canvas_pixels(canvas, self.cell_px) else {
            return false;
        };
        let Some(fit) = fit_scale(decoded.px, canvas_px) else {
            return false;
        };
        let scale = initial_scale(fit);
        let origin = clamp_origin(
            centered_origin(decoded.px, canvas_px, scale),
            decoded.px,
            canvas_px,
            scale,
        );
        self.apply_transform(scale, origin)
    }

    fn zoom(&mut self, factor: f32, pointer: Option<(u16, u16)>) -> bool {
        if !self.open || !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let (Some(decoded), Some(canvas)) = (self.decoded.as_ref(), self.canvas) else {
            return false;
        };
        let Some(canvas_px) = canvas_pixels(canvas, self.cell_px) else {
            return false;
        };
        let px = decoded.px;
        let bounds = self
            .fit
            .map(scale_bounds)
            .unwrap_or((f32::MIN_POSITIVE, MAX_SCALE));
        let anchor = pointer
            .and_then(|point| {
                pointer_anchor(canvas, point, self.origin, self.scale, px, self.cell_px)
            })
            .unwrap_or_else(|| canvas_center(canvas_px));
        let (scale, origin) = zoom_at(
            self.origin,
            self.scale,
            px,
            canvas_px,
            anchor,
            factor,
            bounds,
        );
        self.apply_transform(scale, origin)
    }

    /// 方向键/按钮平移：`dx/dy` 为终端格，一次一格。
    pub(crate) fn pan_cells(&mut self, dx: i32, dy: i32) -> bool {
        if !self.open || (dx == 0 && dy == 0) {
            return false;
        }
        let (Some(decoded), Some(canvas)) = (self.decoded.as_ref(), self.canvas) else {
            return false;
        };
        let Some(canvas_px) = canvas_pixels(canvas, self.cell_px) else {
            return false;
        };
        let delta = (
            dx as f32 * f32::from(self.cell_px.0),
            dy as f32 * f32::from(self.cell_px.1),
        );
        let origin = pan_by(self.origin, decoded.px, canvas_px, self.scale, delta);
        self.apply_transform(self.scale, origin)
    }

    /// 键盘动作统一入口（`-`/`+`/`0` 与方向键），返回是否发生变化。
    pub(crate) fn apply_key(&mut self, key: ViewerKey) -> bool {
        match key {
            ViewerKey::ZoomOut => self.zoom_out(),
            ViewerKey::ZoomIn => self.zoom_in(),
            ViewerKey::Fit => self.fit_to_canvas(),
            ViewerKey::PanLeft => self.pan_cells(-1, 0),
            ViewerKey::PanRight => self.pan_cells(1, 0),
            ViewerKey::PanUp => self.pan_cells(0, -1),
            ViewerKey::PanDown => self.pan_cells(0, 1),
        }
    }

    /// 记录左键按下；拖拽期间即使指针移出画布也继续按单元格位移平移。
    pub(crate) fn begin_drag(&mut self, cell: (u16, u16)) {
        if !self.open || self.decoded.is_none() {
            return;
        }
        self.gesture = ViewerGesture::Panning {
            press: cell,
            origin: (self.origin.0.round() as i32, self.origin.1.round() as i32),
        };
    }

    /// 拖拽到新位置；边界钳制保证四角可见。
    pub(crate) fn drag_to(&mut self, cell: (u16, u16)) -> bool {
        let ViewerGesture::Panning { press, origin } = self.gesture else {
            return false;
        };
        let (Some(decoded), Some(canvas)) = (self.decoded.as_ref(), self.canvas) else {
            return false;
        };
        let Some(canvas_px) = canvas_pixels(canvas, self.cell_px) else {
            return false;
        };
        let dx = f32::from(cell.0) - f32::from(press.0);
        let dy = f32::from(cell.1) - f32::from(press.1);
        let delta = (
            dx * f32::from(self.cell_px.0),
            dy * f32::from(self.cell_px.1),
        );
        let next = clamp_origin(
            (origin.0 as f32 + delta.0, origin.1 as f32 + delta.1),
            decoded.px,
            canvas_px,
            self.scale,
        );
        self.apply_transform(self.scale, next)
    }

    /// 松手：结束手势，不再消费移动事件。
    pub(crate) fn end_drag(&mut self) -> bool {
        let active = matches!(self.gesture, ViewerGesture::Panning { .. });
        self.gesture = ViewerGesture::Idle;
        active
    }

    fn apply_transform(&mut self, scale: f32, origin: (f32, f32)) -> bool {
        let unchanged = same_scale(scale, self.scale)
            && (origin.0 - self.origin.0).abs() < 0.01
            && (origin.1 - self.origin.1).abs() < 0.01;
        if unchanged {
            return false;
        }
        self.scale = scale;
        self.origin = origin;
        self.transform = self.transform.wrapping_add(1);
        self.encoded = None;
        self.failed_encode = None;
        if self.decoded.is_some() && self.pixel_enabled {
            self.status = ViewerStatus::Loading;
        }
        self.request();
        true
    }

    fn center_source(&self) -> Option<(f32, f32)> {
        self.decoded.as_ref()?;
        let canvas = self.canvas?;
        let canvas_px = canvas_pixels(canvas, self.cell_px)?;
        Some(source_at(self.origin, self.scale, canvas_center(canvas_px)))
    }

    // ── 请求与版本门 ────────────────────────────────────────────────────

    /// 在 effect/事件边界调用：按当前状态补齐缺失的解码或编码请求。
    ///
    /// 队列自身按版本戳去重；本方法可以每帧调用而不会重复起线程。
    pub(crate) fn request(&mut self) {
        if !self.open || !self.pixel_enabled {
            return;
        }
        let Some(decode_stamp) = self.current_decode_stamp() else {
            return;
        };
        if self.failed_decode.as_ref() == Some(&decode_stamp) {
            return;
        }
        let decoded_current = self
            .decoded
            .as_ref()
            .is_some_and(|decoded| decoded.stamp == decode_stamp);
        if !decoded_current {
            self.decoded = None;
            let Some(source) = self.source.clone() else {
                return;
            };
            request::request_decode(decode_stamp, source);
            return;
        }
        let Some(encode_stamp) = self.current_encode_stamp() else {
            return;
        };
        if self.failed_encode.as_ref() == Some(&encode_stamp) {
            return;
        }
        if self
            .encoded
            .as_ref()
            .is_some_and(|encoded| encoded.stamp == encode_stamp)
        {
            return;
        }
        let (Some(decoded), Some(canvas)) = (self.decoded.as_ref(), self.canvas) else {
            return;
        };
        let Some(canvas_px) = canvas_pixels(canvas, self.cell_px) else {
            return;
        };
        let Some(window) = source_window(decoded.px, self.origin, self.scale, canvas_px) else {
            return;
        };
        let Some(rect) = destination_cells(&window, canvas, self.cell_px) else {
            return;
        };
        request::request_encode(
            encode_stamp,
            Arc::clone(&decoded.image),
            window,
            rect,
            self.caps,
        );
    }

    /// 在 effect 边界取回后台完成结果；返回是否有状态变化。
    pub(crate) fn poll(&mut self) -> bool {
        let (decodes, encodes) = request::take_outcomes();
        let mut changed = false;
        for outcome in decodes {
            changed |= self.apply_decode(outcome);
        }
        for outcome in encodes {
            changed |= self.apply_encode(outcome);
        }
        if changed {
            self.request();
        }
        changed
    }

    /// 接受/拒绝解码结果（失败回写同样走版本门）。
    pub(crate) fn apply_decode(&mut self, outcome: DecodeOutcome) -> bool {
        if self.current_decode_stamp().as_ref() != Some(&outcome.stamp) {
            return false;
        }
        match outcome.result {
            Ok(image) => {
                let px = (image.width(), image.height());
                self.decoded = Some(Decoded {
                    stamp: outcome.stamp,
                    image,
                    px,
                });
                self.failed_decode = None;
                self.last_error = None;
                self.reset_view(px);
                self.status = if self.scale > 0.0 {
                    ViewerStatus::Loading
                } else {
                    ViewerStatus::TooSmall
                };
                true
            }
            Err(reason) => {
                tracing::warn!(reason, "image viewer: decode failed");
                self.decoded = None;
                self.failed_decode = Some(outcome.stamp);
                self.last_error = Some(reason);
                self.status = ViewerStatus::Failed;
                true
            }
        }
    }

    /// 接受/拒绝编码结果；旧变换/字体/协议下的失败不会污染当前状态。
    pub(crate) fn apply_encode(&mut self, outcome: EncodeOutcome) -> bool {
        if self.current_encode_stamp().as_ref() != Some(&outcome.stamp) {
            return false;
        }
        match outcome.result {
            Ok(image) => {
                self.encoded = Some(Encoded {
                    stamp: outcome.stamp,
                    image,
                    rect: outcome.rect,
                });
                self.failed_encode = None;
                self.last_error = None;
                self.status = ViewerStatus::Ready;
                true
            }
            Err(reason) => {
                tracing::warn!(reason, "image viewer: encode failed");
                self.encoded = None;
                self.failed_encode = Some(outcome.stamp);
                self.last_error = Some(reason);
                self.status = ViewerStatus::Failed;
                true
            }
        }
    }

    fn reset_view(&mut self, px: (u32, u32)) {
        self.transform = self.transform.wrapping_add(1);
        self.encoded = None;
        self.failed_encode = None;
        let Some(canvas) = self.canvas else {
            self.scale = 0.0;
            self.origin = (0.0, 0.0);
            self.fit = None;
            return;
        };
        let Some(canvas_px) = canvas_pixels(canvas, self.cell_px) else {
            self.scale = 0.0;
            self.origin = (0.0, 0.0);
            self.fit = None;
            return;
        };
        let Some(fit) = fit_scale(px, canvas_px) else {
            self.scale = 0.0;
            self.origin = (0.0, 0.0);
            self.fit = None;
            return;
        };
        self.fit = Some(fit);
        self.scale = initial_scale(fit);
        self.origin = clamp_origin(
            centered_origin(px, canvas_px, self.scale),
            px,
            canvas_px,
            self.scale,
        );
    }

    fn current_decode_stamp(&self) -> Option<DecodeStamp> {
        if !self.open {
            return None;
        }
        Some(DecodeStamp {
            session: self.session,
            epoch: self.epoch,
            source: self.source.clone()?,
            version: self.source_version,
        })
    }

    fn current_encode_stamp(&self) -> Option<EncodeStamp> {
        let decode = self.current_decode_stamp()?;
        let canvas = self.canvas?;
        let canvas_px = canvas_pixels(canvas, self.cell_px)?;
        Some(EncodeStamp {
            decode,
            transform: self.transform,
            cell_px: self.cell_px,
            protocol: self.caps.graphics,
            canvas_px,
        })
    }

    // ── 展示辅助 ────────────────────────────────────────────────────────

    /// 当前外观文案（标题、工具栏与缩放比例）。
    #[must_use]
    pub(crate) fn chrome(&self) -> ViewerChrome {
        let name = self
            .display_name()
            .map(|name| sanitize_for_terminal(&name).into_owned())
            .unwrap_or_default();
        let title = i18n::tr_args(
            "image-viewer-title",
            &[("name".to_string(), FluentValue::from(name))],
        );
        let percent = self
            .zoom_percent()
            .map(|percent| {
                i18n::tr_args(
                    "image-viewer-zoom-percent",
                    &[("percent".to_string(), FluentValue::from(u64::from(percent)))],
                )
            })
            .unwrap_or_else(|| "—".to_string());
        ViewerChrome {
            title,
            zoom_out: i18n::tr("image-viewer-action-zoom-out"),
            percent,
            zoom_in: i18n::tr("image-viewer-action-zoom-in"),
            fit: i18n::tr("image-viewer-action-fit"),
            close: i18n::tr("image-viewer-action-close"),
        }
    }

    /// 当前终端矩形（打开/重排时由阶段 3b 提供）。
    #[must_use]
    pub(crate) fn term_rect(&self) -> Rect {
        self.term
    }

    /// 当前终端矩形下的布局；终端过小时 `None`。
    #[must_use]
    pub(crate) fn layout(&self) -> Option<ViewerLayout> {
        super::layout::layout(self.term, &self.chrome())
    }

    fn display_name(&self) -> Option<String> {
        match self.source.as_ref()? {
            ViewerSourceId::File(raw) => Some(
                Path::new(raw)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| raw.clone()),
            ),
            ViewerSourceId::Uploaded(_) => Some(i18n::tr("image-viewer-upload-name")),
        }
    }

    #[cfg(test)]
    pub(crate) fn scale(&self) -> f32 {
        self.scale
    }

    #[cfg(test)]
    pub(crate) fn origin(&self) -> (f32, f32) {
        self.origin
    }

    #[cfg(test)]
    pub(crate) fn fit(&self) -> Option<f32> {
        self.fit
    }

    #[cfg(test)]
    pub(crate) fn open_with_image_for_test(
        &mut self,
        open: ViewerOpen,
        term: Rect,
        cell_px: (u16, u16),
        caps: TerminalCaps,
        image: Arc<DynamicImage>,
    ) {
        self.begin_open(open, term, Some(cell_px), caps);
        let stamp = self.current_decode_stamp().expect("测试打开后应有解码戳");
        assert!(self.apply_decode(DecodeOutcome {
            stamp,
            result: Ok(image),
        }));
    }

    #[cfg(test)]
    pub(crate) fn install_encoded_for_test(&mut self, image: Arc<InlineImage>, rect: Rect) {
        let stamp = self
            .current_encode_stamp()
            .expect("测试注入编码帧需要当前戳");
        self.encoded = Some(Encoded { stamp, image, rect });
        self.status = ViewerStatus::Ready;
    }

    #[cfg(test)]
    pub(crate) fn force_scale_for_test(&mut self, scale: f32, origin: (f32, f32)) {
        self.scale = scale;
        self.origin = origin;
        self.transform = self.transform.wrapping_add(1);
        self.encoded = None;
    }
}

fn effective_cell_px(cell_px: Option<(u16, u16)>) -> (u16, u16) {
    match cell_px {
        Some((w, h)) if w > 0 && h > 0 => (w, h),
        _ => DEFAULT_CELL_PX,
    }
}

/// 打开请求的便捷构造。
#[must_use]
pub(crate) fn open_request(
    source: ViewerSourceId,
    source_version: u64,
    session: u64,
    restore: RestoreTarget,
) -> ViewerOpen {
    ViewerOpen {
        source,
        source_version,
        session,
        restore,
    }
}

/// 默认恢复目标：跟随底部、输入区焦点。
#[must_use]
pub(crate) fn restore_input() -> RestoreTarget {
    RestoreTarget {
        follow: ViewerFollow::FollowBottom,
        anchor: None,
        focused_entry: None,
        input_focus: true,
    }
}

#[cfg(test)]
#[path = "state_test.rs"]
mod tests;
