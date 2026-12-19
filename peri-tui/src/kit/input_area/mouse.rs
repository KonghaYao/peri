//! composer 鼠标点击定位与编辑行数钳制。
//!
//! 渲染与点击共用 [`clicked_visual_row`] 的视口窗口；`InputArea` 的 Global
//! 鼠标 handler 以输入区当帧区域与 `overlay_height` 推导 composer 正文起点。

use std::sync::Arc;

use parking_lot::Mutex;
use peri_tui_components::textarea::TextAreaState;
use ratatui_kit::crossterm::event::{Event, MouseButton, MouseEventKind};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Rect;

use crate::kit::atoms::FOCUSED_ENTRY;
use crate::kit::message_area::grid::GridSpec;

use super::render;

/// 点击的视觉行 → 文本视觉行：与渲染共用 [`viewport_window`]。
///
/// composer 只渲染以光标为中心的窗口（高度 = 可见编辑行数）；点击行必须加上同一
/// 窗口起点。填充行（窗口外）返回 `None`。
#[must_use]
pub(crate) fn clicked_visual_row(
    wrap: &peri_tui_components::textarea::WrapResult,
    click_visual_row: usize,
    viewport_height: usize,
) -> Option<usize> {
    let (start, end) = peri_tui_components::textarea::viewport_window(
        wrap.total_visual_rows,
        wrap.cursor_visual_row,
        viewport_height,
    );
    let row = start.checked_add(click_visual_row)?;
    (row < end).then_some(row)
}

/// composer 编辑行数上限：降级上限与底部任务区剩余空间取更小者。
///
/// `hard_cap == None` 表示没有额外限制；结果至少为 1 行（composer 至少显示一行）。
#[must_use]
pub(crate) fn effective_max_editor_rows(max_lines: Option<u16>, hard_cap: Option<u16>) -> u16 {
    let rows = max_lines.unwrap_or(10);
    match hard_cap {
        Some(cap) => rows.min(cap).max(1),
        None => rows.max(1),
    }
}

/// 注册 composer 鼠标点击定位 handler（Global scope，确保点击事件能到达）。
///
/// `overlay_height` 是 composer 上方占用行数（弹出层 + 队列 + Board + 预览）；
/// 点击只在输入区矩形内、且行号位于 composer 顶边框之下时消费。
pub(super) fn mount(
    hooks: &mut Hooks<'_, '_>,
    state: State<TextAreaState>,
    composer_area: Option<Rect>,
    overlay_height: Arc<Mutex<u16>>,
    grid: GridSpec,
    max_lines: Option<u16>,
    max_editor_rows: Option<u16>,
) {
    let state_cl = state;
    let overlay_height_cl = overlay_height;
    // [Slice 3a] §3.1/§10 对齐：正文起点 = prompt 前缀宽度（outer1+accent1+gap），
    // 随 grid gap 变化（gap=1 → 3，gap=2 → 4）。
    let grid_cl = grid;
    // 点击映射按当帧文本重新推导可见行数（底部区域收紧后的值）。
    let max_lines_cl = max_lines;
    let max_editor_rows_cl = max_editor_rows;
    hooks.use_event_handler(
        ratatui_kit::prelude::EventScope::Global,
        ratatui_kit::prelude::EventPriority::High,
        move |event| {
            if let Event::Mouse(mouse) = event {
                // 弹窗或面板激活时不处理鼠标——放行给前景 handler（如模型快速切换弹窗
                // 锚定在状态栏上方、覆盖输入区时，点击弹窗行必须由弹窗消费）。
                if crate::kit::mouse_router::is_occluded() {
                    return EventResult::Ignored;
                }
                if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                    return EventResult::Ignored;
                }
                if let Some(outer) = composer_area {
                    let ov_h = *overlay_height_cl.lock();
                    let composer_top = outer.y.saturating_add(ov_h).saturating_add(1);
                    let text_x = outer.x.saturating_add(2 + grid_cl.gap);
                    // [FIX] 必须加上界：composer 下方是状态栏/通知行，行号同样 >= composer_top。
                    // 长文本（wrap > 10 行，editor_rows clamp 到 10）时 composer_height 不再
                    // 随文本增长，click_visual_row 可能落入 total_visual_rows 范围 → 误把
                    // 状态栏点击当作 composer 点击消费，status_bar 模型切换弹窗收不到事件。
                    if mouse.row >= composer_top
                        && mouse.row < outer.y.saturating_add(outer.height)
                        && mouse.column >= text_x
                    {
                        // [S2 单一事实源] 点击输入框 = 焦点回到输入态：事件
                        // 边界同步清除消息区 entry 导航焦点（消息区仲裁与
                        // 渲染同读 FOCUSED_ENTRY，无需 effect 收敛）——
                        // 否则点击展开后 Enter 仍被消息区消费为折叠切换，
                        // 输入框无法提交。
                        // [已知限制] Down handler 闭包不可注入测试（ratatui-kit
                        // dispatch pub(crate)）；本行迁移正确性由全库 grep 旧
                        // atom 名零残留 + focus_router_test 的
                        // focused=false → Enter 放行语义覆盖（S3 review M1）。
                        *FOCUSED_ENTRY.state().write() = None;
                        let click_visual_row = mouse.row.saturating_sub(composer_top) as usize;
                        let click_display_col = mouse.column.saturating_sub(text_x) as usize;
                        let s = state_cl.read();
                        if !s.text.is_empty() {
                            let tw = outer
                                .width
                                .saturating_sub(render::prompt_and_border_width(grid_cl))
                                .max(1) as usize;
                            let wr =
                                peri_tui_components::textarea::wrap_text(&s.text, s.cursor, tw);
                            let viewport_rows =
                                effective_max_editor_rows(max_lines_cl, max_editor_rows_cl)
                                    as usize;
                            if let Some(visual_row) =
                                clicked_visual_row(&wr, click_visual_row, viewport_rows)
                            {
                                let vl = &wr.visual_lines[visual_row];
                                let mut col = 0usize;
                                let mut target_char = vl.char_range.0;
                                for (i, ch) in vl.text.char_indices() {
                                    let cw =
                                        unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                                    if col + cw > click_display_col {
                                        break;
                                    }
                                    col += cw;
                                    target_char = vl.char_range.0
                                        + vl.text[..i + ch.len_utf8()].chars().count();
                                }
                                drop(s);
                                state_cl.write().desired_col = None;
                                state_cl.write().cursor = target_char;
                                // 点击在 composer 内，消费事件，阻止 message_area 误处理
                                return EventResult::Consumed;
                            }
                        }
                        drop(s);
                    }
                }
            }
            // 点击不在 composer 内，不消费
            EventResult::Ignored
        },
    );
}
