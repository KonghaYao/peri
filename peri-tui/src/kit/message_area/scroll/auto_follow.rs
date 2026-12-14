use ratatui_kit::prelude::*;

use crate::kit::message_area::viewport_policy;

use super::{AutoFollowCtx, SCROLL_PADDING};

// ── 粘性吸底跟随状态 ───────────────────────────────────────────────────

/// 用户滚动后是否应恢复吸底跟随：只有滚到真正底部（offset ≥ max_scroll，
/// 含 Down 溢出 / End / usize::MAX 哨兵）才恢复。
/// [Why 严格到底] 旧版用 proximity 阈值（视口 1/4）判定：loading 中用户上滚
/// ≤ 阈值会在下一次内容增长时被吸回，反复拉锯；且跟随态下内容跳增超过阈值时
/// 跟随被拒绝，视口停在半空、spinner 消失——体验"底部跳动"。
/// 粘性语义：一向上滚动即退出跟随（浏览模式），滚回底部才恢复。
/// [Fix padding] max_scroll 含 mod.rs 的 +2 滚动缓冲（SCROLL_PADDING）：若按它
/// 判定，用户滚到视觉底部（真实内容底 = max_scroll - 2）时 offset 恒差 2 行，
/// 吸底跟随永不恢复。扣除缓冲后「滚到视觉底部」即恢复；内容不满一屏
/// （max_scroll ≤ padding）时 offset=0 仍视为底部。
#[must_use]
pub(super) fn should_follow_after_user_scroll(max_scroll: usize, offset_y: usize) -> bool {
    offset_y >= max_scroll.saturating_sub(SCROLL_PADDING)
}

/// 带下方完整内容范围的跟随判定：有限偏移严格越过 follow 锚点（进入看板区域）
/// 视为浏览；`usize::MAX` 哨兵（End / 强制滚底）按跟随锚点底判定为跟随。
#[must_use]
pub(crate) fn should_follow_in_scroll_range(
    follow_max_scroll: usize,
    total_max_scroll: usize,
    offset_y: usize,
) -> bool {
    if total_max_scroll > follow_max_scroll
        && offset_y != usize::MAX
        && offset_y > follow_max_scroll
    {
        return false;
    }
    should_follow_after_user_scroll(follow_max_scroll, offset_y)
}

/// 带原跟随状态的下一次 follow 判定：`usize::MAX` 哨兵（End）在存在 Kanban 下方
/// 内容时保持原模式——跟随态解析到锚点底，浏览态解析到完整内容底；其余走区间判定。
#[must_use]
pub(crate) fn next_follow_after_user_scroll(
    was_following: bool,
    follow_max_scroll: usize,
    total_max_scroll: usize,
    offset_y: usize,
) -> bool {
    if offset_y == usize::MAX && total_max_scroll > follow_max_scroll {
        return was_following;
    }
    should_follow_in_scroll_range(follow_max_scroll, total_max_scroll, offset_y)
}

/// 用户滚动入口（键盘 / 滚轮 / 滚动条）滚动落定后同步 follow_bottom。
/// write_no_update：事件 dispatch 后 loop 强制 render，无需 wake。
pub(super) fn update_follow_on_scroll(
    follow_bottom: &State<bool>,
    follow_max_scroll: usize,
    total_max_scroll: usize,
    offset_y: usize,
) {
    let was_following = *follow_bottom.read();
    *follow_bottom.write_no_update() =
        next_follow_after_user_scroll(was_following, follow_max_scroll, total_max_scroll, offset_y);
    if crate::kit::history_page_consumer::window_path_enabled() {
        crate::kit::history_window::update_window_viewport_follow(*follow_bottom.read());
    }
}

/// [Slice 4 §6.8] Interaction block 锚定对齐目标：pending block 末行超出视口
/// 时返回对齐偏移（block 底部对齐视口底部），否则 None（不调整）。
///
/// 纯函数——`run_auto_follow` 的 anchor 分支消费；浏览态与跟随态均生效
/// （§6.8「等待时锚定此 block」，不得被新 streaming chunk 滚出视口）。
pub(in crate::kit::message_area) fn anchor_scroll_target(
    scroll_y: usize,
    vis_height: usize,
    anchor_end: usize,
    max_scroll: usize,
) -> Option<usize> {
    if scroll_y.saturating_add(vis_height) < anchor_end {
        Some(anchor_end.saturating_sub(vis_height).min(max_scroll))
    } else {
        None
    }
}

// ── 吸底自动跟随 ─────────────────────────────────────────────────────────

/// reset 后首次非空快照消费一次强制滚底哨兵，并立即记录当前长度。
/// 返回 true 表示本次应强制滚底；后续 replay 批次走粘性 follow guard。
pub(super) fn consume_reset_force_bottom(prev_items_len: &mut usize, items_len: usize) -> bool {
    if *prev_items_len == 0 && items_len > 0 {
        *prev_items_len = items_len;
        true
    } else {
        *prev_items_len = items_len;
        false
    }
}

/// 从 `use_effect` 闭包提取的吸底逻辑。
/// 内部哨兵只用于下一次 effect，不通知；真实滚动与 follow 状态仍需唤醒渲染。
pub(in crate::kit::message_area) fn run_auto_follow(ctx: &AutoFollowCtx) {
    // [Diagnostic] 记录每次 effect 触发的关键参数——trace 历史/submit 两个滚动问题。
    // [Perf] run_auto_follow 随 vm_generation 每 token 触发，info 级日志在默认
    // filter 下逐 token 同步落盘（RollingFileAppender），多 Agent 并发时放大为每秒
    // 数百次文件写。热路径诊断统一降为 trace 级，按需开启
    // `RUST_LOG=...msg_scroll_diag=trace` 排查；低频事件（submit/thread_load 等
    // consumer）仍保持 info。
    tracing::trace!(
        target: "msg_scroll_diag",
        items_len = ctx.items_len,
        follow_rows = ctx.follow_visual_rows,
        total_rows = ctx.total_visual_rows,
        vis_h = ctx.vis_height,
        is_loading = ctx.is_loading,
        follow = *ctx.follow_bottom.read(),
        scroll_y = ctx.scroll_state.read().offset(),
        prev_lsa = *ctx.last_scrolled_at.read(),
        prev_items = *ctx.prev_items_len.read(),
        "auto_follow: entry",
    );

    // [Fix] 内容高度变化后，主动把 scroll_state.offset 钳制到当前模式的有效范围。
    let prev_follow = *ctx.prev_follow_visual_rows.read();
    *ctx.prev_follow_visual_rows.write_no_update() = ctx.follow_visual_rows;
    if prev_follow != ctx.follow_visual_rows && ctx.follow_visual_rows > 0 && ctx.vis_height > 0 {
        let max_scroll = viewport_policy::scroll_limit(
            *ctx.follow_bottom.read(),
            ctx.follow_visual_rows,
            ctx.total_visual_rows,
            ctx.vis_height as usize,
        );
        let current_y = ctx.scroll_state.read().offset();
        if current_y > max_scroll {
            ctx.scroll_state.write().set_offset(max_scroll);
        }
    }

    // [Fix] resize 高度变化（vis_height 变）后跟随底部。
    // [Why] use_effect 依赖（items_len, vm_generation, is_loading, follow_visual_rows）不含
    // vis_height，终端高度变化时 effect 不触发；而渲染侧 clamp 只在 offset > max_scroll
    // 时钳制上限——resize 缩小视口后 max_scroll 变大，offset 停在旧底部不再到底，底部的
    // footer（2 空行 + spinner）被挤出视口。
    // 判定改为 follow_bottom：跟随态（用户没在浏览）resize 后跟随到底；浏览态不打扰。
    // 旧版用 proximity 阈值（视口 1/4）判定，浏览态距底 ≤ 阈值时仍会被误拉。
    let prev_vis = *ctx.prev_vis_height.read();
    *ctx.prev_vis_height.write_no_update() = ctx.vis_height;
    if prev_vis != ctx.vis_height
        && *ctx.follow_bottom.read()
        && ctx.follow_visual_rows > 0
        && ctx.vis_height > 0
    {
        tracing::trace!(
            target: "msg_scroll_diag",
            prev_vis,
            new_vis = ctx.vis_height,
            "auto_follow: resize (vis_height changed) → follow bottom",
        );
        ctx.scroll_state.write().scroll_to_bottom();
        *ctx.last_scrolled_at.write_no_update() = ctx.follow_visual_rows;
    }

    // ── [Fix #1] Submit 强制滚底：用户主动发送 prompt 时 LOADING_EPOCH 递增 ──
    // 当前 effect 可能在 user bubble 到达 VIEW_MODELS 之前触发（submit_consumer
    // 先设 is_loading=true，再 call prompt() RPC）。此时 scroll_to_bottom 定位
    // 到当前的底部位置即可——user bubble 到达后 proximity 自然跟随。
    let prev_epoch = *ctx.prev_loading_epoch.read();
    *ctx.prev_loading_epoch.write_no_update() = ctx.loading_epoch;
    if ctx.loading_epoch != prev_epoch && ctx.follow_visual_rows > 0 && ctx.vis_height > 0 {
        tracing::trace!(
            target: "msg_scroll_diag",
            prev_epoch,
            new_epoch = ctx.loading_epoch,
            "auto_follow: submit detected (LOADING_EPOCH changed) → force scroll_to_bottom",
        );
        ctx.scroll_state.write().scroll_to_bottom();
        *ctx.last_scrolled_at.write_no_update() = ctx.follow_visual_rows;
        *ctx.follow_bottom.write() = true;
        // 不 return——继续走后续逻辑处理 user bubble / 流式增长
    }

    // ── [Fix #2] History 切换 / /clear 检测：BRIDGE_RESET_COUNTER 递增时重置哨兵 ──
    // prev_items_len←0 和 last_scrolled_at←0 一起作为「新会话首次批量加载」的哨兵：
    // 后续的 prev==0 分支（在所有 proximity guard 之前）强制每批 scroll_to_bottom，
    // 且不消费 prev==0（保持 trigger 活跃至 replay 结束）。
    let prev_ctr = *ctx.prev_reset_counter.read();
    *ctx.prev_reset_counter.write_no_update() = ctx.bridge_reset_counter;
    if ctx.bridge_reset_counter != prev_ctr {
        tracing::trace!(
            target: "msg_scroll_diag",
            prev_ctr,
            new_ctr = ctx.bridge_reset_counter,
            "auto_follow: BRIDGE_RESET_COUNTER changed → arming prev==0 force-scroll",
        );
        *ctx.prev_items_len.write_no_update() = 0;
        *ctx.last_scrolled_at.write_no_update() = 0;
    }

    // [TRAP] parking_lot 同 thread 死锁规避：先 read copy 出 owned，guard 在语句末尾 drop，再 write。
    let prev = *ctx.prev_items_len.read();

    // ── 零内容保护 ──
    if ctx.follow_visual_rows == 0 || ctx.vis_height == 0 {
        *ctx.prev_items_len.write_no_update() = ctx.items_len;
        tracing::trace!(target: "msg_scroll_diag", "auto_follow: early return (zero total or vis)");
        return;
    }

    // ── History replay 首批强制滚底（一次性消费 prev==0 哨兵）──
    // reset 后首个非空快照滚到底；立即记录 items_len，后续 replay 批次遵守
    // follow_bottom。用户若在 replay 中上滚，后续增长不再抢回 viewport。
    let force_bottom = {
        let mut prev_items_len = ctx.prev_items_len.write_no_update();
        consume_reset_force_bottom(&mut prev_items_len, ctx.items_len)
    };
    if force_bottom && !ctx.is_loading {
        tracing::trace!(
            target: "msg_scroll_diag",
            items_len = ctx.items_len,
            "auto_follow: consuming reset force-scroll sentinel → scroll_to_bottom",
        );
        ctx.scroll_state.write().scroll_to_bottom();
        *ctx.last_scrolled_at.write_no_update() = ctx.follow_visual_rows;
        *ctx.follow_bottom.write() = true;
        return;
    }

    // loading 首批仍由正常 streaming follow 路径处理；哨兵已消费。

    // ── [Slice 4 §6.8] Interaction block 锚定 ──
    // pending interaction block 存在时，block 末行超出视口 → 视口对齐到 block
    // 底部。**仅跟随态生效**（§6.8 字面「等待时 follow mode 锚定此 block」）：
    // 浏览态（用户滚离底部）下新内容不得移动 viewport（§8.1），锚定分支在
    // `!follow_bottom` 早退之前——跟随态下锚定优先于粘性跟随判定；resize 后
    // 按新快照重算（prev_vis_height 路径共存，anchor 分支在其后覆盖对齐目标）。
    // block 完成（pending=false → 派生扫描不到 → None）后恢复原语义，不强制
    // follow（§15）。[Fix] 浏览态下每帧被拉回 block 底部会打断用户阅读——
    // 与 §8.1「浏览态新内容不得移动 viewport」相悖，改为浏览态跳过锚定。
    if !ctx.selection_active
        && *ctx.follow_bottom.read()
        && let Some((_anchor_start, anchor_end)) = ctx.anchor_visual_range
    {
        let max_scroll =
            viewport_policy::max_scroll(ctx.follow_visual_rows, ctx.vis_height as usize);
        let scroll_y = ctx.scroll_state.read().offset();
        if let Some(target) =
            anchor_scroll_target(scroll_y, ctx.vis_height as usize, anchor_end, max_scroll)
        {
            tracing::trace!(
                target: "msg_scroll_diag",
                anchor_end,
                scroll_y,
                target,
                "auto_follow: interaction anchor → align viewport to block bottom",
            );
            ctx.scroll_state.write().set_offset(target);
            *ctx.last_scrolled_at.write_no_update() = ctx.follow_visual_rows;
        }
        return;
    }

    // ── [REQ-C01-3 / A20] 历史翻页：阅读锚点重定位 + 接近向前边界拉一页 ──
    // 两件事都只作用于**浏览态**（跟随态看的是尾部，插入发生在其上方，吸底跟随自会
    // 处理；内容不足一屏时没有「尾部」可言，按同样口径处理）。翻页 loading 与执行
    // 状态完全分离——这里不碰 ACP_STATE / LOADING_EPOCH / is_loading。
    //
    // 重定位是**身份重定位**而不是几何补偿：目标偏移在 `Transcript::prepare` 里用
    // 「发布前视口顶行所在单元的身份 + 该单元内位移」在**发布后**的新索引里重查得出
    // （`ctx.prepend_relocation`，语义与身份口径见 `viewport_anchor` 模块文档）；
    // 这里只负责在浏览态把它落到 offset 上。身份认不出（单元被替换 / 新窗口里
    // 出现多次）时 `prepend_relocation` 为 `None` → **不补偿**（安全方向：
    // 宁可少补一次，也不把视口推到窗口底部）。
    let browsing = !*ctx.follow_bottom.read();
    let scroll_y = ctx.scroll_state.read().offset();
    if let Some(relocation) = ctx.prepend_relocation
        && let Some(target) = relocation.target_for(!browsing, scroll_y)
    {
        // usize::MAX 是「跟随到底」哨兵，不参与偏移换算（`target_for` 已排除）。
        tracing::trace!(
            target: "msg_scroll_diag",
            from = relocation.from_offset,
            to = relocation.target_offset,
            scroll_y,
            "auto_follow: history page prepended → relocate viewport onto the anchored unit",
        );
        ctx.scroll_state.write().set_offset(target);
    } else if let Some(relocation) = ctx.reflow_relocation
        && let Some(target) = relocation.target_for(!browsing, scroll_y)
    {
        // 图完成/缩放/异步结果只改变同条消息内的高度：顶行内容不变时保持阅读
        // 位置；在底部时交给后续跟随分支。
        tracing::trace!(
            target: "msg_scroll_diag",
            from = relocation.from_offset,
            to = relocation.target_offset,
            scroll_y,
            "auto_follow: intra-message reflow → keep reading anchor",
        );
        ctx.scroll_state.write().set_offset(target);
    }
    // [F6] 拖选进行中：暂停输出增长驱动的吸底跟随。暂停点放在历史前插
    // 重定位之后——结构变化时视口仍要按身份补偿，否则鼠标下的内容会跳走；
    // 但 loading/growth 分支的 `scroll_to_bottom` 必须跳过，鼠标不动时
    // 选区不能被新输出推着扩大。手势结束后 follow_bottom 原值保持，粘性
    // 吸底语义自然恢复。
    if ctx.selection_active {
        tracing::trace!(
            target: "msg_scroll_diag",
            scroll_y = ctx.scroll_state.read().offset(),
            "auto_follow: text selection in progress → pause output-driven follow",
        );
        return;
    }
    // 向前边界：视口顶端贴着已载入窗口的最早一行。内容不足一屏时同样算贴边——
    // 稀疏首屏的旧历史空缺正是这种形态（REQ-C01-1）。相同 cursor 的并发触发在
    // 认领处合并，退避窗口内的重复触发是 no-op（REQ-C01-2）。
    //
    // 这里只覆盖「内容变化驱动的触发」（含稀疏首屏自动续读）；**空闲会话**里
    // 用户滚到顶端由滚动事件路径触发（`scroll/event.rs` 的
    // `request_older_page_at_scroll_facts`，见 `history_paging::request_older_page_at_boundary`
    // 的调用路径说明）。
    crate::kit::history_paging::request_older_page_at_boundary(
        !browsing,
        scroll_y,
        ctx.follow_visual_rows,
        ctx.vis_height as usize,
    );
    // 跟随态在底部：按 after_cursor 拉取更新的一页；consumer 自己合并/退避。
    // V2 激活时 after 方向也只走同一 reducer，V1 窗口队列不得参与。
    if !browsing {
        if crate::kit::history_v2::consumer::v2_path_active() {
            crate::kit::history_v2::consumer::request_newer_page_if_due();
        } else {
            crate::kit::history_page_consumer::request_window_newer_page_if_due();
        }
    }

    // ── 粘性跟随 guard ──
    // [Why] 用户一旦向上滚动（offset < max_scroll，update_follow_on_scroll 已置
    // false）即进入浏览模式：内容增长不再吸回，可自由翻看历史。
    // 只有滚回真正底部（或 submit / replay / shrink 等结构性事件）才恢复跟随。
    // 旧版只有 proximity 阈值（视口 1/4）：loading 中上滚 ≤ 阈值会在下一次内容
    // 增长时被吸回，反复拉锯；且内容单帧跳增超过阈值时跟随被拒绝，视口停在
    // 半空、spinner 消失——底部跳动。粘性语义下这两类问题都不存在。
    if !*ctx.follow_bottom.read() {
        tracing::trace!(target: "msg_scroll_diag", "auto_follow: browsing (follow=false) → skip");
        return;
    }

    let prev_lsa = *ctx.last_scrolled_at.read();

    if ctx.is_loading {
        if ctx.follow_visual_rows > prev_lsa {
            tracing::trace!(target: "msg_scroll_diag", "auto_follow: loading → scroll_to_bottom");
            ctx.scroll_state.write().scroll_to_bottom();
            *ctx.last_scrolled_at.write_no_update() = ctx.follow_visual_rows;
        } else {
            tracing::trace!(target: "msg_scroll_diag", follow = ctx.follow_visual_rows, prev_lsa, "auto_follow: loading → skip (follow rows not greater than prev_lsa)");
        }
        return;
    }

    if ctx.items_len < prev {
        tracing::trace!(target: "msg_scroll_diag", items_len = ctx.items_len, prev, "auto_follow: shrink → scroll_to_bottom");
        ctx.scroll_state.write().scroll_to_bottom();
        *ctx.last_scrolled_at.write_no_update() = ctx.follow_visual_rows;
        *ctx.follow_bottom.write() = true;
        return;
    }

    if ctx.follow_visual_rows > prev_lsa {
        tracing::trace!(target: "msg_scroll_diag", "auto_follow: non-loading growth → scroll_to_bottom");
        ctx.scroll_state.write().scroll_to_bottom();
        *ctx.last_scrolled_at.write_no_update() = ctx.follow_visual_rows;
    } else {
        tracing::trace!(target: "msg_scroll_diag", follow = ctx.follow_visual_rows, prev_lsa, "auto_follow: non-loading → skip (follow rows not greater than prev_lsa)");
    }
}
