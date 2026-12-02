//! 消息区内联图片的同帧命中、按下/松手与关闭后的阅读位置恢复。
//!
//! 命中快照由 [`super::inline_image_draw::InlineImageDrawHook`] 在完成帧绘制后
//! 写入：矩形就是实际画出的位置（含纵向裁切与横向越界标签）。按下只记录候选，
//! 松手时要求同一目标、同一会话、同一滚动位置与布局、未发生拖拽且未被前景遮挡；
//! 图源版本在按下与松手各取一次，载荷淘汰/文件改写会让旧按压失效。
//!
//! 打开查看器的请求经 [`crate::kit::image_viewer_host`] 的全局请求槽交给
//! `app_shell` 的唯一查看器；关闭后的阅读锚点/跟随模式/焦点由本模块 effect 应用。

use std::sync::Arc;

use ratatui_kit::crossterm::event::{Event, MouseButton, MouseEventKind};
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Rect;

use super::inline_image_draw::InlineImageHit;
use super::scroll::ScrollPos;
use super::vm_cache_slot::VmCacheSlot;
use crate::kit::atoms::{BRIDGE_RESET_COUNTER, FOCUSED_ENTRY, FocusedEntry, VIEW_MODELS};
use crate::kit::image_view;
use crate::kit::image_viewer::{ReadingAnchorKey, RestoreTarget, ViewerFollow, ViewerSourceId};
use crate::kit::image_viewer_host;
use crate::kit::mouse_router;

/// 图片的稳定身份（不依赖坐标；滚动/重排后仍可比较）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InlineTarget {
    pub(super) slot_index: usize,
    pub(super) vm_hash: u64,
    pub(super) image_ordinal: usize,
    pub(super) source: ViewerSourceId,
}

fn target_of(hit: &InlineImageHit) -> InlineTarget {
    InlineTarget {
        slot_index: hit.slot_index,
        vm_hash: hit.vm_hash,
        image_ordinal: hit.image_ordinal,
        source: hit.source.clone(),
    }
}

/// 按下时冻结的候选：目标身份 + 当时的布局/会话/图源版本。
#[derive(Debug, Clone)]
pub(super) struct InlinePress {
    target: InlineTarget,
    area: Rect,
    scroll_y: usize,
    session: u64,
    source_version: u64,
    viewer_epoch: u64,
}

fn hit_at(hits: &[InlineImageHit], x: u16, y: u16) -> Option<&InlineImageHit> {
    hits.iter().find(|hit| {
        x >= hit.rect.x && x < hit.rect.right() && y >= hit.rect.y && y < hit.rect.bottom()
    })
}

fn source_version(source: &ViewerSourceId) -> Option<u64> {
    image_view::source_version(source.as_image_source())
}

/// 按下命中：返回候选按压；图源已不可读（上传淘汰/文件消失）时不登记。
pub(super) fn press_at(
    hits: &[InlineImageHit],
    x: u16,
    y: u16,
    session: u64,
    area: Rect,
    scroll_y: usize,
) -> Option<InlinePress> {
    let hit = hit_at(hits, x, y)?;
    let version = source_version(&hit.source)?;
    Some(InlinePress {
        target: target_of(hit),
        area,
        scroll_y,
        session,
        source_version: version,
        viewer_epoch: image_viewer_host::viewer_epoch(),
    })
}

/// 松手时的布局/会话/遮挡快照；任一项与按下时不同都拒绝打开。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReleaseContext {
    pub session: u64,
    pub area: Rect,
    pub scroll_y: usize,
    pub occluded: bool,
}

/// 松手结算：只有同一目标、同一布局/会话、未拖拽且未被遮挡才返回打开目标。
pub(super) fn release_at(
    press: Option<&InlinePress>,
    hits: &[InlineImageHit],
    x: u16,
    y: u16,
    ctx: ReleaseContext,
) -> Option<InlineTarget> {
    let press = press?;
    if ctx.occluded
        || press.session != ctx.session
        || press.area != ctx.area
        || press.scroll_y != ctx.scroll_y
        || press.viewer_epoch != image_viewer_host::viewer_epoch()
    {
        return None;
    }
    let hit = hit_at(hits, x, y)?;
    if target_of(hit) != press.target {
        return None;
    }
    if source_version(&hit.source) != Some(press.source_version) {
        return None;
    }
    Some(press.target.clone())
}

/// 当前顶部可见槽位与槽内偏移（捕获阅读锚点用；caches 与视觉行同源）。
fn top_slot(caches: &[VmCacheSlot], scroll_y: usize) -> Option<(usize, &VmCacheSlot, usize)> {
    let mut start = 0usize;
    for (slot, cache) in caches.iter().enumerate() {
        let end = start.saturating_add(cache.visual_rows);
        if scroll_y < end || slot + 1 == caches.len() {
            return Some((slot, cache, start));
        }
        start = end;
    }
    None
}

/// 打开前捕获恢复目标：跟随模式、顶部条目身份 + 槽内视觉行、输入焦点。
#[must_use]
pub(super) fn capture_restore(
    caches: &[VmCacheSlot],
    scroll_y: usize,
    follow_bottom: bool,
    focused: Option<&FocusedEntry>,
) -> RestoreTarget {
    let follow = if follow_bottom {
        ViewerFollow::FollowBottom
    } else {
        ViewerFollow::BrowseHistory
    };
    let anchor = top_slot(caches, scroll_y).map(|(slot, cache, start)| ReadingAnchorKey {
        entry: format!("{slot}:{}", cache.content_hash),
        row: scroll_y.saturating_sub(start),
    });
    RestoreTarget {
        follow,
        anchor,
        focused_entry: focused.map(|entry| entry.slot),
        input_focus: focused.is_none(),
    }
}

/// 每帧发布当前阅读位置快照：输入区等不知道消息区滚动状态的打开方共用。
pub(super) fn publish_snapshot(
    caches: &[VmCacheSlot],
    scroll_y: usize,
    follow_bottom: bool,
    focused: Option<&FocusedEntry>,
) {
    image_viewer_host::publish_restore_snapshot(Some(capture_restore(
        caches,
        scroll_y,
        follow_bottom,
        focused,
    )));
}

fn parse_anchor(entry: &str) -> Option<(usize, u64)> {
    let (slot, hash) = entry.split_once(':')?;
    Some((slot.parse().ok()?, hash.parse().ok()?))
}

fn slot_start(caches: &[VmCacheSlot], slot: usize) -> usize {
    caches
        .iter()
        .take(slot)
        .map(|cache| cache.visual_rows)
        .sum()
}

fn resolve_slot(caches: &[VmCacheSlot], slot: usize, hash: u64) -> Option<usize> {
    match caches.get(slot) {
        Some(cache) if cache.content_hash == hash => Some(slot),
        _ => caches.iter().position(|cache| cache.content_hash == hash),
    }
}

/// 锚点换算：按条目 hash 在最新缓存中找回条目起点，再叠加槽内行。
pub(super) fn restore_offset(target: &RestoreTarget, caches: &[VmCacheSlot]) -> Option<usize> {
    let anchor = target.anchor.as_ref()?;
    let (slot, hash) = parse_anchor(&anchor.entry)?;
    let slot = resolve_slot(caches, slot, hash)?;
    Some(slot_start(caches, slot).saturating_add(anchor.row))
}

/// 焦点恢复目标：输入区优先，否则回到原条目槽位。
pub(super) fn restore_focus_slot(target: &RestoreTarget) -> Option<usize> {
    if target.input_focus {
        None
    } else {
        target.focused_entry
    }
}

/// 关闭后滚动位置的目标（纯规划结果，写入由 [`apply_restore`] 执行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ScrollRestore {
    FollowBottom,
    Offset(usize),
    /// 锚点认不出（条目被移除/替换）：保持当前位置。
    Keep,
}

/// 关闭后焦点目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FocusRestore {
    Entry(usize),
    Input,
}

/// 一次关闭恢复的完整规划；`apply_restore` 只负责把它写进响应式状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RestorePlan {
    pub scroll: ScrollRestore,
    pub focus: FocusRestore,
}

/// 规划关闭后的滚动/焦点恢复（不写状态，单测直接锁定）。
#[must_use]
pub(super) fn plan_restore(target: &RestoreTarget, caches: &[VmCacheSlot]) -> RestorePlan {
    let scroll = if target.follow == ViewerFollow::FollowBottom {
        ScrollRestore::FollowBottom
    } else {
        restore_offset(target, caches).map_or(ScrollRestore::Keep, ScrollRestore::Offset)
    };
    let focus = match restore_focus_slot(target) {
        Some(slot) => FocusRestore::Entry(slot),
        None => FocusRestore::Input,
    };
    RestorePlan { scroll, focus }
}

/// 应用关闭结果：跟随底部或回到原条目位置，并恢复输入/条目焦点。
pub(super) fn apply_restore(
    target: &RestoreTarget,
    follow_bottom: &State<bool>,
    scroll_state: &State<ScrollPos>,
    caches: &[VmCacheSlot],
) {
    let plan = plan_restore(target, caches);
    *follow_bottom.write() = target.follow == ViewerFollow::FollowBottom;
    match plan.scroll {
        ScrollRestore::FollowBottom => scroll_state.write().scroll_to_bottom(),
        ScrollRestore::Offset(row) => scroll_state.write().set_offset(row),
        ScrollRestore::Keep => {}
    }
    match plan.focus {
        FocusRestore::Entry(slot) => {
            let snapshot = VIEW_MODELS.state().read().clone();
            if slot < snapshot.items.len() {
                super::entry_nav::set_entry_focus(&snapshot, slot);
            } else {
                FOCUSED_ENTRY.set(None);
            }
        }
        FocusRestore::Input => FOCUSED_ENTRY.set(None),
    }
}

/// 注册按下/松手路由（必须早于消息区 scroll handler：滚轮要按原路径滚动）。
// 句柄多但都是 handler 闭包所需的局部 State；与 hits.rs 的同类注册保持一致。
#[allow(clippy::too_many_arguments)]
pub(super) fn register(
    hooks: &mut Hooks,
    hits: State<Arc<Vec<InlineImageHit>>>,
    press: State<Option<InlinePress>>,
    scroll_state: State<ScrollPos>,
    follow_bottom: State<bool>,
    caches: State<Vec<VmCacheSlot>>,
    gesture: State<Option<super::scroll::GesturePending>>,
    area_rect: Option<Rect>,
) {
    let focused = hooks.use_atom(&FOCUSED_ENTRY);
    hooks.use_event_handler(EventScope::Global, EventPriority::High, move |event| {
        if let Event::Resize(_, _) = event {
            *press.write_no_update() = None;
            return EventResult::Ignored;
        }
        let Event::Mouse(mouse) = event else {
            return EventResult::Ignored;
        };
        let (x, y) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                *press.write_no_update() = None;
                if mouse_router::is_occluded() {
                    return EventResult::Ignored;
                }
                let Some(area) = area_rect else {
                    return EventResult::Ignored;
                };
                let scroll_y = scroll_state.read().offset();
                let session = BRIDGE_RESET_COUNTER.get();
                if let Some(candidate) = press_at(&hits.read(), x, y, session, area, scroll_y) {
                    *press.write_no_update() = Some(candidate);
                }
                // 不消费：文本选区/滚动仍可从图片上开始；Drag 会取消打开。
                EventResult::Ignored
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                *press.write_no_update() = None;
                EventResult::Ignored
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let candidate = press.write_no_update().take();
                let Some(candidate) = candidate else {
                    return EventResult::Ignored;
                };
                let Some(area) = area_rect else {
                    return EventResult::Ignored;
                };
                let scroll_y = scroll_state.read().offset();
                let session = BRIDGE_RESET_COUNTER.get();
                let focused_entry = focused.read().clone();
                let Some(target) = release_at(
                    Some(&candidate),
                    &hits.read(),
                    x,
                    y,
                    ReleaseContext {
                        session,
                        area,
                        scroll_y,
                        occluded: mouse_router::is_occluded(),
                    },
                ) else {
                    return EventResult::Ignored;
                };
                // Up 被查看器打开动作消费：scroll handler 不再收到 Up，
                // 必须显式复位 Pending 手势，否则吸底跟随会被永久暂停。
                *gesture.write_no_update() = None;
                let restore = capture_restore(
                    &caches.read(),
                    scroll_y,
                    *follow_bottom.read(),
                    focused_entry.as_ref(),
                );
                image_viewer_host::request_open(target.source, restore);
                EventResult::Consumed
            }
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => {
                *press.write_no_update() = None;
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    });
}

/// 订阅查看器关闭结果并应用（effect 边界；滚动/焦点写入不发生在 draw 期）。
pub(super) fn register_restore_effect(
    hooks: &mut Hooks,
    follow_bottom: State<bool>,
    scroll_state: State<ScrollPos>,
    caches: State<Vec<VmCacheSlot>>,
) {
    let result = hooks.use_atom(&image_viewer_host::VIEWER_RESTORE_RESULT);
    let value = result.read().clone();
    let value_for_effect = value.clone();
    hooks.use_effect(
        move || {
            let Some(target) = value_for_effect.as_ref() else {
                return;
            };
            image_viewer_host::take_restore_result();
            apply_restore(target, &follow_bottom, &scroll_state, &caches.read());
        },
        (value,),
    );
}

#[cfg(test)]
#[path = "inline_image_hit_test.rs"]
mod tests;
