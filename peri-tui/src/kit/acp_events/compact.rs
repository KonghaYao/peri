//! Compact event handlers — CompactScheduled, CompactStarted, CompactEnded,
//! CompactCompleted.
//!
//! The background summary lifecycle is represented in the message stream by a
//! transient system note ("Compressing context…"). It is keyed by a stable
//! marker hash rather than the localized text so replacement/removal also works
//! after locale switches or once the note has been archived into `committed`
//! across a turn boundary.

use super::{BridgeState, SessionPhase};

use crate::i18n;
use crate::kit::tui_render_unit::{TuiNoteLevel, TuiRenderUnit, TuiSystemNote};
use fluent_bundle::FluentValue;
use std::sync::OnceLock;

/// Stable identity of the transient compacting note (not its display text).
fn compacting_note_hash() -> u64 {
    static HASH: OnceLock<u64> = OnceLock::new();
    *HASH.get_or_init(|| crate::kit::tui_render_unit::tui_hash_str("\0peri/compact/compressing"))
}

/// Sentinel identity for a dismissed compacting note whose slot cannot be removed
/// because a persistent display range owns it. Publication filters these out.
fn hidden_compacting_note_hash() -> u64 {
    static HASH: OnceLock<u64> = OnceLock::new();
    *HASH.get_or_init(|| {
        crate::kit::tui_render_unit::tui_hash_str("\0peri/compact/compressing/hidden")
    })
}

pub(super) fn is_hidden_compacting_note(unit: &TuiRenderUnit) -> bool {
    matches!(
        unit,
        TuiRenderUnit::TuiSystemNote(note) if note.content_hash == hidden_compacting_note_hash()
    )
}

fn compacting_note_text() -> String {
    i18n::tr("app-compact-compressing")
}

fn has_compacting_note(state: &BridgeState) -> bool {
    let hash = compacting_note_hash();
    // Dismissed rows carry `hidden_compacting_note_hash`, so the committed scan
    // only matches the active compacting event generation.
    state.current_turn.has_system_note_by_hash(hash)
        || state.committed.iter().any(
            |unit| matches!(unit, TuiRenderUnit::TuiSystemNote(note) if note.content_hash == hash),
        )
}

/// Ensure the compacting row is present in the current turn. Returns whether
/// a new note was inserted.
pub(super) fn push_compacting_note(state: &mut BridgeState) -> bool {
    if has_compacting_note(state) {
        return false;
    }
    state.current_turn.push_standalone_system_note(
        compacting_note_text(),
        TuiNoteLevel::Info,
        compacting_note_hash(),
    );
    true
}

pub(super) fn handle_compact_scheduled(state: &mut BridgeState, strategy: &str) {
    tracing::info!(%strategy, "bridge: CompactScheduled");
    if push_compacting_note(state) {
        state.publish_barrier();
        super::render::push_acp_state(state);
    }
}

pub(super) fn handle_compact_started(state: &mut BridgeState) {
    tracing::info!("bridge: CompactStarted");
    state.phase = SessionPhase::PromptRunning;
    super::render::push_acp_state(state);
}

pub(super) fn handle_compact_ended(state: &mut BridgeState, strategy: &str, outcome: &str) {
    tracing::info!(%strategy, %outcome, "bridge: CompactEnded");
    if clear_compacting_note(state) {
        state.publish_barrier();
        super::render::push_acp_state(state);
    }
}

/// Remove the transient compacting row from the live turn or committed history.
pub(super) fn clear_compacting_note(state: &mut BridgeState) -> bool {
    let hash = compacting_note_hash();
    let mut removed = state.current_turn.remove_system_note_by_hash(hash);

    let slots: Vec<usize> = state
        .committed
        .iter()
        .enumerate()
        .filter_map(|(slot, unit)| match unit {
            TuiRenderUnit::TuiSystemNote(note) if note.content_hash == hash => Some(slot),
            _ => None,
        })
        .collect();
    if slots.is_empty() {
        return removed;
    }
    // 关闭窗口时 legacy 分页区间占用的槽位属于页面条目，不能单独移除。
    let legacy_ranges = (!state.window.is_enabled())
        .then(crate::kit::history_paging::legacy_slot_ranges)
        .unwrap_or_default();
    let in_legacy_span = |slot: usize| {
        legacy_ranges
            .iter()
            .any(|(start, len)| slot >= *start && slot < start.saturating_add(*len))
    };
    let mut committed_changed = false;
    for slot in slots.into_iter().rev() {
        if in_legacy_span(slot) || !state.window.remove_unmapped_display_slot(slot) {
            // The slot is owned by a persistent display range; removing it would
            // desynchronize the ledger. Hide the row from publication instead so the
            // active hash disappears and later compactions can show their own row.
            state.committed.set(
                slot,
                TuiRenderUnit::TuiSystemNote(TuiSystemNote {
                    text: String::new(),
                    level: TuiNoteLevel::Info,
                    content_hash: hidden_compacting_note_hash(),
                    standalone: false,
                }),
            );
            committed_changed = true;
            removed = true;
            continue;
        }
        state.committed.remove(slot);
        committed_changed = true;
        if !state.window.is_enabled() {
            crate::kit::history_paging::shift_spans_after_slot_removal(slot);
        }
        removed = true;
    }
    if committed_changed {
        state.folded_history.invalidate();
        super::render::invalidate_structural_caches();
        if state.window.is_enabled() {
            crate::kit::history_paging::sync_spans_from_window(&state.window);
        }
        crate::kit::atoms::FOCUSED_ENTRY.set(None);
        let epoch = crate::kit::atoms::STRUCTURAL_EPOCH.get().saturating_add(1);
        crate::kit::atoms::STRUCTURAL_EPOCH.set(epoch);
    }
    removed
}

pub(super) fn is_compacting_note_only(turn: &crate::kit::acp_types::CurrentTurn) -> bool {
    turn.is_empty_or_only_system_note(compacting_note_hash())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_compact_completed(
    state: &mut BridgeState,
    summary: &str,
    trigger: &str,
    strategy: &str,
    affected_count: usize,
    estimated_tokens_saved: u64,
    estimated_tokens_after: u64,
    file_count: usize,
    skill_count: usize,
) {
    tracing::info!(
        summary_len = summary.len(),
        %trigger,
        %strategy,
        affected_count,
        estimated_tokens_saved,
        estimated_tokens_after,
        file_count,
        skill_count,
        "bridge: CompactCompleted"
    );
    if trigger == "manual" {
        state.compact_just_completed = true;
    }

    // 压缩完成后立即按压缩后估算刷新状态栏上下文占用，不等下一轮 Act 的 StateSnapshotMeta。
    // 完成提示展示的是同一份状态前后百分比，与 composer 状态栏口径一致；任一侧未知则省略。
    let usage_before = crate::kit::context_usage::current_usage();
    let usage_updated = crate::kit::context_usage::apply_compact_estimate(
        estimated_tokens_after,
        estimated_tokens_saved,
    );
    let usage_after = crate::kit::context_usage::current_usage();
    let usage_transition = if usage_updated {
        crate::kit::context_usage::usage_transition(usage_before, usage_after)
    } else {
        None
    };

    // 完成事件替换压缩中行；若旧端未发 CompactScheduled，清理是 no-op。
    clear_compacting_note(state);

    // 旧 Full 事件保留原展示：未测量收益，不显示数值 0。
    let (type_key, measured_saving) = match strategy {
        "async" => ("app-note-compact-type-async", true),
        "micro" => ("app-note-compact-type-micro", true),
        "smart" => ("app-note-compact-type-smart", true),
        "full" => ("app-note-compact-type-full", false),
        // 未知或空策略来自历史事件，不能冒充 Full。
        _ => ("app-note-compact-type-legacy", false),
    };
    let detail_key = match (measured_saving, usage_transition.is_some()) {
        (true, true) => "app-note-compact-detail-usage",
        (true, false) => "app-note-compact-detail",
        (false, true) => "app-note-compact-detail-full-usage",
        (false, false) => "app-note-compact-detail-full",
    };
    let compact_type = i18n::tr(type_key);
    let mut detail_args = vec![
        (
            "messages".to_string(),
            FluentValue::from(affected_count as u64),
        ),
        (
            "tokens".to_string(),
            FluentValue::from(estimated_tokens_saved),
        ),
        ("files".to_string(), FluentValue::from(file_count as u64)),
        ("skills".to_string(), FluentValue::from(skill_count as u64)),
    ];
    if let Some((before, after)) = usage_transition {
        detail_args.push(("before".to_string(), FluentValue::from(before)));
        detail_args.push(("after".to_string(), FluentValue::from(after)));
    }
    let detail = i18n::tr_args(detail_key, &detail_args);
    let summary_display: String = summary.chars().take(60).collect();
    let text = if summary_display.is_empty() {
        i18n::tr_args(
            "app-note-compact-completed",
            &[
                ("detail".into(), FluentValue::from(detail.as_str())),
                ("type".into(), FluentValue::from(compact_type.as_str())),
            ],
        )
    } else {
        i18n::tr_args(
            "app-note-compact-completed-summary",
            &[
                ("detail".into(), FluentValue::from(detail.as_str())),
                (
                    "summary".into(),
                    FluentValue::from(summary_display.as_str()),
                ),
                ("type".into(), FluentValue::from(compact_type.as_str())),
            ],
        )
    };
    if trigger == "manual" {
        crate::kit::atoms::PENDING_COMPACT_NOTE.set(Some(text.clone()));
    }
    state.inject_standalone_system_note(text, TuiNoteLevel::Info);
}
