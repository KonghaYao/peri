//! Mermaid 边生成边预览：可信中间帧、闭合定稿与视口调度。
//!
//! 语句确认、字符图排版、语义概览与预览状态机由 `peri-tui-components::mermaid`
//! 持有；本模块只保留消息区展示、详情面板、后台线程与全局状态接线。

mod detail;
mod display;
mod full;
mod hscroll;
mod store;

pub(crate) use peri_tui_components::mermaid::{engine, overview, preview};

pub(crate) use detail::{
    DetailMode, MERMAID_DETAIL, MermaidDetail, close_detail_and_restore, copy_to_clipboard,
    next_action, open_detail, view_lines,
};
pub(crate) use full::{
    FullState, MERMAID_FULL, invalidate as invalidate_full, request as request_full,
};
#[cfg(test)]
pub(crate) use full::{drain_full_jobs_now, state as full_state};

use ratatui_kit::prelude::Atom as AtomStatic;

use crate::kit::markdown::{MermaidFenceKey, MermaidMessageIdentity};

/// Each mounted transcript retains its own keyboard focus while another surface is open.
#[derive(Default)]
struct ActionSelection {
    message: Option<MermaidFenceKey>,
    detail: Option<MermaidFenceKey>,
}

impl ActionSelection {
    fn for_message(&self, identity: &MermaidMessageIdentity) -> Option<&MermaidFenceKey> {
        [self.message.as_ref(), self.detail.as_ref()]
            .into_iter()
            .flatten()
            .find(|key| &key.message == identity)
    }
}

static SELECTED_ACTIONS: AtomStatic<ActionSelection> = AtomStatic::new(ActionSelection::default);

pub(crate) fn select_action(key: Option<MermaidFenceKey>) {
    SELECTED_ACTIONS.state().write().message = key;
}

pub(crate) fn select_detail_action(key: Option<MermaidFenceKey>) {
    SELECTED_ACTIONS.state().write().detail = key;
}

pub(crate) fn clear_actions() {
    *SELECTED_ACTIONS.state().write() = ActionSelection::default();
}

#[must_use]
pub(crate) fn action_selected(key: &MermaidFenceKey) -> bool {
    SELECTED_ACTIONS.state().read().for_message(&key.message) == Some(key)
}

pub(crate) use display::{
    FenceSpan, PreviewScope, display_lines, display_lines_peek, vm_might_have_mermaid,
};
#[cfg(test)]
pub(crate) use hscroll::offset_for as h_offset_for;
pub(crate) use hscroll::{OffsetPolicy, scroll_by as scroll_h, set_offset as set_h};
#[cfg(test)]
pub(crate) use store::{drain_preview_jobs_now, reset_for_test};
pub(crate) use store::{evict_geometry_to, init_preview_worker, policy, retract_unseen};
#[cfg(test)]
pub(crate) use store::{layout_count, retained_geometry_bytes};

/// 消息级预览版本；`None` 表示该 VM 不含 Mermaid 围栏。
#[must_use]
pub(crate) fn message_revision_for_vm(
    session: &str,
    vm: &crate::kit::tui_render_unit::TuiRenderUnit,
) -> Option<u64> {
    let crate::kit::tui_render_unit::TuiRenderUnit::TuiAssistantBubble(bubble) = vm else {
        return None;
    };
    if !vm_might_have_mermaid(vm) {
        return None;
    }
    let scope = PreviewScope::for_bubble(
        session,
        bubble.message_id.as_deref(),
        bubble.started_at,
        bubble.content_hash,
    );
    let identity = scope.message_identity();
    let store_revision = store::message_revision(&identity);
    let selection = SELECTED_ACTIONS
        .state()
        .read()
        .for_message(&identity)
        .map_or(0, |key| (key.open_start as u64).wrapping_add(1));
    Some(
        store_revision
            .wrapping_mul(31)
            .wrapping_add(selection)
            .wrapping_mul(31)
            .wrapping_add(hscroll::revision()),
    )
}

/// 测试专用：把后台状态机切到生产默认（limu-ascii 能画的图型走 limu）。
///
/// 与 [`store::reset_for_test`] 的默认一致；保留显式入口，让需要 limu 帧的用例
/// 不依赖「reset 恰好等于 limu」这一事实。
#[cfg(test)]
pub(crate) fn select_limu_policy_for_test() {
    use peri_tui_components::mermaid::engine::EnginePolicy;

    store::set_policy_for_test(EnginePolicy::defaults());
}

/// 测试专用：显式选择全 mermaid-text（旧路径对照 / 基线断言）。
#[cfg(test)]
pub(crate) fn select_mermaid_text_policy_for_test() {
    use peri_tui_components::mermaid::engine::EnginePolicy;

    store::set_policy_for_test(EnginePolicy::mermaid_text_only());
}

/// 可见围栏调度：只对与视口相交的围栏发起排版。
pub(crate) fn observe_span(span: &FenceSpan) {
    let _ = store::observe(span.key.clone(), &span.fence, span.width, span.frozen);
}

/// 第 4 部分（概览/详情）的展示模式接口：此处只声明选择口径，避免把
/// 「视口高度只影响展示、不影响几何」的约定散落在调用方。
#[allow(dead_code)] // 第 4 部分接入概览渲染时消费。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiagramPresentation {
    Inline,
    Overview,
}

#[allow(dead_code)] // 第 4 部分接入概览渲染时消费。
impl DiagramPresentation {
    /// 图行数不超过视口正文行数时内联，否则交给概览。当前消息区只实现内联，
    /// 概览渲染由第 4 部分接入。
    #[must_use]
    pub(crate) fn for_rows(diagram_rows: usize, viewport_rows: usize) -> Self {
        if viewport_rows > 0 && diagram_rows > viewport_rows {
            Self::Overview
        } else {
            Self::Inline
        }
    }
}
