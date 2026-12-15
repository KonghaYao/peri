//! 主时间线与 SubAgent 详情面板共用的视口策略（D）。
//!
//! 这里只保留纯算术与判定：给定内容高 / 视口高 / 旧上缘，算出新上缘。
//! 不读 atom、不做布局、不持有状态——两个 surface 各自持有状态与绘制，但
//! 「最大可滚、clamp、初始位置、吸底跟随」只有这一份实现。
//!
//! 身份锚点和图片/图表重排由共享时间线缓存负责。

/// 最大可滚动上缘：内容高不足一屏时为 0。
///
/// 跟随态用 `usize::MAX` 作「贴底」哨兵，`clamp_top` 会把它收敛成该值。
#[must_use]
pub(crate) fn max_scroll(height: usize, viewport: usize) -> usize {
    height.saturating_sub(viewport)
}

/// 把上缘收敛到 `[0, max_scroll]`。
#[must_use]
pub(crate) fn clamp_top(top: usize, height: usize, viewport: usize) -> usize {
    top.min(max_scroll(height, viewport))
}

/// 当前滚动模式下的内容高度：跟随态用 follow 锚点，浏览态用完整内容高度。
#[must_use]
pub(crate) fn scroll_height(
    follow_bottom: bool,
    follow_visual_rows: usize,
    total_visual_rows: usize,
) -> usize {
    if follow_bottom {
        follow_visual_rows
    } else {
        total_visual_rows
    }
}

/// 当前滚动模式下的最大滚动上缘。
#[must_use]
pub(crate) fn scroll_limit(
    follow_bottom: bool,
    follow_visual_rows: usize,
    total_visual_rows: usize,
    viewport: usize,
) -> usize {
    max_scroll(
        scroll_height(follow_bottom, follow_visual_rows, total_visual_rows),
        viewport,
    )
}

/// 打开/重建时的初始上缘：running 贴尾，completed 贴头。
#[must_use]
pub(crate) fn initial_top(running: bool, height: usize, viewport: usize) -> usize {
    if running {
        max_scroll(height, viewport)
    } else {
        0
    }
}

/// 吸底跟随：源变化且变高、原本已在尾部时贴新尾部；否则只做 clamp。
///
/// `previous_height == 0`（还没有内容基线）时不算「在尾部」，与面板/主区既有口径
/// 一致：首帧由 [`initial_top`] 决定位置，不在这里补。
#[must_use]
pub(crate) fn follow_top(
    top: usize,
    previous_height: usize,
    previous_viewport: usize,
    height: usize,
    viewport: usize,
    source_changed: bool,
) -> usize {
    let at_bottom = previous_height > 0 && top >= max_scroll(previous_height, previous_viewport);
    if at_bottom && (previous_viewport != viewport || (source_changed && height > previous_height))
    {
        return max_scroll(height, viewport);
    }
    clamp_top(top, height, viewport)
}

/// 正文 Paragraph 的滚动偏移。
///
/// `core_total == 0`（只有 footer 的视口）必须直接使用 `scroll_y`：此时
/// Paragraph 内容就是 footer，渲染偏移与 footer 热区的绝对视觉偏移同源。
/// 否则 core 内截取首行的剩余偏移为 `vp_first_offset`，footer-only 偏移为
/// `scroll_y - core_total`。
#[must_use]
pub(crate) fn paragraph_scroll_offset(
    core_total_visual_rows: usize,
    scroll_y: usize,
    vp_first_offset: usize,
) -> u16 {
    let offset = if core_total_visual_rows == 0 {
        scroll_y
    } else if scroll_y >= core_total_visual_rows {
        scroll_y - core_total_visual_rows
    } else {
        vp_first_offset
    };
    offset.min(usize::from(u16::MAX)) as u16
}

/// §8.1 `↓ New output` 指示器判定：浏览态（用户滚离底部，follow=false）且
/// 视口未到**真实内容底**时显示。
///
/// [Why 内容底口径] `content_bottom` = core + footer 视觉行数（**不含**
/// SCROLL_PADDING 缓冲——缓冲行不可见，滚到视觉底部即消失）。与粘性 follow
/// 恢复（`should_follow_after_user_scroll` 同样扣缓冲）口径对齐：滚到底时
/// follow 恢复 true 且指示器消失；浏览态中内容增长不移动 viewport，指示器
/// 出现提示有未看的新输出。
#[must_use]
pub(crate) fn new_output_indicator_active(
    follow_bottom: bool,
    scroll_y: usize,
    vis_height: usize,
    content_bottom: usize,
) -> bool {
    !follow_bottom && scroll_y.saturating_add(vis_height) < content_bottom
}
