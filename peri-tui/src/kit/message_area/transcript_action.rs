//! 焦点条目内的 Tab 动作序列：Mermaid「查看图」与内联图片（含可读标签）。
//!
//! 序号分别指向 `VmCacheSlot::mermaid_fences` / `VmCacheSlot::image_lines`；
//! 两者共用一条按逻辑行排序的序列（同一行 Mermaid 优先），Tab 循环选中，
//! Enter 打开当前项。图片打开与鼠标松手共用 `capture_restore` + `request_open`，
//! 因此请求槽里的图源、阅读锚点、跟随模式与焦点语义完全一致。

use super::vm_cache_slot::VmCacheSlot;

/// 焦点条目内可激活的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TranscriptAction {
    Mermaid(usize),
    Image(usize),
}

/// 条目内动作序列：Mermaid 围栏 + 有像素/标签放置的内联图片，按逻辑行排序。
///
/// `@image` meta 行（`inline == None`）走系统打开，不在序列里。同一逻辑行上
/// Mermaid 先于图片（稳定排序保留插入顺序）。
pub(super) fn action_sequence(cache: &VmCacheSlot) -> Vec<TranscriptAction> {
    let mut entries: Vec<(usize, TranscriptAction)> = cache
        .mermaid_fences
        .iter()
        .enumerate()
        .map(|(index, span)| (span.logical.start, TranscriptAction::Mermaid(index)))
        .collect();
    entries.extend(
        cache
            .image_lines
            .iter()
            .enumerate()
            .filter(|(_, info)| info.inline.is_some())
            .map(|(index, info)| (info.logical_idx, TranscriptAction::Image(index))),
    );
    entries.sort_by_key(|(logical, _)| *logical);
    entries.into_iter().map(|(_, action)| action).collect()
}

/// Tab 循环选中下一次动作（None → 首项 → … → 末项 → 首项）。
pub(super) fn cycle_action(
    sequence: &[TranscriptAction],
    current: Option<TranscriptAction>,
) -> Option<TranscriptAction> {
    let current_index =
        current.and_then(|current| sequence.iter().position(|action| *action == current));
    crate::kit::mermaid::next_action(sequence.len(), current_index)
        .and_then(|index| sequence.get(index).copied())
}

/// Enter 打开选中的内联图片：写入查看器请求槽，返回是否消费。
///
/// 选中项已失效（cache 变短/图片被移除）时不消费，交回折叠/提交逻辑。
pub(super) fn open_selected_image(
    slot: usize,
    action: TranscriptAction,
    caches: &[VmCacheSlot],
    scroll_y: usize,
    follow_bottom: bool,
    focused: Option<&crate::kit::atoms::FocusedEntry>,
) -> bool {
    let TranscriptAction::Image(index) = action else {
        return false;
    };
    let Some(cache) = caches.get(slot) else {
        return false;
    };
    let Some(placement) = cache
        .image_lines
        .get(index)
        .and_then(|info| info.inline.as_ref())
    else {
        return false;
    };
    let restore =
        super::inline_image_hit::capture_restore(caches, scroll_y, follow_bottom, focused);
    crate::kit::image_viewer_host::request_open(placement.source.clone(), restore);
    true
}
