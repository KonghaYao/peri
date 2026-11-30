//! 内联 Mermaid 的横向偏移：按围栏身份保存纯展示状态。
//!
//! 偏移不属于预览状态机——同一份已发布帧可以在不同列被读取，不需要重新
//! 排版。版本号只用于让所属消息的行缓存失效，不参与几何缓存键。
//!
//! 两个后端对「重排」的语义不同：
//! - mermaid-text 方向稳定：流式变窄、变宽与 resize 一样只按当前最大值 clamp，
//!   阅读列不因内容变化丢失；
//! - limu 可能换向（LR→TB）或整体变窄/变宽，旧阅读列已无意义：请求列宽
//!   （`layout_width`）变化时把偏移归零。策略由帧的引擎决定，hscroll 本身不感知后端。

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use peri_tui_components::scrollbar::bounded_offset;

use crate::kit::markdown::MermaidFenceKey;

/// 同时保留的围栏偏移上限；超出时先丢弃其他会话，仍满则整体清空。
/// 偏移只是阅读位置，丢弃后重新打开回到最左列，不影响图内容。
const MAX_ENTRIES: usize = 128;

/// 重排后的偏移处理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OffsetPolicy {
    /// 保留阅读列，只按新上界 clamp（mermaid-text）。
    Keep,
    /// 请求列宽变化时归零（limu 可能换向）。
    ResetOnReflow,
}

#[derive(Debug, Clone, Copy)]
struct Stored {
    offset: usize,
    /// 上次读取/写入时的请求列宽，用于识别重排世代。
    layout_width: usize,
}

fn offsets() -> &'static Mutex<HashMap<MermaidFenceKey, Stored>> {
    static OFFSETS: OnceLock<Mutex<HashMap<MermaidFenceKey, Stored>>> = OnceLock::new();
    OFFSETS.get_or_init(|| Mutex::new(HashMap::new()))
}

static REVISION: AtomicU64 = AtomicU64::new(0);

/// 偏移版本；`message_revision_for_vm` 把它并入消息版本，驱动行缓存重算。
#[must_use]
pub(crate) fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

fn bump() {
    REVISION.fetch_add(1, Ordering::Relaxed);
}

fn entry<'a>(
    map: &'a mut HashMap<MermaidFenceKey, Stored>,
    key: &MermaidFenceKey,
) -> &'a mut Stored {
    if !map.contains_key(key) {
        if map.len() >= MAX_ENTRIES {
            let session = key.message.session_id.clone();
            map.retain(|existing, _| existing.message.session_id == session);
            if map.len() >= MAX_ENTRIES {
                map.clear();
            }
        }
        map.insert(
            key.clone(),
            Stored {
                offset: 0,
                layout_width: 0,
            },
        );
    }
    map.get_mut(key)
        .expect("the entry was inserted above when the key was absent")
}

/// 本帧生效的偏移：clamp 到当前最大值；帧整体可见时归零。
///
/// 渲染路径读取，不递增版本——命中退化的偏移直接按本帧值绘制，不会自激。
#[must_use]
pub(crate) fn offset_for(
    key: &MermaidFenceKey,
    viewport: usize,
    content: usize,
    layout_width: usize,
    policy: OffsetPolicy,
) -> usize {
    let mut map = offsets().lock();
    if content <= viewport {
        // 图整体可见：清掉旧列，之后变宽从最左列重新开始。
        if let Some(stored) = map.get_mut(key) {
            stored.offset = 0;
            stored.layout_width = layout_width;
        }
        return 0;
    }
    let stored = entry(&mut map, key);
    if policy == OffsetPolicy::ResetOnReflow && stored.layout_width != layout_width {
        stored.offset = 0;
    }
    stored.layout_width = layout_width;
    stored.offset = stored.offset.min(content.saturating_sub(viewport));
    stored.offset
}

/// 写入绝对偏移（拖拽/轨道点击）；返回是否真的改变了展示位置。
pub(crate) fn set_offset(
    key: &MermaidFenceKey,
    offset: usize,
    viewport: usize,
    content: usize,
    layout_width: usize,
    policy: OffsetPolicy,
) -> bool {
    let max_offset = content.saturating_sub(viewport);
    let next = offset.min(max_offset);
    let mut map = offsets().lock();
    if max_offset == 0 {
        if let Some(stored) = map.get_mut(key) {
            stored.layout_width = layout_width;
            let changed = stored.offset != 0;
            stored.offset = 0;
            if changed {
                bump();
            }
            return changed;
        }
        return false;
    }
    let stored = entry(&mut map, key);
    if policy == OffsetPolicy::ResetOnReflow && stored.layout_width != layout_width {
        stored.offset = 0;
    }
    stored.layout_width = layout_width;
    let changed = stored.offset != next;
    stored.offset = next;
    if changed {
        bump();
    }
    changed
}

/// 相对滚动（滚轮/方向键）；`delta` 以列为单位，两端 clamp。
pub(crate) fn scroll_by(
    key: &MermaidFenceKey,
    delta: i32,
    viewport: usize,
    content: usize,
    layout_width: usize,
    policy: OffsetPolicy,
) -> bool {
    let current = offset_for(key, viewport, content, layout_width, policy);
    let next = bounded_offset(current, delta, content.saturating_sub(viewport));
    set_offset(key, next, viewport, content, layout_width, policy)
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    offsets().lock().clear();
    REVISION.store(0, Ordering::Relaxed);
}

#[cfg(test)]
#[path = "hscroll_test.rs"]
mod tests;
