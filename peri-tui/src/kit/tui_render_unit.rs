//! TuiRenderUnit —— TUI 内部渲染单元类型，不共享给 ACP 层。

// ---------------------------------------------------------------------------
// PartialEq 辅助宏——跳过 content_hash 字段
// ---------------------------------------------------------------------------

/// Implement `PartialEq` for a struct, comparing only the listed fields
/// (excluding `content_hash`).
macro_rules! tui_impl_partial_eq {
    ($ty:ty: $($field:ident),+ $(,)?) => {
        impl PartialEq for $ty {
            fn eq(&self, other: &Self) -> bool {
                $(self.$field == other.$field)&&+
            }
        }
    };
}

mod bubble;
mod diff;
mod fold;
mod group;
mod hash;
mod history_overlap;
mod interaction;
mod reminder;
mod tool_card;
mod unit;

pub use bubble::{
    TuiAssistantBubble, TuiReasoningBlock, TuiUserBubble, UserAttachment, user_attachment_name,
};
pub(crate) use bubble::{is_local_message_id, next_local_message_id};
pub use diff::{TuiDiffBlock, TuiHunk, TuiHunkLine, TuiHunkLineKind, diff_change_counts};
pub use fold::{
    EntryStatus, FoldKey, FoldState, FoldTarget, FoldToggle, entry_status_code, fold_for_status,
    fold_for_unkeyed_reasoning, fold_state_code, fold_state_of, toggle_fold,
};
pub(crate) use group::{SubAgentProjection, find_subagent_group_in_view_models, visit_subagents};
pub use group::{
    TuiCollapsedGroup, TuiDivider, TuiNoteLevel, TuiSubAgentGroup, TuiSystemNote, TuiTodoSummary,
};
pub use hash::{tui_hash_combine, tui_hash_roll, tui_hash_roll_update, tui_hash_str};
pub(crate) use history_overlap::{
    HistoryOverlap, common_render_prefix, history_overlap, prepend_units, prepended_len,
    same_render_unit,
};
pub use interaction::{InteractionKind, TuiAskUserBlock, TuiAskUserItem, interaction_kind_code};
pub(crate) use reminder::DisplayTrusted;
pub use reminder::{ReminderInfo, ReminderRelay, ReminderType, TuiSystemReminder, detect_reminder};
pub use tool_card::{
    TuiShellPresentation, TuiSkillPresentation, TuiTodoChange, TuiTodoChangeKind, TuiTodoItem,
    TuiTodoPresentation, TuiTodoStatus, TuiToolCard, TuiToolPresentation,
};
pub use unit::TuiRenderUnit;
#[cfg(test)]
pub(crate) use unit::flatten_units;

#[cfg(test)]
use crate::i18n;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "tui_render_unit_test.rs"]
mod tests;
