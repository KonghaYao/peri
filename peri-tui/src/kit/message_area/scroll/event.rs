use std::sync::Arc;
use std::time::Duration;

use crate::kit::focus_router;
use crate::kit::message_area::props::ScrollbarFields;
use crate::kit::message_area::selection::AnchorResolution;
use crate::kit::message_area::selection::SlotIndex;
use crate::kit::message_area::viewport_policy;
use crate::kit::mouse_router;
use crate::kit::text_selection::TextSelection;
use peri_tui_components::scrollbar::{VerticalBar, VerticalPress};
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Rect;

use super::DragAction;
use super::DragThrottle;
use super::GesturePending;
use super::SCROLL_LINES;
use super::ScrollPos;
use super::ScrollbarDragState;

// ── 鼠标事件处理 ─────────────────────────────────────────────────────────

/// [REQ-C01-1] 滚动事件路径的决策层（纯函数，可测）：判定 + 派发。
///
/// 判据是「视口贴到向前边界」。滚轮事件在派发前已逐事件落地（`apply_scroll`），
/// 因此当帧的 `follow_bottom` + `offset` 就是本次滚动后的事实，无需再预判延迟落地。
///
/// 判定通过后交给 `request_older_page_if_due`：读—判—写同锁认领负责并发合并、
/// 退避窗口与「未协商 / 无下一页」的 no-op（REQ-C01-2），因此高频调用不发重复请求。
pub(super) fn request_older_page_at_scroll_facts(
    follow_bottom: bool,
    offset: usize,
    content_length: usize,
    viewport_length: usize,
    moving_earlier: bool,
) -> bool {
    use crate::kit::history_paging::viewport_at_forward_boundary;
    if !viewport_at_forward_boundary(follow_bottom, offset, content_length, viewport_length) {
        return false;
    }
    if moving_earlier && crate::kit::history_page_consumer::window_path_enabled() {
        crate::kit::history_page_consumer::request_window_older_page_on_scroll()
    } else {
        crate::kit::history_paging::request_older_page_if_due(true)
    }
}

/// [REQ-C01-1] 滚动落定后的历史翻页触发口（滚动事件路径）——从 `State` 读事实，
/// 判定与派发全在 [`request_older_page_at_scroll_facts`]。
///
/// 为什么不能只靠渲染 effect：`message_area/mod.rs` 的 `use_effect` 依赖是
/// (items_len, vm_generation, is_loading, total_visual_rows, vis_height, loading_epoch,
/// bridge_reset_counter) —— 都不随滚动变化，`use_effect` 在 deps 相等时不执行。
/// 空闲会话（无 turn、无内容变化）里滚到已载入窗口顶端因此没有任何触发源，
/// 翻页失败后的重试同理。这里用**滚动事件落地后的事实**触发。
fn request_older_page_after_scroll(
    scroll_state: &State<ScrollPos>,
    scrollbar_fields: &State<ScrollbarFields>,
    follow_bottom: &State<bool>,
    moving_earlier: bool,
) -> bool {
    // 读—算—派发都在状态读锁之外（快照为每帧 render body 写入的滚动事实）。
    let fields = *scrollbar_fields.read();
    request_older_page_at_scroll_facts(
        *follow_bottom.read(),
        scroll_state.read().offset(),
        fields.follow_length,
        fields.viewport_length,
        moving_earlier,
    )
}

/// 接近最底部时请求 after 页；与 before 共用单在途/单待合并约束。
pub(super) fn request_newer_page_at_scroll_facts(
    follow_bottom: bool,
    offset: usize,
    content_length: usize,
    viewport_length: usize,
) -> bool {
    use crate::kit::history_paging::viewport_at_backward_boundary;
    if !viewport_at_backward_boundary(follow_bottom, offset, content_length, viewport_length) {
        return false;
    }
    if crate::kit::history_v2::consumer::v2_path_active() {
        crate::kit::history_v2::consumer::request_newer_page_if_due()
    } else {
        crate::kit::history_page_consumer::request_window_newer_page_if_due()
    }
}

fn request_newer_page_after_scroll(
    scroll_state: &State<ScrollPos>,
    scrollbar_fields: &State<ScrollbarFields>,
    follow_bottom: &State<bool>,
) -> bool {
    let fields = *scrollbar_fields.read();
    request_newer_page_at_scroll_facts(
        *follow_bottom.read(),
        scroll_state.read().offset(),
        fields.follow_length,
        fields.viewport_length,
    )
}

fn request_pages_after_scroll(
    scroll_state: &State<ScrollPos>,
    scrollbar_fields: &State<ScrollbarFields>,
    follow_bottom: &State<bool>,
    direction: Option<crate::kit::history_window::GapSeekDirection>,
    moving_earlier: bool,
) -> bool {
    let newer = request_newer_page_after_scroll(scroll_state, scrollbar_fields, follow_bottom);
    if newer {
        return true;
    }
    let older = request_older_page_after_scroll(
        scroll_state,
        scrollbar_fields,
        follow_bottom,
        moving_earlier,
    );
    // gap 回读需要方向：向上滚填缺口上端，向下滚填缺口下端。
    let gap = request_gap_page_after_scroll(direction);
    if older || gap || !moving_earlier {
        return older || gap;
    }
    let fields = *scrollbar_fields.read();
    prefetch_older_page_on_approach(
        *follow_bottom.read(),
        scroll_state.read().offset(),
        fields.follow_length,
        fields.viewport_length,
    )
}

/// Only upward user input may read one viewport ahead. At the edge, normal
/// demand paging wins, even when speculative reads have exhausted their budget.
/// View publication and idle frames never enter this path.
pub(super) fn prefetch_older_page_on_approach(
    follow_bottom: bool,
    offset: usize,
    content_length: usize,
    viewport_length: usize,
) -> bool {
    !follow_bottom
        && viewport_length > 0
        && content_length > viewport_length
        && offset > crate::kit::history_paging::FETCH_MARGIN_LINES
        && offset <= viewport_length
        && crate::kit::history_page_consumer::prefetch_window_older_page_if_due()
}

/// 视口没有可映射锚点（gap/淘汰后的占位）时，按桥接发布的 gap 目标重读。
pub(super) fn request_gap_page_after_scroll(
    direction: Option<crate::kit::history_window::GapSeekDirection>,
) -> bool {
    if crate::kit::history_v2::consumer::v2_path_active() {
        // V2 的缺口由 reducer 的 coverage 判定，不依赖 V1 窗口视口锚点。
        // 同一滚动事件可能刚排队 page；在途时再 seek 会取消它并跳到缺口。
        // 方向未知（滚动条跳转等）同样不主动 seek：V2 没有视口↔gap 映射，
        // 只按已知滚动方向做最小回读。
        if direction.is_none() {
            return false;
        }
        let busy = crate::kit::atoms::HISTORY_V2_STATE
            .state()
            .read()
            .window
            .as_ref()
            .is_some_and(|window| window.paging.in_flight.is_some());
        if busy {
            return false;
        }
        return crate::kit::history_v2::consumer::request_gap_if_due();
    }
    if !crate::kit::history_page_consumer::window_path_enabled() {
        return false;
    }
    let anchored = crate::kit::atoms::WINDOW_VIEWPORT
        .state()
        .read()
        .as_ref()
        .is_some_and(|viewport| viewport.anchor.is_some());
    if anchored {
        return false;
    }
    crate::kit::history_page_consumer::request_window_gap_if_due(direction)
}

/// 统一取消入口：结束任何未完成/已升级的左键手势，不触发复制或折叠。
///
/// [Why 统一] 遮挡、窗口失焦、新的 Left Down 都会让旧的 Up 永远不达；
/// 若只清其中一部分状态，下一次普通单击会沿用旧起点并误复制（F4）。
fn cancel_left_gesture(
    text_sel: &State<TextSelection>,
    gesture: &State<Option<GesturePending>>,
    scrollbar_drag: &State<ScrollbarDragState>,
) {
    let stale = {
        let sel = text_sel.read();
        sel.dragging || sel.start.is_some() || sel.end.is_some() || sel.selected_text.is_some()
    };
    if stale {
        text_sel.write().clear();
    }
    *gesture.write_no_update() = None;
    let scrollbar_active = scrollbar_drag.read().active;
    if scrollbar_active {
        scrollbar_drag.write_no_update().active = false;
    }
}

/// 滚动条是否拥有该指针事件：拖拽激活后即使指针移出滚动条列也继续由滚动条
/// 处理（否则 Drag 会 fallthrough 到文本选区触发误复制）。
pub(super) fn scrollbar_owns_pointer(
    drag_active: bool,
    on_scrollbar_column: bool,
    selection_captured: bool,
) -> bool {
    drag_active || (on_scrollbar_column && !selection_captured)
}

/// 从 `use_event_handler` 闭包提取的鼠标/键盘处理逻辑。
/// 包含：鼠标滚轮（逐事件落地）、文本拖拽选中（Down/Drag/Up）、键盘滚动、
/// PERI_DISABLE_DRAG_SELECT 分支、parking_lot 死锁规避。
#[allow(clippy::too_many_arguments)]
pub(in crate::kit::message_area) fn handle_event(
    event: &Event,
    area_rect: Option<Rect>,
    // [§3.1] 滚动条矩形 = 收窄前的整幅区域（`ScrollbarHook` 捕获）——滚动条锚在
    // 窗口最右列，在居中带之外；其余坐标（选区/文本列）仍以带内区域为准。
    scrollbar_rect: Option<Rect>,
    vis_width: u16,
    scroll_state: &State<ScrollPos>,
    text_sel: &State<TextSelection>,
    gesture: &State<Option<GesturePending>>,
    drag_throttle: &State<DragThrottle>,
    slot_index: &Arc<SlotIndex>,
    scrollbar_fields: &State<ScrollbarFields>,
    scrollbar_drag: &State<ScrollbarDragState>,
    follow_bottom: &State<bool>,
    // [D3 §9] 语义复制所需的快照 VM 列表与网格——事件时点由 mod.rs 闭包
    // 传入（im::Vector clone O(1)）；None 时复制保持既有行为（无剥离）。
    view_models: Option<&im::Vector<crate::kit::tui_render_unit::TuiRenderUnit>>,
    grid: Option<crate::kit::message_area::grid::GridSpec>,
) -> EventResult {
    if let Event::Key(key) = &event {
        let _ = focus_router::message_accepts_key(key);
    }

    // 窗口失焦会丢失后续 Up（例如切换到其他终端窗口后松开）——与遮挡走同一
    // 取消入口，明确结束手势且不复制/不折叠。返回 Ignored：其他 handler
    // （输入区光标等）仍需要处理焦点事件。
    if matches!(event, Event::FocusLost) {
        cancel_left_gesture(text_sel, gesture, scrollbar_drag);
        return EventResult::Ignored;
    }

    if let Event::Mouse(mouse) = &event {
        // 新的左键按下无条件终结上一轮手势：上一轮 Up 可能因窗口焦点转换等
        // 原因丢失，旧 starting/dragging 不能泄漏到本次单击（F4）。
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            cancel_left_gesture(text_sel, gesture, scrollbar_drag);
        }
        // 弹窗或面板激活时不处理鼠标——放行给前景 handler（如模型快速切换弹窗覆盖
        // 消息区时，点击行必须由弹窗消费，否则这里会先 Consumed 吃掉事件）。
        // [Why] 但拖拽残留状态必须在此清理：遮挡时下方 Up 分支（scrollbar_drag /
        // gesture / text_sel 复位）永远不会执行，拖拽中途弹窗打开会
        // 残留 dragging 状态，弹窗关闭后下一次点击被误判为拖拽（误复制/点击错乱）。
        if mouse_router::is_occluded() {
            cancel_left_gesture(text_sel, gesture, scrollbar_drag);
            // [弹窗滚轮放行] 居中弹窗（HITL 授权等）只覆盖屏幕中部，弹窗外消息区
            // 仍可见——滚轮事件在弹窗矩形外放行给消息区滚动（审批弹窗打开时
            // 用户仍可滚动 chat 查看上下文）；点击类事件保持遮挡（避免误触发
            // 文本选区起点/按钮）。
            if matches!(
                mouse.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            ) && !mouse_router::occludes_scroll(mouse.column, mouse.row)
            {
                // 放行：落入下方区域判定与滚动处理
            } else {
                return EventResult::Ignored;
            }
        }
        // 光标移动无操作——提前返回，不触发任何 state 写入或渲染
        if matches!(mouse.kind, MouseEventKind::Moved) {
            return EventResult::Ignored;
        }
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) && mouse_router::over_board(mouse.column, mouse.row)
        {
            return EventResult::Ignored;
        }
        if let Some(area) = area_rect {
            let in_area =
                crate::kit::message_area::props::mouse_in_area(mouse.row, mouse.column, area);
            // 滚动条几何/命中用收窄前的整幅矩形（缺省回退带内区域，保持旧行为）。
            let sb_area = scrollbar_rect.unwrap_or(area);
            let selection_captured = super::selection_captures_pointer(
                gesture.read().clone(),
                text_sel.read().dragging,
                mouse.kind,
            );

            // ── 滚动条点击/拖拽（优先于文本选区）──
            // [Why] 滚动条列（窗口最右 1 列）以前 fallthrough 到文本选区，
            // 导致点击轨道触发空复制、▲▼ 无反应、拖拽 thumb 无反应。
            // 拖拽中（drag_active）即使鼠标移出滚动条列也继续滚动条逻辑——
            // 否则会 fallthrough 到文本选区，触发误复制。
            // [§3.1] 滚动条列在居中带之外，命中判定不要求 `in_area`。
            let on_scrollbar_col =
                crate::kit::message_area::props::mouse_in_area(mouse.row, mouse.column, sb_area)
                    && super::is_scrollbar_column(mouse.column, sb_area);
            let drag_active = scrollbar_drag.read().active;
            if scrollbar_owns_pointer(drag_active, on_scrollbar_col, selection_captured) {
                let fields = *scrollbar_fields.read();
                let max_scroll =
                    viewport_policy::max_scroll(fields.content_length, fields.viewport_length);
                let follow_max_scroll =
                    viewport_policy::max_scroll(fields.follow_length, fields.viewport_length);
                if let Some(bar) = VerticalBar::new(
                    sb_area.height,
                    fields.viewport_length,
                    fields.content_length,
                    fields.offset,
                ) {
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) if on_scrollbar_col => {
                            // 端点、拖块与空轨的命中语义由几何层统一给出（与绘制同源）。
                            let grab = match bar.press(sb_area, mouse.row) {
                                VerticalPress::Top => {
                                    scroll_state.write_no_update().set_offset(0);
                                    super::update_follow_on_scroll(
                                        follow_bottom,
                                        follow_max_scroll,
                                        max_scroll,
                                        0,
                                    );
                                    request_pages_after_scroll(
                                        scroll_state,
                                        scrollbar_fields,
                                        follow_bottom,
                                        None,
                                        false,
                                    );
                                    return EventResult::Consumed;
                                }
                                VerticalPress::Bottom => {
                                    scroll_state.write_no_update().set_offset(max_scroll);
                                    super::update_follow_on_scroll(
                                        follow_bottom,
                                        follow_max_scroll,
                                        max_scroll,
                                        max_scroll,
                                    );
                                    return EventResult::Consumed;
                                }
                                VerticalPress::Thumb { grab } => grab,
                                VerticalPress::Track { offset } => {
                                    scroll_state.write_no_update().set_offset(offset);
                                    super::update_follow_on_scroll(
                                        follow_bottom,
                                        follow_max_scroll,
                                        max_scroll,
                                        offset,
                                    );
                                    // 轨道点击可能落在已载入窗口顶端（REQ-C01-1）。
                                    request_pages_after_scroll(
                                        scroll_state,
                                        scrollbar_fields,
                                        follow_bottom,
                                        None,
                                        false,
                                    );
                                    // 轨道点击后继续拖拽时，thumb 中心跟随鼠标。
                                    (bar.thumb_len / 2) as u16
                                }
                            };
                            // 记录拖拽状态——render 不依赖 active，用 write_no_update
                            {
                                let mut s = scrollbar_drag.write_no_update();
                                s.active = true;
                                s.thumb_offset = grab;
                                s.throttle.reset();
                            }
                            // 清除手势按下记录，防止 fallthrough 冲突
                            *gesture.write_no_update() = None;
                            return EventResult::Consumed;
                        }
                        MouseEventKind::Drag(MouseButton::Left) if drag_active => {
                            // 节流间隔由宿主配置，时间由宿主时钟提供。
                            let now = peri_time::monotonic_now();
                            if !scrollbar_drag
                                .write_no_update()
                                .throttle
                                .allow(now, Duration::from_millis(super::scroll_frame_ms()))
                            {
                                return EventResult::Consumed;
                            }
                            // 保持 grab：new_thumb_start_row = mouse.row - grab
                            let grab = scrollbar_drag.read().thumb_offset;
                            let target = bar.drag_offset(sb_area, mouse.row, grab);
                            scroll_state.write_no_update().set_offset(target);
                            super::update_follow_on_scroll(
                                follow_bottom,
                                follow_max_scroll,
                                max_scroll,
                                target,
                            );
                            // 拖到顶端同样是「滚动贴边」（REQ-C01-1）。
                            request_pages_after_scroll(
                                scroll_state,
                                scrollbar_fields,
                                follow_bottom,
                                None,
                                false,
                            );
                            return EventResult::Consumed;
                        }
                        MouseEventKind::Up(MouseButton::Left) => {
                            if drag_active {
                                scrollbar_drag.write_no_update().active = false;
                            }
                            // [hygiene] 消息区内按下后拖到滚动条列释放的手势不会
                            // 经过下方 Up 分支——这里收尾复位，避免 Pending 残留。
                            *gesture.write_no_update() = None;
                            return EventResult::Consumed;
                        }
                        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                            // 滚轮在滚动条列也响应——fallthrough 到下面的滚动处理
                        }
                        _ => {
                            // [hygiene] 滚动条列上的其他左键事件（非 active 拖拽的
                            // Drag 等）——复位手势，避免 Pending 残留被下一次 Up 消费。
                            *gesture.write_no_update() = None;
                            return EventResult::Consumed;
                        }
                    }
                } else if on_scrollbar_col
                    && matches!(
                        mouse.kind,
                        MouseEventKind::Down(MouseButton::Left)
                            | MouseEventKind::Drag(MouseButton::Left)
                            | MouseEventKind::Up(MouseButton::Left)
                    )
                {
                    // 无溢出（geo=None，ScrollbarHook 也不渲染），但鼠标在滚动条列——
                    // 消费事件避免 fallthrough 到文本选区（否则点击最右列会清空选区）
                    return EventResult::Consumed;
                }
            }

            // [DEBUG] PERI_DISABLE_DRAG_SELECT=1 完全跳过 Drag 选中——验证是否是
            // Drag 处理逻辑引起卡死。
            let drag_select_disabled = std::env::var("PERI_DISABLE_DRAG_SELECT")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);

            // ── 文本选中处理（消息区内 Down/Drag/Up）──
            // [F2] Down 的接收范围是收窄前的外框（居中带左右留白也可起拖）；
            // 后续 Drag/Up 由 Pending/Armed 捕获，或在文本带内接收。
            let outer_area = scrollbar_rect.unwrap_or(area);
            let in_outer_area =
                crate::kit::message_area::props::mouse_in_area(mouse.row, mouse.column, outer_area);
            let accepts_text_pointer = super::text_selection_accepts_pointer(
                in_area,
                in_outer_area,
                selection_captured,
                mouse.kind,
            );
            if accepts_text_pointer && !drag_select_disabled {
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        // 记录手势意图（Pending）：冻结屏幕坐标 + 一次性换算的
                        // 内容坐标 + entry header 命中测试。不改任何可视状态——
                        // 真实拖动（越过单击判定）才升级为拖拽。
                        // [TRAP] gesture 只在事件处理器内读写，render 不依赖
                        // 它——用 write_no_update 避免 wake 噪音（render 不需要
                        // 因为这个状态变化而重渲染，后续 Drag 升级才是真正的
                        // 渲染触发点）。
                        let scroll_y = scroll_state.read().offset();
                        // [usize 视觉行] 滚动偏移 usize 化后，视觉行直接相加——
                        // 超长内容（>65535 视觉行）下选中中间行不再被 u16 clamp 截断错位。
                        // [F2] 留白起拖时列坐标钳到正文边缘（左 0 / 右 width）。
                        let (visual_row, visual_col) =
                            super::selection_position(area, (mouse.column, mouse.row), scroll_y);
                        let pending = super::freeze_down_index(
                            (mouse.column, mouse.row),
                            (visual_row, visual_col),
                            slot_index,
                            // 留白没有文本：不冻结 entry 命中，避免留白单击
                            // 误触发 header 折叠。
                            in_area,
                        );
                        *gesture.write_no_update() = Some(pending);
                        return EventResult::Consumed;
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        // [升级判定先于节流] 决策提取为纯函数 drag_step——
                        // 升级瞬间不受节流：否则 <50ms 的快速拖拽首个 Drag 被
                        // 节流吞掉，升级永不发生，Up 误判单击（误折叠 + 复制
                        // 丢失）。容差内（手抖）手势保持 Pending，节流照常。
                        // [TRAP] 先 copy 出 gesture 值 drop guard 再 write——
                        // parking_lot 同 thread read+write 冲突会 panic。
                        let pending = gesture.read().clone();
                        let now = peri_time::monotonic_now();
                        let interval = Duration::from_millis(super::scroll_frame_ms());
                        let within_throttle_window =
                            !drag_throttle.read().would_allow(now, interval);
                        match super::drag_step(
                            pending,
                            (mouse.column, mouse.row),
                            within_throttle_window,
                        ) {
                            DragAction::Upgrade(p) => {
                                // ── 升级为拖拽（Armed）──
                                let scroll_y = scroll_state.read().offset();
                                // [usize 视觉行] 同 Down 分支：不做 u16 clamp，
                                // 超长内容选区不错位。
                                let (visual_row, visual_col) = super::selection_position(
                                    area,
                                    (mouse.column, mouse.row),
                                    scroll_y,
                                );
                                // 单次 write guard，drop 时只 wake 一次（不是两次）
                                // start_drag + update_drag 合并到同一 guard 内
                                {
                                    let mut sel_guard = text_sel.write();
                                    // start 恒为 Down 冻结的 visual——升级判定
                                    // 前移后 start_drag 只在升级瞬间调用一次
                                    // （不受节流）。
                                    // [F5] 同时记录起点单元的稳定身份：历史页
                                    // 前插后按身份重解析，不把旧行号解释成新内容。
                                    sel_guard.start_drag_anchored(
                                        p.visual.0,
                                        p.visual.1,
                                        crate::kit::message_area::selection::capture_selection_anchor(slot_index, p.visual),
                                    );
                                    sel_guard.update_drag(visual_row, visual_col);
                                }
                                // [Armed 表达] 升级后 gesture 复位（None）：
                                // 拖拽状态归 TextSelection 所有（dragging=true
                                // 即 Armed 指示），Up 结算只看 dragging。
                                *gesture.write_no_update() = None;
                                return EventResult::Consumed;
                            }
                            DragAction::Throttled => return EventResult::Consumed,
                            DragAction::UpdateOnly => {
                                // 节流通过（未升级）——刷新节流时间戳
                                drag_throttle.write_no_update().allow(now, interval);
                                // gesture 为 None（无 Down 记录，如事件丢失）→
                                // 现状行为：update_drag 空转（dragging=false 时
                                // no-op；已升级后的拖拽延续则跟随鼠标）。
                                let scroll_y = scroll_state.read().offset();
                                let (visual_row, visual_col) = super::selection_position(
                                    area,
                                    (mouse.column, mouse.row),
                                    scroll_y,
                                );
                                let mut sel_guard = text_sel.write();
                                if sel_guard.dragging {
                                    // [F5] 历史前插后先把起点按身份搬到新索引；
                                    // 身份失效则明确取消（不复制错误内容）。
                                    if matches!(
                                        crate::kit::message_area::selection::relocate_selection_start(slot_index, &mut sel_guard),
                                        AnchorResolution::Lost
                                    ) {
                                        sel_guard.clear();
                                        return EventResult::Consumed;
                                    }
                                }
                                sel_guard.update_drag(visual_row, visual_col);
                                return EventResult::Consumed;
                            }
                            DragAction::KeepPending => {
                                // 容差内（手抖）：Pending 原样保留，零副作用——
                                // 仅刷新节流时间戳（与现状节流逻辑一致）。
                                drag_throttle.write_no_update().allow(now, interval);
                                return EventResult::Consumed;
                            }
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        // 单击结算分工（依赖 dispatch 注册序）：mod.rs 单击 handler
                        // 先消费 Pending 命中（Consumed）；未命中（Ignored）落到这里。
                        // [F1] Up 按最终位移补结算：中间 Drag 事件可能丢失，正文
                        // 只要 Up 坐标与 Down 不同就必须建立选区。header 仍按单击
                        // 产品规则（它的 Up 已被 entry handler 消费）。
                        let pending = gesture.read().clone();
                        let mut dragging = text_sel.read().dragging;
                        if !dragging
                            && let Some(ref p) = pending
                            && super::release_upgrades(p, (mouse.column, mouse.row))
                        {
                            let scroll_y = scroll_state.read().offset();
                            let (visual_row, visual_col) = super::selection_position(
                                area,
                                (mouse.column, mouse.row),
                                scroll_y,
                            );
                            let mut sel_guard = text_sel.write();
                            sel_guard.start_drag_anchored(
                                p.visual.0,
                                p.visual.1,
                                crate::kit::message_area::selection::capture_selection_anchor(
                                    slot_index, p.visual,
                                ),
                            );
                            sel_guard.update_drag(visual_row, visual_col);
                            dragging = true;
                        }
                        if !dragging {
                            // Pending 未命中（非 entry / 未移动）→ 复位手势，
                            // 本次不产生选区，也不复制。
                            if super::settle_up(false, pending.is_some()) {
                                *gesture.write_no_update() = None;
                            }
                            return EventResult::Consumed;
                        }
                        // Armed 结束时清除任何残留 Pending（正常升级路径已清）。
                        *gesture.write_no_update() = None;
                        // 先 copy 出 normalized_bounds（owned Option），drop read guard
                        let visual = super::selection_position(
                            area,
                            (mouse.column, mouse.row),
                            scroll_state.read().offset(),
                        );
                        let extracted = crate::kit::message_area::selection::finish_drag(
                            slot_index,
                            &mut text_sel.write(),
                            visual,
                            vis_width,
                            view_models,
                            grid,
                        );

                        // 复制（独立线程，不阻塞）
                        if let Some(text) = extracted {
                            crate::kit::message_area::selection::copy_to_clipboard(text);
                        }

                        return EventResult::Consumed;
                    }
                    _ => {}
                }
            } else {
                // 鼠标在消息区外
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        // 清除选区和手势按下记录
                        *text_sel.write() = TextSelection::new();
                        *gesture.write_no_update() = None;
                        return EventResult::Ignored;
                    }
                    _ => {
                        // [S4 hygiene] 区域外 Up 顺手清 gesture——消息区内 Down
                        // 拖出区域外释放是常见路径（拖选拖出窗口），gesture 残留
                        // 至下一次 Down 虽必被覆盖，但"Down 事件丢失"场景下残留
                        // entry_hit 会被 Up 误消费（S1 review L1）。
                        if matches!(
                            mouse.kind,
                            MouseEventKind::Up(MouseButton::Left)
                                | MouseEventKind::Drag(MouseButton::Left)
                        ) {
                            *gesture.write_no_update() = None;
                            return EventResult::Ignored;
                        }
                    }
                }
            }

            // ── 滚动处理（区域内外通用）──
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    super::apply_scroll(
                        SCROLL_LINES as i32,
                        scroll_state,
                        scrollbar_fields,
                        follow_bottom,
                    );
                    request_pages_after_scroll(
                        scroll_state,
                        scrollbar_fields,
                        follow_bottom,
                        Some(crate::kit::history_window::GapSeekDirection::After),
                        false,
                    );
                }
                MouseEventKind::ScrollUp => {
                    super::apply_scroll(
                        -(SCROLL_LINES as i32),
                        scroll_state,
                        scrollbar_fields,
                        follow_bottom,
                    );
                    request_pages_after_scroll(
                        scroll_state,
                        scrollbar_fields,
                        follow_bottom,
                        Some(crate::kit::history_window::GapSeekDirection::Before),
                        true,
                    );
                }
                _ => {}
            }
        }

        // 所有非 Moved/Drag 鼠标事件标记为已消费（防止泄漏到下层组件）
        return EventResult::Consumed;
    }

    // 键盘滚动（替代 ScrollViewState::handle_event——消息区不使用 ScrollView，
    // 其 page_size 永远为 None；自持 ScrollPos 直接滚动）。
    // focus_router::message_accepts_key 仅放行 Ctrl+Up/Down/Home/End。
    // [Why 无翻页分支] 项目约束禁止 PageUp/PageDown 作快捷键
    // （部分终端模拟器将其绑定到终端自身
    // 滚动缓冲、不送达应用，且本消息区 Global/High handler 一旦放行会先于
    // InputArea 消费，破坏输入区行为）。若未来改用 Ctrl+U/Ctrl+D 等组合键实现
    // 翻页，需同时更新 focus_router::message_accepts_key 与 input_accepts_key。
    if let Event::Key(key) = &event
        && key.kind == KeyEventKind::Press
        && focus_router::message_accepts_key(key)
    {
        // 跟随态下 offset 可能是 usize::MAX 哨兵——先归一化到当前模式底部
        // （跟随态为 follow 锚点底，浏览态为完整内容底），否则 Up/Down 要先
        // 消耗巨大偏移（"滚空气"）才生效。
        let fields = *scrollbar_fields.read();
        let max_scroll = viewport_policy::max_scroll(fields.content_length, fields.viewport_length);
        let follow_max_scroll =
            viewport_policy::max_scroll(fields.follow_length, fields.viewport_length);
        let active_max = if *follow_bottom.read() {
            follow_max_scroll
        } else {
            max_scroll
        };
        // 与滚轮相同，按键派发结束时已经会绘制这一帧。
        let mut st = scroll_state.write_no_update();
        if st.offset() > active_max {
            st.set_offset(active_max);
        }
        match key.code {
            KeyCode::Up => st.scroll_up(),
            KeyCode::Down => st.scroll_down(),
            KeyCode::Home => st.scroll_to_top(),
            KeyCode::End => st.scroll_to_bottom(),
            _ => return EventResult::Ignored,
        }
        drop(st);
        // [TRAP] read+write 同 state 同线程冲突——write guard 已 drop 再 read。
        super::update_follow_on_scroll(
            follow_bottom,
            follow_max_scroll,
            max_scroll,
            scroll_state.read().offset(),
        );
        // Ctrl+Up/Home 可以一路滚到已载入窗口顶端（REQ-C01-1）。
        request_pages_after_scroll(
            scroll_state,
            scrollbar_fields,
            follow_bottom,
            None,
            matches!(key.code, KeyCode::Up | KeyCode::Home),
        );
        return EventResult::Consumed;
    }
    EventResult::Ignored
}
