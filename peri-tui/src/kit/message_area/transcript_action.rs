//! 焦点条目内的 Tab 动作序列：Mermaid「查看图」与内联图片（含可读标签）。
//!
//! 内联图片用**稳定身份**（[`ImageActionKey`]：条目 + 内容版本 + 图片出现序号），
//! 不用 `image_lines` 下标——前置图片由 pending 变 ready/failed 会增删条目并整列
//! 位移下标，序号不变。Mermaid 序号指向 `VmCacheSlot::mermaid_fences`。
//! 两者共用一条按逻辑行排序的序列（同一行 Mermaid 优先），Tab 循环选中，
//! Enter 打开当前项；身份消失时清空选择，绝不回退到「同序号的其他图片」。
//! 图片打开与鼠标松手共用 `capture_restore` + `request_open`，因此请求槽里的
//! 图源、阅读锚点、跟随模式与焦点语义完全一致。

use super::vm_cache_slot::VmCacheSlot;

/// 内联图片动作的稳定身份：条目槽位 + 内容 hash + 文档内图片出现序号。
///
/// `vm_hash` 是渲染时写进 `ImageLineInfo` 所属缓存的内容版本：正文变化（编辑、
/// 流式追加、消息替换）后旧选择的 hash 不再匹配 → 视为身份消失，清空选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ImageActionKey {
    pub(super) slot_index: usize,
    pub(super) vm_hash: u64,
    pub(super) ordinal: usize,
}

/// 焦点条目内可激活的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TranscriptAction {
    Mermaid(usize),
    Image(ImageActionKey),
}

impl TranscriptAction {
    /// 该动作绑定的图片身份（Mermaid 为 `None`）。
    pub(super) fn image_key(self) -> Option<ImageActionKey> {
        match self {
            Self::Mermaid(_) => None,
            Self::Image(key) => Some(key),
        }
    }
}

/// 条目内动作序列：Mermaid 围栏 + 有像素/标签放置的内联图片，按逻辑行排序。
///
/// `@image` meta 行（`inline == None`）走系统打开，不在序列里。同一逻辑行上
/// Mermaid 先于图片（稳定排序保留插入顺序）。
pub(super) fn action_sequence(slot_index: usize, cache: &VmCacheSlot) -> Vec<TranscriptAction> {
    let mut entries: Vec<(usize, TranscriptAction)> = cache
        .entry
        .artifacts
        .mermaid_fences
        .iter()
        .enumerate()
        .map(|(index, span)| (span.logical.start, TranscriptAction::Mermaid(index)))
        .collect();
    entries.extend(
        cache
            .entry
            .artifacts
            .image_lines
            .iter()
            .filter(|info| info.inline.is_some())
            .map(|info| {
                (
                    info.logical_idx,
                    TranscriptAction::Image(ImageActionKey {
                        slot_index,
                        vm_hash: cache.content_hash,
                        ordinal: info.image_ordinal,
                    }),
                )
            }),
    );
    entries.sort_by_key(|(logical, _)| *logical);
    entries.into_iter().map(|(_, action)| action).collect()
}

/// Tab 循环选中下一次动作（None → 首项 → … → 末项 → 首项）。
///
/// 当前选中项已不在序列里（内容变化/图片消失）时从首项重新开始——这是显式的
/// 重新选择（下一次 Enter 只打开刚刚标记的项），不会静默落到同序号的其他图片。
pub(super) fn cycle_action<T: Copy + PartialEq>(sequence: &[T], current: Option<T>) -> Option<T> {
    let current_index =
        current.and_then(|current| sequence.iter().position(|action| *action == current));
    crate::kit::mermaid::next_action(sequence.len(), current_index)
        .and_then(|index| sequence.get(index).copied())
}

pub(super) fn image_source(
    slot: usize,
    action: TranscriptAction,
    caches: &[VmCacheSlot],
) -> Option<crate::kit::image_viewer::ViewerSourceId> {
    let key = action.image_key()?;
    let cache = caches.get(slot)?;
    if key.slot_index != slot || cache.content_hash != key.vm_hash {
        return None;
    }
    cache
        .entry
        .artifacts
        .image_lines
        .iter()
        .find(|info| info.image_ordinal == key.ordinal)
        .and_then(|info| info.inline.as_ref())
        .map(|placement| placement.source.clone())
}

pub(super) fn fence_for(
    slots: &[VmCacheSlot],
    selected: Option<(usize, TranscriptAction)>,
) -> Option<&crate::kit::mermaid::FenceSpan> {
    let (slot, TranscriptAction::Mermaid(index)) = selected? else {
        return None;
    };
    slots.get(slot)?.entry.artifacts.mermaid_fences.get(index)
}

pub(super) fn pan_selected(
    code: ratatui_kit::crossterm::event::KeyCode,
    slots: &[VmCacheSlot],
    selected: Option<(usize, TranscriptAction)>,
) -> bool {
    let Some(delta) = super::mermaid_scroll::mermaid_arrow_delta(code) else {
        return false;
    };
    let Some(span) =
        fence_for(slots, selected).filter(|span| crate::kit::mermaid::action_selected(&span.key))
    else {
        return false;
    };
    let Some(view) = span.h_view else {
        return false;
    };
    super::mermaid_scroll::scroll_step(
        &span.key,
        delta,
        view.viewport,
        view.max_offset,
        view.layout_width,
        view.offset_policy,
    );
    true
}

/// Enter 打开选中的内联图片：写入查看器请求槽，返回是否消费。
///
/// 按稳定身份（条目 + 内容版本 + 序号）在**当前**缓存里重新解析；身份已消失
/// （图片被移除、正文已变、条目已换）时返回 `false`，调用方清空选择，不打开
/// 任何其他图片。
pub(super) fn open_selected_image(
    slot: usize,
    action: TranscriptAction,
    caches: &[VmCacheSlot],
    scroll_y: usize,
    follow_bottom: bool,
    focused: Option<&crate::kit::atoms::FocusedEntry>,
) -> bool {
    let Some(source) = image_source(slot, action, caches) else {
        return false;
    };
    let restore =
        super::inline_image_hit::capture_restore(caches, scroll_y, follow_bottom, focused);
    crate::kit::image_viewer_host::request_open(source, restore);
    true
}

/// 消息导航层的按键计划（纯决策：不读写状态、不做 IO）。
///
/// 生产调用点：`handlers::register_keyboard_nav` 的 Tab 与 Enter 分支都只经由
/// [`plan_message_nav`] 决定动作，再执行状态写入/打开请求。`ratatui-kit` 没有
/// 公开事件 dispatch，闭包注册本身无法在单测里触发；把分支判定抽到这里，
/// 至少让「Tab 循环 / Enter 打开 / 非目标键」的决策可被回归测试锁定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MessageNavPlan {
    /// 不属于消息导航：放行给后续 handler（折叠、输入区、提交）。
    Ignore,
    /// Tab：选中（循环）当前条目内的下一个动作。
    Select {
        slot: usize,
        action: TranscriptAction,
    },
    /// Enter：打开选中的内联图片（身份失效时调用方清空选择，不打开别图）。
    OpenImage {
        slot: usize,
        action: TranscriptAction,
    },
    /// Enter：打开选中的 Mermaid 详情图。
    OpenMermaid { slot: usize, index: usize },
}

/// 消息导航的按键决策：[`MessageNavPlan`]。
///
/// - Tab 只在有焦点条目且该条目有动作时选中下一项（无焦点/无动作 → `Ignore`，
///   放行给输入区 Tab 补全）；
/// - Enter 只打开仍属于当前焦点条目的选中项；`selection` 为空 → `Ignore`，
///   回到折叠/提交语义；
/// - 其余按键（含 Space 预览）一律 `Ignore`。
pub(super) fn plan_message_nav(
    code: ratatui_kit::crossterm::event::KeyCode,
    focused_slot: Option<usize>,
    selection: Option<(usize, TranscriptAction)>,
    sequence: &[TranscriptAction],
) -> MessageNavPlan {
    match code {
        ratatui_kit::crossterm::event::KeyCode::Tab => match focused_slot {
            Some(slot) if !sequence.is_empty() => {
                let current = selection
                    .filter(|(selected, _)| *selected == slot)
                    .map(|(_, action)| action);
                cycle_action(sequence, current)
                    .map(|action| MessageNavPlan::Select { slot, action })
                    .unwrap_or(MessageNavPlan::Ignore)
            }
            _ => MessageNavPlan::Ignore,
        },
        ratatui_kit::crossterm::event::KeyCode::Enter => match (focused_slot, selection) {
            (Some(slot), Some((selected_slot, action))) if selected_slot == slot => match action {
                TranscriptAction::Image(_) => MessageNavPlan::OpenImage { slot, action },
                TranscriptAction::Mermaid(index) => MessageNavPlan::OpenMermaid { slot, index },
            },
            _ => MessageNavPlan::Ignore,
        },
        _ => MessageNavPlan::Ignore,
    }
}

#[cfg(test)]
#[path = "transcript_action_test.rs"]
mod tests;
