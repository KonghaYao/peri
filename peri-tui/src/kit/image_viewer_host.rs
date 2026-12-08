//! 图片查看器接线层（阶段 3b）：唯一实例、鼠标/键盘路由、抢占与清理门。
//!
//! 核心状态机在 [`crate::kit::image_viewer`]；本模块只负责把它挂到 `app_shell`：
//! - 全局请求槽 [`VIEWER_OPEN_REQUEST`] 由消息区/输入区的完成帧命中写入，
//!   `app_shell` 的 effect 消费并打开唯一查看器；
//! - 鼠标/键盘 handler 注册在 `AppShell`（父组件先于子树注册），查看器打开期间
//!   持有全屏输入；关闭时消费随后的左键松手，禁止 click-through；
//! - 审批/OAuth/AskUser 等前景接管时先 [`ImageViewer::cancel_gesture`] 再关闭，
//!   只允许前景完成绘制后的新手势；
//! - 协议清理门：Sixel 的整片重绘路径在实机验收前保持关闭（`SIXEL_REPAINT_VERIFIED`），
//!   未验收时退化为可读文字状态；Kitty 沿用既有占位符自动清理路径。
//!
//! 渲染仍在 `post_component_draw`（AppShell 根的 hook 在所有子树之后绘制）。

use std::sync::atomic::{AtomicU64, Ordering};

use ratatui_kit::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::buffer::Buffer;
use ratatui_kit::ratatui::layout::Rect;

use crate::kit::atoms::{
    ACTIVE_PANEL, ASK_USER_PENDING, BRIDGE_RESET_COUNTER, HITL_PENDING, NOTIFICATION, OAUTH_INFO,
    POPUP_KIND, RENDER_HEARTBEAT, SETUP_PREFLIGHT, TERMINAL_CAPS, WIZARD_ACTIVE,
};
use crate::kit::image_viewer::layout::{self, ViewerAction, ViewerHit};
use crate::kit::image_viewer::render;
use crate::kit::image_viewer::request;
use crate::kit::image_viewer::state::ImageViewer;
use crate::kit::image_viewer::{RestoreTarget, ViewerCleanup, ViewerKey, ViewerSourceId};
use crate::kit::terminal_caps::{GraphicsProtocol, TerminalCaps};

/// 打开事务序号：只有递增的请求会被 effect 消费。
static OPEN_SEQ: AtomicU64 = AtomicU64::new(0);
/// 查看器代次：打开/关闭/抢占递增，消息区按压据此失效。
static VIEWER_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 消息区/输入区写入的打开请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewerOpenRequest {
    pub seq: u64,
    pub detail_owner: Option<String>,
    pub source: ViewerSourceId,
    pub restore: RestoreTarget,
}

/// 打开请求槽（最后一次写入生效）。
pub(crate) static VIEWER_OPEN_REQUEST: Atom<Option<ViewerOpenRequest>> = Atom::new(|| None);
/// 查看器是否正在绘制：背景 surface（T7 预览、消息区 hover 等）据此让路。
pub(crate) static VIEWER_VISIBLE: Atom<bool> = Atom::new(|| false);
/// 最近一帧实际绘制的根画布区域。
///
/// 查看器几何取这里而不是 `crossterm::terminal::size()`：`Buffer::area` 才是
/// 当帧能安全写入的范围。无 TTY（CI/离屏渲染）时 `use_terminal_size` 退化为
/// `(0, 0)`，真实控制台尺寸也可能大于当帧缓冲（Windows 控制台/resize 竞态）；
/// 两者都会让 `OverlayFrame` 越界。绘制钩子用 `write_no_update` 写入（派生缓存，
/// 同 `INPUT_SNAPSHOT`），下一次 update 由 effect 依赖读取并同步查看器状态。
pub(crate) static VIEWER_SURFACE_AREA: Atom<Option<Rect>> = Atom::new(|| None);
/// 每帧阅读位置快照：输入区等不持有消息区滚动状态的打开方共用。
pub(crate) static VIEWER_RESTORE_SNAPSHOT: Atom<Option<RestoreTarget>> = Atom::new(|| None);
/// 关闭后的恢复目标；消息区 effect 应用并清空。
pub(crate) static VIEWER_RESTORE_RESULT: Atom<Option<RestoreTarget>> = Atom::new(|| None);

/// Kitty 占位符自动清理：与转录内联图片同一既有路径（占位符消失即清理）。
///
/// 这里不启用任何新的整片重绘逻辑；`true` 表示沿用已投产的安全绘制路径。
pub(crate) const KITTY_PLACEHOLDER_CLEANUP_VERIFIED: bool = true;
/// Sixel 需要整片重绘才能恢复底层：真实终端验收前保持关闭，查看器退化为文字状态。
pub(crate) const SIXEL_REPAINT_VERIFIED: bool = false;

/// 当前能力位是否可以打开像素查看器（纯函数，测试锁定默认值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewerGate {
    Enabled,
    /// 清理路径未验收：不打开像素查看器，给出文字状态。
    UnverifiedCleanup,
}

/// 协议清理门（`sixel_verified` 由测试注入，生产使用 [`SIXEL_REPAINT_VERIFIED`]）。
#[must_use]
pub(crate) fn gate_for(caps: TerminalCaps, sixel_verified: bool) -> ViewerGate {
    match caps.graphics {
        GraphicsProtocol::Kitty | GraphicsProtocol::ITerm2 | GraphicsProtocol::None => {
            ViewerGate::Enabled
        }
        GraphicsProtocol::Sixel if sixel_verified => ViewerGate::Enabled,
        GraphicsProtocol::Sixel => ViewerGate::UnverifiedCleanup,
    }
}

/// 关闭/覆盖/resize 的清理计划：未验收的整片重绘被降级为无需清理，
/// 渲染层改用关闭提示文字，不得默认启用未验收路径。
#[must_use]
pub(crate) fn cleanup_gate(
    cleanup: ViewerCleanup,
    graphics: GraphicsProtocol,
    kitty_verified: bool,
    sixel_verified: bool,
) -> ViewerCleanup {
    match (cleanup, graphics) {
        (ViewerCleanup::Repaint, GraphicsProtocol::Sixel) if !sixel_verified => {
            ViewerCleanup::Nothing
        }
        (ViewerCleanup::Automatic, GraphicsProtocol::Kitty) if !kitty_verified => {
            ViewerCleanup::Nothing
        }
        _ => cleanup,
    }
}

/// 打开请求入口（事件边界）：消息区命中松手、输入区预览点击、横向溢出标签。
pub(crate) fn request_open(source: ViewerSourceId, restore: RestoreTarget) {
    request_for_surface(source, restore, None);
}

/// Opening an image overlays this detail surface. Its live scroll/focus state
/// stays mounted; a child slot must never be restored in the main timeline.
pub(crate) fn request_detail_open(source: ViewerSourceId) {
    if let Some(owner) = crate::kit::atoms::SELECTED_SUBAGENT_ID
        .state()
        .read()
        .clone()
    {
        request_for_surface(source, RestoreTarget::default(), Some(owner));
    }
}

fn request_for_surface(
    source: ViewerSourceId,
    restore: RestoreTarget,
    detail_owner: Option<String>,
) {
    let seq = OPEN_SEQ.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    VIEWER_OPEN_REQUEST.set(Some(ViewerOpenRequest {
        seq,
        detail_owner,
        source,
        restore,
    }));
}

#[must_use]
pub(crate) fn viewer_epoch() -> u64 {
    VIEWER_EPOCH.load(Ordering::SeqCst)
}

fn bump_epoch() {
    VIEWER_EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// 每帧发布阅读位置（`write_no_update`：不额外唤醒渲染）。
pub(crate) fn publish_restore_snapshot(target: Option<RestoreTarget>) {
    *VIEWER_RESTORE_SNAPSHOT.state().write_no_update() = target;
}

#[must_use]
pub(crate) fn restore_snapshot() -> Option<RestoreTarget> {
    VIEWER_RESTORE_SNAPSHOT.state().read().clone()
}

fn publish_restore_result(target: Option<RestoreTarget>) {
    if target.is_some() {
        VIEWER_RESTORE_RESULT.set(target);
    }
}

/// 发布当帧根画布；只在变化时写入（`write_no_update`：绘制期派生缓存，不自激重渲）。
fn publish_surface_area(area: Rect) {
    let state = VIEWER_SURFACE_AREA.state();
    if state.get() != Some(area) {
        *state.write_no_update() = Some(area);
    }
}

pub(crate) fn take_restore_result() {
    VIEWER_RESTORE_RESULT.set(None);
}

/// 后端身份：终端尺寸、单元格像素与图形协议任一变化都让旧帧失效。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BackendKey {
    term: Rect,
    cell_px: Option<(u16, u16)>,
    graphics: GraphicsProtocol,
}

/// 唯一查看器实例 + 路由状态。
pub(crate) struct ViewerHost {
    viewer: ImageViewer,
    session: u64,
    backend: Option<BackendKey>,
    caps: TerminalCaps,
    /// 查看器打开期间左键是否按下（关闭时据此消费随后的松手）。
    pointer_down: bool,
    /// 抢占/关闭后消费一次左键松手，禁止 click-through。
    swallow_release: bool,
    last_open_seq: u64,
    opened_from_detail: bool,
}

impl ViewerHost {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            viewer: ImageViewer::new(),
            // 以当前会话代次初始化：首次挂载不能把挂载前写入的打开请求当成
            // “跨会话旧请求”丢弃。
            session: BRIDGE_RESET_COUNTER.get(),
            backend: None,
            caps: TerminalCaps::default(),
            pointer_down: false,
            swallow_release: false,
            last_open_seq: 0,
            opened_from_detail: false,
        }
    }

    #[must_use]
    pub(crate) fn is_open(&self) -> bool {
        self.viewer.is_open()
    }

    fn notify(message: String) {
        NOTIFICATION.set(Some(crate::kit::atoms::Notification {
            message,
            until: peri_time::monotonic_now() + std::time::Duration::from_secs(4),
        }));
    }

    fn notify_key(key: &str) {
        Self::notify(crate::i18n::tr(key));
    }

    /// 会话边界：关闭并丢弃恢复目标；未打开的迟到请求也标记为已消费。
    fn sync_session(&mut self, session: u64, open_seq: u64) {
        if session == self.session {
            return;
        }
        self.session = session;
        self.last_open_seq = open_seq;
        if self.viewer.is_open() {
            let cleanup = self.viewer.on_session_reset(session);
            self.pointer_down = false;
            self.swallow_release = false;
            bump_epoch();
            VIEWER_VISIBLE.set(false);
            self.finish_cleanup(cleanup);
        }
    }

    /// 终端/字体/协议变化：重算画布并让旧帧失效；若因能力变化被迫关闭，
    /// 返回恢复目标交给调用方发布。
    fn sync_backend(
        &mut self,
        term: Rect,
        cell_px: Option<(u16, u16)>,
        caps: TerminalCaps,
    ) -> Option<RestoreTarget> {
        let key = BackendKey {
            term,
            cell_px,
            graphics: caps.graphics,
        };
        if self.backend == Some(key) {
            return None;
        }
        self.backend = Some(key);
        self.caps = caps;
        if gate_for(caps, SIXEL_REPAINT_VERIFIED) != ViewerGate::Enabled {
            let restore = self.viewer.is_open().then(|| self.close_inner()).flatten();
            if restore.is_some() {
                Self::notify_key("image-viewer-unverified-cleanup");
            }
            return restore;
        }
        let cleanup = self.viewer.on_backend(term, cell_px, caps);
        self.finish_cleanup(cleanup);
        None
    }

    fn finish_cleanup(&mut self, cleanup: ViewerCleanup) {
        let gated = cleanup_gate(
            cleanup,
            self.caps.graphics,
            KITTY_PLACEHOLDER_CLEANUP_VERIFIED,
            SIXEL_REPAINT_VERIFIED,
        );
        if let Some(text) = render::cleanup_text(gated) {
            Self::notify(text);
        }
    }

    /// 前景接管：取消手势后关闭，只接受前景完成绘制后的新手势。
    fn preempt(&mut self) -> Option<RestoreTarget> {
        if !self.viewer.is_open() {
            return None;
        }
        self.viewer.cancel_gesture();
        self.close_inner()
    }

    fn close_inner(&mut self) -> Option<RestoreTarget> {
        let close = self.viewer.close();
        if self.pointer_down {
            self.swallow_release = true;
        }
        self.pointer_down = false;
        bump_epoch();
        VIEWER_VISIBLE.set(false);
        self.finish_cleanup(close.cleanup);
        if std::mem::take(&mut self.opened_from_detail) {
            None
        } else {
            close.restore
        }
    }

    /// 消费打开请求（effect 边界）。
    fn open_request(
        &mut self,
        request: &ViewerOpenRequest,
        term: Rect,
        cell_px: Option<(u16, u16)>,
        caps: TerminalCaps,
    ) -> Option<RestoreTarget> {
        if request.seq <= self.last_open_seq {
            return None;
        }
        self.last_open_seq = request.seq;
        if gate_for(caps, SIXEL_REPAINT_VERIFIED) != ViewerGate::Enabled {
            let restore = self.viewer.is_open().then(|| self.close_inner()).flatten();
            VIEWER_VISIBLE.set(false);
            Self::notify_key("image-viewer-unverified-cleanup");
            return restore;
        }
        if self.viewer.is_open() {
            let _ = self.close_inner();
        }
        self.session = BRIDGE_RESET_COUNTER.get();
        self.caps = caps;
        let opened = self.viewer.open_for_source(
            request.source.clone(),
            self.session,
            request.restore.clone(),
            term,
            cell_px,
            caps,
        );
        match opened {
            Some(cleanup) => {
                self.opened_from_detail = request.detail_owner.is_some();
                self.session = self.viewer.session();
                self.finish_cleanup(cleanup);
                bump_epoch();
                VIEWER_VISIBLE.set(true);
                None
            }
            None => {
                VIEWER_VISIBLE.set(false);
                Self::notify_key("image-viewer-status-error");
                None
            }
        }
    }

    /// 一帧 effect：会话/后端同步、前景抢占、打开请求与后台结果取回。
    ///
    /// 抽成方法是为了让「审批/面板到达时抢占、旧请求作废、审批保持待处理」这些
    /// effect 语义可被单测直接驱动（组件 dispatch 不公开）。参数都是 effect
    /// 依赖的当帧快照，拆结构体只会把同一组值再包一层。
    #[allow(clippy::too_many_arguments)]
    fn tick(
        &mut self,
        session: u64,
        request_seq: u64,
        request: Option<&ViewerOpenRequest>,
        foreground: bool,
        term: Rect,
        cell_px: Option<(u16, u16)>,
        caps: TerminalCaps,
    ) -> TickOutcome {
        self.sync_session(session, request_seq);
        let preempted = if foreground { self.preempt() } else { None };
        if foreground
            && let Some(request) = request
            && request.seq > self.last_open_seq
        {
            self.last_open_seq = request.seq;
        }
        let backend_restore = self.sync_backend(term, cell_px, caps);
        let open_restore = if !foreground {
            request.and_then(|request| self.open_request(request, term, cell_px, caps))
        } else {
            None
        };
        let changed = self.poll();
        TickOutcome {
            restore: preempted.or(backend_restore).or(open_restore),
            changed,
        }
    }

    /// effect 边界取回后台结果；返回是否有变化（需要补帧）。
    fn poll(&mut self) -> bool {
        self.viewer.poll()
    }

    fn hit(&self, x: u16, y: u16) -> ViewerHit {
        match self.viewer.layout() {
            Some(layout) => layout::hit(&layout, x, y),
            // 退化态（< 40×12）没有外框/工具栏：整块终端按遮罩命中，
            // 点击任意位置都能关闭，不必依赖不可见的 × 按钮。
            None if inside(self.viewer.term_rect(), x, y) => ViewerHit::Mask,
            None => ViewerHit::None,
        }
    }

    /// 鼠标路由：打开期间全屏消费；关闭后消费一次被取消手势的松手。
    fn mouse(&mut self, mouse: &MouseEvent) -> ViewerPointer {
        if !self.viewer.is_open() {
            if self.swallow_release {
                if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
                    self.swallow_release = false;
                    return ViewerPointer::Consumed;
                }
                if matches!(mouse.kind, MouseEventKind::Down(_)) {
                    self.swallow_release = false;
                }
            }
            return ViewerPointer::Ignored;
        }
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.pointer_down = true;
                self.swallow_release = false;
                match self.hit(x, y) {
                    ViewerHit::Action(ViewerAction::ZoomOut) => {
                        self.viewer.zoom_out();
                    }
                    ViewerHit::Action(ViewerAction::ZoomIn) => {
                        self.viewer.zoom_in();
                    }
                    ViewerHit::Action(ViewerAction::Fit) => {
                        self.viewer.fit_to_canvas();
                    }
                    ViewerHit::Action(ViewerAction::Close) | ViewerHit::Mask => {
                        return ViewerPointer::Closed(self.close_inner());
                    }
                    ViewerHit::Canvas => {
                        if let Some(rect) = self.viewer.image_rect()
                            && x >= rect.x
                            && x < rect.right()
                            && y >= rect.y
                            && y < rect.bottom()
                        {
                            self.viewer.begin_drag((x, y));
                        }
                    }
                    ViewerHit::Percent | ViewerHit::Chrome | ViewerHit::None => {}
                }
                ViewerPointer::Consumed
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.viewer.drag_to((x, y));
                ViewerPointer::Consumed
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.pointer_down = false;
                self.viewer.end_drag();
                ViewerPointer::Consumed
            }
            MouseEventKind::ScrollUp => {
                self.viewer.wheel(true, Some((x, y)));
                ViewerPointer::Consumed
            }
            MouseEventKind::ScrollDown => {
                self.viewer.wheel(false, Some((x, y)));
                ViewerPointer::Consumed
            }
            _ => ViewerPointer::Consumed,
        }
    }

    /// 键盘路由：Esc 一次退出；`-/+ / 0` 与方向键映射核心动作；其余按键模态吞掉。
    fn key(&mut self, key: &KeyEvent) -> ViewerPointer {
        if !self.viewer.is_open() {
            return ViewerPointer::Ignored;
        }
        if key.kind != KeyEventKind::Press {
            return ViewerPointer::Consumed;
        }
        let action = match key.code {
            KeyCode::Esc => return ViewerPointer::Closed(self.close_inner()),
            KeyCode::Char('-') | KeyCode::Char('_') => Some(ViewerKey::ZoomOut),
            KeyCode::Char('+') | KeyCode::Char('=') => Some(ViewerKey::ZoomIn),
            KeyCode::Char('0') => Some(ViewerKey::Fit),
            KeyCode::Left => Some(ViewerKey::PanLeft),
            KeyCode::Right => Some(ViewerKey::PanRight),
            KeyCode::Up => Some(ViewerKey::PanUp),
            KeyCode::Down => Some(ViewerKey::PanDown),
            _ => None,
        };
        if let Some(action) = action {
            self.viewer.apply_key(action);
        }
        ViewerPointer::Consumed
    }

    #[cfg(test)]
    fn gesture(&self) -> crate::kit::image_viewer::state::ViewerGesture {
        self.viewer.gesture()
    }

    /// 绘制失败/终端过小时由接线层给出的文字状态（核心层 layout 返回 None）。
    ///
    /// 几何只对实际绘制目标成立：状态里的 `term` 与当帧缓冲不一致时（首帧尺寸
    /// 未知、resize 竞态、离屏渲染），不画可能越界的 `OverlayFrame`，先给安全
    /// 文字层；effect 下一帧会把 `term` 同步到 [`VIEWER_SURFACE_AREA`]。
    fn draw(&self, buf: &mut Buffer) {
        if !self.viewer.is_open() {
            return;
        }
        let area = buf.area;
        if self.viewer.term_rect() != area || self.viewer.layout().is_none() {
            render::draw_degenerate(buf, area, self.viewer.status());
            return;
        }
        render::draw_viewer(buf, &self.viewer);
    }

    #[cfg(test)]
    pub(crate) fn open_with_image_for_test(
        &mut self,
        source: ViewerSourceId,
        restore: RestoreTarget,
        term: Rect,
        cell_px: (u16, u16),
        caps: TerminalCaps,
        image: std::sync::Arc<image::DynamicImage>,
    ) {
        self.caps = caps;
        self.backend = Some(BackendKey {
            term,
            cell_px: Some(cell_px),
            graphics: caps.graphics,
        });
        self.viewer.open_with_image_for_test(
            crate::kit::image_viewer::state::ViewerOpen {
                source,
                source_version: 1,
                session: self.session,
                restore,
            },
            term,
            cell_px,
            caps,
            image,
        );
        bump_epoch();
    }

    #[cfg(test)]
    pub(crate) fn set_pointer_down_for_test(&mut self) {
        self.pointer_down = true;
    }

    #[cfg(test)]
    pub(crate) fn swallow_release_for_test(&self) -> bool {
        self.swallow_release
    }

    #[cfg(test)]
    pub(crate) fn bump_epoch_for_test() {
        bump_epoch();
    }
}

/// 指针处理结果。
#[derive(Debug)]
enum ViewerPointer {
    Ignored,
    Consumed,
    Closed(Option<RestoreTarget>),
}

/// 一帧 effect 的结果：待发布的恢复目标 + 是否需要补帧。
#[derive(Debug, Default)]
struct TickOutcome {
    restore: Option<RestoreTarget>,
    changed: bool,
}

impl ViewerPointer {
    fn into_parts(self) -> (EventResult, Option<RestoreTarget>) {
        match self {
            Self::Ignored => (EventResult::Ignored, None),
            Self::Consumed => (EventResult::Consumed, None),
            Self::Closed(restore) => (EventResult::Consumed, restore),
        }
    }
}

fn inside(rect: Rect, x: u16, y: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && x >= rect.x
        && x < rect.right()
        && y >= rect.y
        && y < rect.bottom()
}

/// 前景接管判定（审批/OAuth/AskUser 与向导优先）。
fn panel_takes_over(
    owner: Option<&str>,
    panel: Option<crate::app::panel_types::PanelKind>,
    selected: Option<&str>,
) -> bool {
    match owner {
        Some(owner) => {
            panel != Some(crate::app::panel_types::PanelKind::SubAgentDetail)
                || selected != Some(owner)
        }
        None => panel.is_some(),
    }
}

fn foreground_takeover() -> bool {
    let request = VIEWER_OPEN_REQUEST.state();
    let request = request.read();
    let selected = crate::kit::atoms::SELECTED_SUBAGENT_ID.state();
    let selected = selected.read();
    let panel_takeover = panel_takes_over(
        request
            .as_ref()
            .and_then(|request| request.detail_owner.as_deref()),
        ACTIVE_PANEL.get(),
        selected.as_deref(),
    );
    POPUP_KIND.state().read().is_some()
        || panel_takeover
        || HITL_PENDING.state().read().is_some()
        || ASK_USER_PENDING.state().read().is_some()
        || OAUTH_INFO.state().read().is_some()
        || *WIZARD_ACTIVE.state().read()
        || *SETUP_PREFLIGHT.state().read()
}

/// 创建唯一查看器状态。必须在 `NO_COLOR` 整帧剥离 hook **之前**调用，
/// 这样绘制 hook 的 post_component_draw 先于剥离执行；事件 handler 仍在
/// `AppShell` 的全局快捷键之后注册（Ctrl+C 先由全局处理器消费）。
pub(crate) fn use_host(hooks: &mut Hooks<'_, '_>) -> State<ViewerHost> {
    hooks.use_state(ViewerHost::new)
}

/// 挂载唯一查看器的订阅/effect/鼠标键盘路由：必须在 `AppShell` 的子树之前调用
/// （父组件 handler 先注册，打开期间才能拿到全屏鼠标输入）。
pub(crate) fn mount(hooks: &mut Hooks<'_, '_>, host: State<ViewerHost>) {
    let _heartbeat = hooks.use_atom(&RENDER_HEARTBEAT);
    let heartbeat = RENDER_HEARTBEAT.get();
    let request_handle = hooks.use_atom(&VIEWER_OPEN_REQUEST);
    let request_value = request_handle.read().clone();
    let request_seq = request_value.as_ref().map_or(0, |request| request.seq);
    let _session = hooks.use_atom(&BRIDGE_RESET_COUNTER);
    let session = BRIDGE_RESET_COUNTER.get();
    let _caps = hooks.use_atom(&TERMINAL_CAPS);
    let caps = *TERMINAL_CAPS.state().read();
    let _popup = hooks.use_atom(&POPUP_KIND);
    let _panel = hooks.use_atom(&ACTIVE_PANEL);
    let _detail = hooks.use_atom(&crate::kit::atoms::SELECTED_SUBAGENT_ID);
    let _hitl = hooks.use_atom(&HITL_PENDING);
    let _ask = hooks.use_atom(&ASK_USER_PENDING);
    let _oauth = hooks.use_atom(&OAUTH_INFO);
    let _wizard = hooks.use_atom(&WIZARD_ACTIVE);
    let _setup = hooks.use_atom(&SETUP_PREFLIGHT);
    let (fallback_w, fallback_h) = hooks.use_terminal_size();
    // 优先用当帧实际绘制的根画布（含 origin）：绘制目标才是能安全写入的范围。
    // 首帧还没有 surface 时退回 `use_terminal_size`（真实终端下两者相同；无 TTY
    // 时为 (0,0)，effect 在下一帧读到 surface 后重算几何）。
    let term = VIEWER_SURFACE_AREA
        .get()
        .filter(|area| area.width > 0 && area.height > 0)
        .unwrap_or_else(|| Rect::new(0, 0, fallback_w, fallback_h));
    // 后台完成写回结果队列时递增；进入 effect 依赖，保证请求完成即取回。
    let viewer_revision = request::revision();
    // 字体/单元格像素探测：只在渲染边界读一次 `TIOCGWINSZ`，把值放进 effect
    // 依赖。列数不变、仅字体变化的终端（Sixel 像素目标随之改变）也能触发后端
    // 重算；`sync_backend` 用它作 `BackendKey`，旧编码帧据此失效。
    let cell_px = crate::kit::image_preview::cell_pixel_size();

    let foreground = foreground_takeover();
    let request_for_effect = request_value;
    hooks.use_effect(
        move || {
            let mut guard = host.write();
            let outcome = guard.tick(
                session,
                request_seq,
                request_for_effect.as_ref(),
                foreground,
                term,
                cell_px,
                caps,
            );
            drop(guard);
            publish_restore_result(outcome.restore);
            if outcome.changed {
                RENDER_HEARTBEAT.set(RENDER_HEARTBEAT.get().wrapping_add(1));
            }
        },
        (
            term,
            cell_px,
            caps,
            session,
            request_seq,
            heartbeat,
            foreground,
            viewer_revision,
        ),
    );

    // ratatui-kit 在派发按键、滚轮和已消费的移动事件后会绘制一帧。
    // 普通 write 即使查看器关闭也会再唤醒整棵组件树，导致每次滚动绘制两遍。
    let mouse_host = host;
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        let Event::Mouse(mouse) = event else {
            return EventResult::Ignored;
        };
        let (result, restore) = mouse_host.write_no_update().mouse(&mouse).into_parts();
        publish_restore_result(restore);
        result
    });

    let key_host = host;
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        let Event::Key(key) = event else {
            return EventResult::Ignored;
        };
        let (result, restore) = key_host.write_no_update().key(&key).into_parts();
        publish_restore_result(restore);
        result
    });
}

/// 绘制 hook：挂在 `AppShell` 根，post_component_draw 在全部子树之后执行。
pub(crate) struct ViewerDrawHook {
    host: State<ViewerHost>,
}

impl ViewerDrawHook {
    pub(crate) fn new(host: State<ViewerHost>) -> Self {
        Self { host }
    }
}

impl Hook for ViewerDrawHook {
    fn post_component_draw(&mut self, drawer: &mut ComponentDrawer) {
        // 先发布当帧画布：下一帧 effect 用它同步查看器几何（无 TTY / resize 竞态
        // 下也不会拿真实终端尺寸去画更小的缓冲）。
        let area = drawer.buffer_mut().area;
        publish_surface_area(area);
        if foreground_takeover() {
            return;
        }
        let host = self.host.read();
        if !host.is_open() {
            return;
        }
        host.draw(drawer.buffer_mut());
    }
}

#[cfg(test)]
#[path = "image_viewer_host_test.rs"]
mod tests;
