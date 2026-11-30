//! Mermaid 帧的横向滚动：底部条拖拽、Shift/横向滚轮与步长换算。
//!
//! 事件仲裁与消息区其它点击一致：注册在 scroll handler 之前，命中条/帧区域
//! 才 Consumed；普通聊天滚动与文本选择不受影响。

use std::sync::Arc;

use peri_tui_components::h_viewport::WHEEL_COLS;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui_kit::prelude::*;

use super::hits::MermaidHScrollHit;
use crate::kit::markdown::MermaidFenceKey;
use crate::kit::mermaid::OffsetPolicy;
use crate::kit::mouse_router;

/// 拖拽写入实际采用的几何：条形与抓取偏移用按下时的快照，写入参数按当前 hit 取。
///
/// 缩放会重排帧并产生新的 `layout_width`；沿用按下时的旧世代写入时，limu 的
/// `ResetOnReflow` 会把偏移归零，滑块因此卡在起点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MermaidDragGeometry {
    pub(super) viewport: usize,
    pub(super) max_offset: usize,
    pub(super) layout_width: usize,
    pub(super) offset_policy: OffsetPolicy,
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
            offset_policy: active.offset_policy,
        },
        |hit| MermaidDragGeometry {
            viewport: hit.viewport,
            max_offset: hit.max_offset,
            layout_width: hit.layout_width,
            offset_policy: hit.offset_policy,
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
    offset_policy: OffsetPolicy,
}

/// 定位入口：`set_h` 的 `content` 参数是**内容总宽**（不是最大偏移），调用点
/// 统一由 `viewport + max_offset` 换算——把最大偏移直接当内容宽会让偏移恒被
/// clamp 到 0。写入同时带 `layout_width`（重排世代）与 `offset_policy`：偏移状态
/// 据此决定重排后保留阅读列（mermaid-text）还是归零（limu）。
pub(super) fn set_position(
    key: &MermaidFenceKey,
    offset: usize,
    viewport: usize,
    max_offset: usize,
    layout_width: usize,
    offset_policy: OffsetPolicy,
) -> bool {
    crate::kit::mermaid::set_h(
        key,
        offset,
        viewport,
        viewport.saturating_add(max_offset),
        layout_width,
        offset_policy,
    )
}

/// 相对平移入口；参数口径同 [`set_position`]。
pub(super) fn scroll_step(
    key: &MermaidFenceKey,
    delta: i32,
    viewport: usize,
    max_offset: usize,
    layout_width: usize,
    offset_policy: OffsetPolicy,
) -> bool {
    crate::kit::mermaid::scroll_h(
        key,
        delta,
        viewport,
        viewport.saturating_add(max_offset),
        layout_width,
        offset_policy,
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
    hits: State<Arc<Vec<MermaidHScrollHit>>>,
    drag: State<Option<MermaidBarDrag>>,
    tick: State<u64>,
) {
    let hits_state = hits;
    let drag_state = drag;
    let tick_state = tick;
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        let Event::Mouse(mouse) = event else {
            return EventResult::Ignored;
        };
        if mouse_router::is_occluded() {
            return EventResult::Ignored;
        }
        // 终端丢失左键 release 后只剩移动事件：清掉悬空的拖拽态。
        if matches!(mouse.kind, MouseEventKind::Moved) {
            *drag_state.write_no_update() = None;
            return EventResult::Ignored;
        }
        if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
            return if drag_state.write_no_update().take().is_some() {
                EventResult::Consumed
            } else {
                EventResult::Ignored
            };
        }
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            *drag_state.write_no_update() = None;
            let current = hits_state.read();
            let Some(hit) = current
                .iter()
                .find(|hit| hit.bar_contains(mouse.column, mouse.row))
            else {
                return EventResult::Ignored;
            };
            let Some(bar) = hit.bar else {
                return EventResult::Ignored;
            };
            let Some(cell) = hit.track_cell(mouse.column) else {
                return EventResult::Ignored;
            };
            // 按在 thumb 上抓取相对位置；按在轨道上让 thumb 以指针为中心跳过去。
            let (grab, offset) = match bar.grab(cell) {
                Some(grab) => (grab, None),
                None => {
                    let grab = bar.thumb_len / 2;
                    (grab, Some(bar.offset_for(cell.saturating_sub(grab))))
                }
            };
            *drag_state.write_no_update() = Some(MermaidBarDrag {
                key: hit.key.clone(),
                x_start: hit.x_start,
                bar,
                grab,
                viewport: hit.viewport,
                max_offset: hit.max_offset,
                layout_width: hit.layout_width,
                offset_policy: hit.offset_policy,
            });
            if let Some(offset) = offset
                && set_position(
                    &hit.key,
                    offset,
                    hit.viewport,
                    hit.max_offset,
                    hit.layout_width,
                    hit.offset_policy,
                )
            {
                // [TRAP] 先读后写：同一 parking_lot 状态的 read guard 不能跨 write。
                let next = tick_state.read().wrapping_add(1);
                *tick_state.write() = next;
            }
            return EventResult::Consumed;
        }
        if matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left)) {
            let active = drag_state.read().clone();
            let Some(active) = active else {
                return EventResult::Ignored;
            };
            let cell = usize::from(
                mouse
                    .column
                    .saturating_sub(active.x_start.saturating_add(1)),
            );
            // 轨道几何与抓取偏移来自按下时的快照：指针与 thumb 的相对抓取关系不变。
            let offset = active.bar.offset_for(cell.saturating_sub(active.grab));
            // 缩放会重排帧并更换 layout_width / 上界：写入必须用**当前 hit** 的口径，
            // 否则 limu 的 `ResetOnReflow` 会把旧世代的写入归零、滑块卡在起点。
            let current = hits_state.read();
            let geometry = drag_geometry(&active, &current);
            if set_position(
                &active.key,
                offset,
                geometry.viewport,
                geometry.max_offset,
                geometry.layout_width,
                geometry.offset_policy,
            ) {
                let next = tick_state.read().wrapping_add(1);
                *tick_state.write() = next;
            }
            return EventResult::Consumed;
        }
        let Some(delta) =
            mermaid_wheel_delta(mouse.kind, mouse.modifiers.contains(KeyModifiers::SHIFT))
        else {
            return EventResult::Ignored;
        };
        let current = hits_state.read();
        let Some(hit) = current
            .iter()
            .find(|hit| hit.contains(mouse.column, mouse.row))
        else {
            return EventResult::Ignored;
        };
        if scroll_step(
            &hit.key,
            delta,
            hit.viewport,
            hit.max_offset,
            hit.layout_width,
            hit.offset_policy,
        ) {
            let next = tick_state.read().wrapping_add(1);
            *tick_state.write() = next;
        }
        EventResult::Consumed
    });
}

#[cfg(test)]
#[path = "mermaid_scroll_test.rs"]
mod tests;
