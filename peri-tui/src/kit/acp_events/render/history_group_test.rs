use super::TuiRenderUnit;

#[test]
#[serial_test::serial]
fn history_page_rebuilt_process_group_before_todo_keeps_live_working_state() {
    use crate::kit::tui_render_unit::{TuiNoteLevel, TuiSystemNote, TuiTodoSummary};
    crate::kit::atoms::init_atoms();
    super::reset_body_gap_group_cache();
    let note = |n| {
        TuiRenderUnit::TuiSystemNote(TuiSystemNote {
            text: format!("note {n}"),
            level: TuiNoteLevel::Info,
            content_hash: n,
        })
    };
    let raw = im::vector![
        note(1),
        TuiRenderUnit::TuiTodoSummary(TuiTodoSummary::new("tasks".into()))
    ];
    let mut first = raw.clone();
    super::group_body_gaps(
        &mut first,
        &Default::default(),
        &Default::default(),
        true,
        None,
    );
    let mut page = raw;
    page.push_front(note(2));
    super::group_body_gaps(
        &mut page,
        &Default::default(),
        &Default::default(),
        true,
        None,
    );
    assert!(
        matches!(&page[0], TuiRenderUnit::TuiCollapsedGroup(group) if group.is_working && group.count == 2)
    );
    super::reset_body_gap_group_cache();
}

#[test]
#[serial_test::serial]
fn history_page_large_divider_prefix_reuses_group_input_without_retaining_old_messages() {
    use crate::kit::acp_events::{SessionPhase, fold::FoldedHistory};
    use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiUserBubble};
    use std::sync::Arc;
    let mut state = FoldedHistory::default();
    let mut source: im::Vector<TuiRenderUnit> = (0..1200)
        .map(|i| {
            TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(format!("{i}:{}", "x".repeat(6000))))
        })
        .collect();
    let sentinel = Arc::new(TuiAssistantBubble {
        text: "sentinel".into(),
        reasoning: None,
        message_id: Some("sentinel".into()),
        started_at: None,
        duration_ms: None,
        content_hash: 104,
    });
    let sentinel_weak = Arc::downgrade(&sentinel);
    source.push_back(TuiRenderUnit::TuiAssistantBubble(sentinel));
    crate::kit::atoms::init_atoms();
    super::reset_body_gap_group_cache();
    let publish = |state: &mut FoldedHistory, source: &im::Vector<TuiRenderUnit>| {
        let raw = state.project(source, SessionPhase::Idle, &Default::default());
        let (mut input, metadata) = super::decorated_history(&raw, state);
        let snapshot = input.clone();
        super::group_body_gaps(
            &mut input,
            &Default::default(),
            &Default::default(),
            false,
            Some(metadata),
        );
        snapshot
    };
    let first = publish(&mut state, &source);
    source.push_front(TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(
        "earlier".into(),
    )));
    let next = publish(&mut state, &source);
    assert_eq!(next.len(), first.len() + 2);
    assert!(
        std::ptr::eq(&first[999], &next[1001]),
        "a page larger than the former 6 MiB cutoff must share the actual decorated input"
    );
    let mut cold = source.clone();
    super::insert_turn_dividers(&mut cold, 0, false);
    assert_eq!(next, cold);
    drop((first, next, cold));
    state.invalidate();
    source.clear();
    assert!(
        sentinel_weak.upgrade().is_some(),
        "current grouping owns the last published input"
    );
    super::invalidate_structural_caches();
    assert!(
        sentinel_weak.upgrade().is_none(),
        "the divider marker must not keep released raw or decorated rows alive"
    );
}

#[test]
#[serial_test::serial]
fn incremental_child_matches_cold_chat_across_group_growth_and_stop() {
    use crate::kit::acp_events::{SessionPhase, fold::apply_fold_pass};
    use crate::kit::tui_render_unit::{
        EntryStatus, FoldKey, FoldState, TuiSubAgentGroup, TuiSystemReminder, TuiUserBubble,
    };
    crate::kit::atoms::init_atoms();
    let reminder = TuiSystemReminder::legacy("one".into());
    let member = FoldKey::SystemReminder(reminder.reminder_id);
    let mut child = TuiSubAgentGroup::new(
        "run".into(),
        "agent".into(),
        "coder".into(),
        im::vector![TuiRenderUnit::TuiSystemReminder(reminder)],
        false,
        EntryStatus::Running,
        false,
        None,
    );
    let mut projection = super::DetailProjection::default();
    let mut items = im::Vector::new();
    let mut folds = std::collections::HashMap::new();
    for step in 0..7 {
        let mut dirty = None;
        match step {
            1 => {
                folds.insert(FoldKey::of(&items[0]).unwrap(), FoldState::Expanded);
                folds.insert(member.clone(), FoldState::Expanded);
                dirty = Some(0);
            }
            2 | 4 => child
                .view_models
                .push_back(TuiRenderUnit::TuiSystemReminder(TuiSystemReminder::legacy(
                    format!("step {step}"),
                ))),
            3 => child
                .view_models
                .push_back(TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(
                    "boundary".into(),
                ))),
            5 => child.is_running = false,
            6 => child.view_models.clear(),
            _ => {}
        }
        let mut expected = child.view_models.clone();
        let phase = if child.is_running {
            SessionPhase::PromptRunning
        } else {
            SessionPhase::Idle
        };
        apply_fold_pass(&mut expected, phase, &folds);
        super::reset_body_gap_group_cache();
        super::group_body_gaps(
            &mut expected,
            &folds,
            &Default::default(),
            child.is_running,
            None,
        );
        let previous = items.clone();
        let (stable, _) = projection.update(&child, 0, dirty, &mut folds, &mut items);
        assert_eq!(items, expected, "projection diverged at step {step}");
        assert_eq!(
            stable,
            crate::kit::tui_render_unit::common_render_prefix(&previous, &expected)
        );
        if (1..6).contains(&step) {
            assert_eq!(folds.get(&member), Some(&FoldState::Expanded));
        }
    }
    assert!(
        folds.is_empty(),
        "eviction must release group and member overrides"
    );
    super::reset_body_gap_group_cache();
}
