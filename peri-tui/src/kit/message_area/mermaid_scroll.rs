//! Mermaid 帧的横向滚动：底部条拖拽、Shift/横向滚轮与步长换算。
//!
//! 事件仲裁与消息区其它点击一致：注册在 scroll handler 之前，命中条/帧区域
//! 才 Consumed；普通聊天滚动与文本选择不受影响。

use peri_tui_components::h_viewport::WHEEL_COLS;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui_kit::prelude::*;

use super::hits::MermaidHScrollHit;
use crate::kit::markdown::MermaidFenceKey;
use crate::kit::mouse_router;

/// 拖拽写入实际采用的几何：条形与抓取偏移用按下时的快照，写入参数按当前 hit 取。
///
/// 窗口缩放会改变 `layout_width`。沿用按下时的旧列宽会使偏移被重置，滑块卡在起点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MermaidDragGeometry {
    pub(super) viewport: usize,
    pub(super) max_offset: usize,
    pub(super) layout_width: usize,
}

/// 按当前可见 hit 解析拖拽写入参数；hit 已消失（滚出视口）时退回按下时的快照。
pub(super) fn drag_geometry(
    active: &MermaidBarDrag,
    hits: &[MermaidHScrollHit],
) -> MermaidDragGeometry {
    hits.iter().find(|hit| hit.key == active.key).map_or(
        MermaidDragGeometry {
            viewport: active.viewport,
            max_offset: active.max_offset,
            layout_width: active.layout_width,
        },
        |hit| MermaidDragGeometry {
            viewport: hit.viewport,
            max_offset: hit.max_offset,
            layout_width: hit.layout_width,
        },
    )
}

#[derive(Debug, Clone)]
pub(super) struct MermaidBarDrag {
    key: MermaidFenceKey,
    x_start: u16,
    bar: peri_tui_components::scrollbar::HorizontalBar,
    grab: usize,
    viewport: usize,
    max_offset: usize,
    layout_width: usize,
}

/// 定位入口：`set_h` 的 `content` 参数是**内容总宽**（不是最大偏移），调用点
/// 统一由 `viewport + max_offset` 换算——把最大偏移直接当内容宽会让偏移恒被
/// clamp 到 0。写入时一并传入当前排版列宽，避免重排后读取过期位置。
pub(super) fn set_position(
    key: &MermaidFenceKey,
    offset: usize,
    viewport: usize,
    max_offset: usize,
    layout_width: usize,
) -> bool {
    crate::kit::mermaid::set_h(
        key,
        offset,
        viewport,
        viewport.saturating_add(max_offset),
        layout_width,
    )
}

/// 相对平移入口；参数口径同 [`set_position`]。
pub(super) fn scroll_step(
    key: &MermaidFenceKey,
    delta: i32,
    viewport: usize,
    max_offset: usize,
    layout_width: usize,
) -> bool {
    crate::kit::mermaid::scroll_h(
        key,
        delta,
        viewport,
        viewport.saturating_add(max_offset),
        layout_width,
    )
}

/// 滚轮 → 横向步长：横向滚轮直接平移；纵向滚轮仅在 Shift 下平移。
pub(super) fn mermaid_wheel_delta(kind: MouseEventKind, shift: bool) -> Option<i32> {
    match kind {
        MouseEventKind::ScrollLeft => Some(-(WHEEL_COLS as i32)),
        MouseEventKind::ScrollRight => Some(WHEEL_COLS as i32),
        MouseEventKind::ScrollUp if shift => Some(-(WHEEL_COLS as i32)),
        MouseEventKind::ScrollDown if shift => Some(WHEEL_COLS as i32),
        _ => None,
    }
}

/// 方向键 → 横向步长；只在「查看图」入口被选中时由键盘 handler 调用。
pub(super) fn mermaid_arrow_delta(code: KeyCode) -> Option<i32> {
    match code {
        KeyCode::Left => Some(-(WHEEL_COLS as i32)),
        KeyCode::Right => Some(WHEEL_COLS as i32),
        _ => None,
    }
}

pub(super) fn register_mermaid_hscroll_events(
    hooks: &mut Hooks,
    hits: State<super::surface_interaction::RichHits>,
    drag: State<Option<MermaidBarDrag>>,
    tick: State<u64>,
) {
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        let Event::Mouse(mouse) = event else {
            return EventResult::Ignored;
        };
        if mouse_router::is_occluded() {
            return EventResult::Ignored;
        }
        match handle_mouse(&mouse, &hits.read().horizontal, &mut drag.write_no_update()) {
            Some(changed) => {
                if changed {
                    let next = tick.read().wrapping_add(1);
                    *tick.write() = next;
                }
                EventResult::Consumed
            }
            None => EventResult::Ignored,
        }
    });
}

/// Both transcript surfaces use the geometry from their own last completed frame.
pub(super) fn handle_mouse(
    mouse: &ratatui_kit::crossterm::event::MouseEvent,
    hits: &[MermaidHScrollHit],
    drag: &mut Option<MermaidBarDrag>,
) -> Option<bool> {
    match mouse.kind {
        MouseEventKind::Moved => {
            *drag = None;
            None
        }
        MouseEventKind::Up(MouseButton::Left) => drag.take().map(|_| false),
        MouseEventKind::Down(MouseButton::Left) => {
            *drag = None;
            let hit = hits
                .iter()
                .find(|hit| hit.bar_contains(mouse.column, mouse.row))?;
            let bar = hit.bar?;
            let cell = hit.track_cell(mouse.column)?;
            let (grab, offset) = match bar.grab(cell) {
                Some(grab) => (grab, None),
                None => {
                    let grab = bar.thumb_len / 2;
                    (grab, Some(bar.offset_for(cell.saturating_sub(grab))))
                }
            };
            *drag = Some(MermaidBarDrag {
                key: hit.key.clone(),
                x_start: hit.x_start,
                bar,
                grab,
                viewport: hit.viewport,
                max_offset: hit.max_offset,
                layout_width: hit.layout_width,
            });
            Some(offset.is_some_and(|offset| {
                set_position(
                    &hit.key,
                    offset,
                    hit.viewport,
                    hit.max_offset,
                    hit.layout_width,
                )
            }))
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            let active = drag.as_ref()?;
            let cell = usize::from(
                mouse
                    .column
                    .saturating_sub(active.x_start.saturating_add(1)),
            );
            let offset = active.bar.offset_for(cell.saturating_sub(active.grab));
            let geometry = drag_geometry(active, hits);
            Some(set_position(
                &active.key,
                offset,
                geometry.viewport,
                geometry.max_offset,
                geometry.layout_width,
            ))
        }
        kind => {
            let delta = mermaid_wheel_delta(kind, mouse.modifiers.contains(KeyModifiers::SHIFT))?;
            let hit = hits
                .iter()
                .find(|hit| hit.contains(mouse.column, mouse.row))?;
            Some(scroll_step(
                &hit.key,
                delta,
                hit.viewport,
                hit.max_offset,
                hit.layout_width,
            ))
        }
    }
}

#[cfg(test)]
#[path = "mermaid_scroll_test.rs"]
mod tests;
