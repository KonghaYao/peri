//! Panel overlay——根据 `ACTIVE_PANEL` atom 渲染当前激活面板。
//!
//! 这是 kit 路径"面板栈"的渲染入口。面板参与 `SessionColumn` 的垂直布局，位于
//! 消息流和输入区之间：打开面板时覆盖消息流底部区域，但不遮挡输入区。
//! - `None`：渲染零高度容器，不占用布局空间。
//! - `Some(kind)`：渲染对应 `#[component]` 面板。
//!
//! ## 渲染语义
//!
//! 面板不再是根级居中浮层，也不清屏；它占用消息区底部的一段高度，输入区仍固定在
//! 最底部。这样面板语义更接近“消息流上的抽屉/覆盖层”，而不是 modal。
//!
//! ## Esc 关闭
//!
//! 全局 Esc 由 `event_handlers::register_root_handlers` 处理：
//! 若 `ACTIVE_PANEL` 为 Some，调用 `close_active_panel`；否则交由子组件。

use crate::kit::atoms;
use crate::kit::layout::CenterBand;
use crate::kit::panel_registry;
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::panel_mouse::AreaTracker;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::layout::Direction;
use ratatui_kit::ratatui::layout::Flex;

/// 面板覆盖层组件。
///
/// 订阅 `ACTIVE_PANEL` atom，渲染当前激活面板。无面板时返回空 View。
/// 同时挂载面板滚轮仲裁 handler（Global+High，先于 ScrollView 的层内处理），
/// 并登记面板整体区域（`PANEL_AREA`，供 `mouse_router::occludes_scroll`
/// 区分「面板内/外」滚轮）。
#[component]
pub fn PanelOverlay(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let active_panel = hooks.use_atom(&atoms::ACTIVE_PANEL);
    let active = *active_panel.read();
    let (term_w, term_h) = hooks.use_terminal_size();
    // 面板整体区域（上一帧绘制区域）——遮挡判定用，写入用 write_no_update
    // （判定读取不依赖订阅唤醒，与 PANEL_SCROLL_OWNER 同模式）
    let area_tracker = hooks.use_hook(AreaTracker::new);
    if active.is_some() {
        if let Some(rect) = area_tracker.rect {
            let bounds = if active == Some(crate::app::panel_types::PanelKind::SubAgentDetail) {
                crate::kit::layout::center_band_area(
                    rect,
                    crate::kit::message_area::grid::GridSpec::grid_for(term_w),
                )
            } else {
                rect
            };
            *atoms::PANEL_AREA.state().write_no_update() = Some(bounds);
        }
    } else {
        // 无面板/首帧未渲染 → 清除登记，防止旧矩形残留错误放行滚轮
        *atoms::PANEL_AREA.state().write_no_update() = None;
    }
    hooks.use_event_handler(EventScope::Global, EventPriority::High, |event| {
        crate::kit::panel_scroll::handle_panel_scroll(&event)
    });
    match active {
        Some(kind) => match panel_registry::render(kind) {
            Some(panel) => {
                let panel = render_panel(kind, panel, term_h);
                if kind == crate::app::panel_types::PanelKind::SubAgentDetail {
                    let grid = crate::kit::message_area::grid::GridSpec::grid_for(term_w);
                    element!(CenterBand(grid: grid) { { panel } }).into()
                } else {
                    panel
                }
            }
            None => render_empty(),
        },
        None => render_empty(),
    }
}

/// 面板绘制高度——终端高度与主题上下限的唯一权威。
///
/// `PanelOverlay` 按此高度分配区域；面板组件在首帧尚未测量到自身区域时，
/// 也按此值预测内容行数（`panels::shared::list::content_rows`），
/// 避免首帧把列表渲染成空。纯计算与边框扣除由组件的 `panel_layout` 持有。
pub(crate) fn panel_height(term_h: u16) -> u16 {
    let theme_guard = THEME_ATOM.state();
    let theme = theme_guard.read();
    let max_h = theme.component.panel.max_height;
    let min_h = theme.component.panel.min_height;
    drop(theme);
    let _ = theme_guard;

    peri_tui_components::panel_layout::panel_height(term_h, min_h, max_h)
}

/// 面板内容区行数（不含 `panel_shell!` 的上下边框）——与鼠标命中的区域口径一致。
pub(crate) fn panel_content_rows(term_h: u16) -> u16 {
    peri_tui_components::panel_layout::content_rows_for_height(panel_height(term_h))
}

/// 包裹面板——动态高度自适应终端尺寸，水平居中显示面板内容。
fn render_panel(
    kind: crate::app::panel_types::PanelKind,
    panel: AnyElement<'static>,
    term_h: u16,
) -> AnyElement<'static> {
    let _layout = panel_registry::panel_layout(kind);
    let height = panel_height(term_h);

    element!(
        View(
            flex_direction: Direction::Horizontal,
            justify_content: Flex::Center,
            width: Constraint::Fill(1),
            height: Constraint::Length(height),
        ) {
            View(width: Constraint::Fill(1), height: Constraint::Fill(1)) {
                { panel }
            }
        }
    )
    .into()
}

/// 空面板——无面板激活时返回零尺寸 Positioned，避免默认 View/Fragment 布局参与父级 flex。
fn render_empty() -> AnyElement<'static> {
    element!(Positioned(x: 0u16, y: 0u16, width: 0u16, height: 0u16, clear: false)).into()
}
