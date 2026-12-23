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

#[test]
fn insert_turn_dividers_places_one_rule_between_adjacent_assistants() {
    use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiUserBubble};
    use std::sync::Arc;
    let user = |text: &str| TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.into()));
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let divider = |vm: &TuiRenderUnit| matches!(vm, TuiRenderUnit::TuiDivider(d) if d.label.is_none() && d.content_hash == 0);
    let assistant = |vm: &TuiRenderUnit| matches!(vm, TuiRenderUnit::TuiAssistantBubble(_));

    let mut items = im::vector![
        user("q1"),
        answer("a1"),
        answer("a2"),
        user("q2"),
        answer("a3"),
        answer("a4")
    ];
    assert!(super::insert_turn_dividers(&mut items, 0, false));
    assert_eq!(items.len(), 9);
    assert!(matches!(&items[0], TuiRenderUnit::TuiUserBubble(_)));
    assert!(assistant(&items[1]));
    assert!(divider(&items[2]));
    assert!(assistant(&items[3]));
    assert!(divider(&items[4]));
    assert!(matches!(&items[5], TuiRenderUnit::TuiUserBubble(_)));
    assert!(assistant(&items[6]));
    assert!(divider(&items[7]));
    assert!(assistant(&items[8]));

    // An existing assistant separator or user follow-up never gets a second rule.
    let mut separated = im::vector![
        user("q1"),
        answer("a1"),
        TuiRenderUnit::TuiDivider(crate::kit::tui_render_unit::TuiDivider {
            label: None,
            content_hash: 0,
        }),
        answer("a2")
    ];
    let before = separated.clone();
    assert!(super::insert_turn_dividers(&mut separated, 0, false));
    assert_eq!(separated, before);
    let mut prompt_separated = im::vector![
        user("q1"),
        answer("a1"),
        TuiRenderUnit::unlabeled_divider(),
        user("q2"),
        answer("a2")
    ];
    let before = prompt_separated.clone();
    assert!(super::insert_turn_dividers(&mut prompt_separated, 0, false));
    assert_eq!(prompt_separated, before);
}

#[test]
fn insert_turn_dividers_handles_reply_edges_and_active_seams() {
    use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiUserBubble};
    use std::sync::Arc;
    let user = |text: &str| TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.into()));
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let divider = |vm: &TuiRenderUnit| matches!(vm, TuiRenderUnit::TuiDivider(_));
    let assistant = |vm: &TuiRenderUnit| matches!(vm, TuiRenderUnit::TuiAssistantBubble(_));

    let mut empty = im::Vector::new();
    assert!(!super::insert_turn_dividers(&mut empty, 0, false));
    assert!(empty.is_empty());

    let mut single = im::vector![answer("only")];
    assert!(!super::insert_turn_dividers(&mut single, 0, false));
    assert_eq!(single.len(), 1);

    let mut pair = im::vector![answer("first"), answer("second")];
    assert!(!super::insert_turn_dividers(&mut pair, 0, false));
    assert_eq!(pair.len(), 3);
    assert!(assistant(&pair[0]) && divider(&pair[1]) && assistant(&pair[2]));

    let mut reply_seam = im::vector![user("q1"), answer("a1"), answer("a2")];
    assert!(super::insert_turn_dividers(&mut reply_seam, 2, true));
    assert_eq!(reply_seam.len(), 4);
    assert!(assistant(&reply_seam[1]) && divider(&reply_seam[2]) && assistant(&reply_seam[3]));

    let mut prompt_seam = im::vector![user("q1"), user("q2")];
    assert!(super::insert_turn_dividers(&mut prompt_seam, 1, true));
    assert_eq!(prompt_seam.len(), 3);
    assert!(matches!(&prompt_seam[1], TuiRenderUnit::TuiDivider(d) if d.label.is_none()));
}

#[test]
#[serial_test::serial]
fn prepended_assistant_history_keeps_cross_seam_divider_equal_to_cold() {
    use crate::kit::acp_events::{SessionPhase, fold::FoldedHistory};
    use crate::kit::tui_render_unit::TuiAssistantBubble;
    use std::sync::Arc;
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let mut state = FoldedHistory::default();
    let mut source = im::vector![answer("older")];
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
    assert_eq!(first.len(), 1);
    source.push_front(answer("newer"));
    let next = publish(&mut state, &source);
    assert_eq!(next.len(), 3);
    assert!(matches!(&next[0], TuiRenderUnit::TuiAssistantBubble(b) if b.text == "newer"));
    assert!(
        matches!(&next[1], TuiRenderUnit::TuiDivider(d) if d.label.is_none() && d.content_hash == 0)
    );
    assert!(matches!(&next[2], TuiRenderUnit::TuiAssistantBubble(b) if b.text == "older"));
    let mut cold = source.clone();
    super::insert_turn_dividers(&mut cold, 0, false);
    assert_eq!(next, cold);
    super::reset_body_gap_group_cache();
}

#[test]
#[serial_test::serial]
fn todo_summary_replaces_reply_separator_before_trailing_answer() {
    use crate::kit::acp_events::SessionPhase;
    use crate::kit::message_area::{TodoItem, TodoStatus};
    use crate::kit::tui_render_unit::TuiAssistantBubble;
    use std::sync::Arc;
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let assistant = |vm: &TuiRenderUnit| matches!(vm, TuiRenderUnit::TuiAssistantBubble(_));
    let old_todos = crate::kit::atoms::TODO_ITEMS.state().read().clone();
    *crate::kit::atoms::TODO_ITEMS.state().write() = vec![TodoItem {
        status: TodoStatus::InProgress,
        content: "task".into(),
    }];
    let mut items = im::vector![answer("first"), answer("second")];
    super::insert_turn_dividers(&mut items, 0, false);
    assert!(matches!(&items[1], TuiRenderUnit::TuiDivider(_)));
    let inserted = super::insert_todo_summary(&mut items, SessionPhase::PromptRunning);
    *crate::kit::atoms::TODO_ITEMS.state().write() = old_todos;
    assert_eq!(inserted, Some(1));
    assert_eq!(items.len(), 3);
    assert!(assistant(&items[0]));
    assert!(matches!(&items[1], TuiRenderUnit::TuiTodoSummary(_)));
    assert!(assistant(&items[2]));
}

#[test]
fn insert_turn_dividers_requires_body_text_on_both_neighbors() {
    use crate::kit::tui_render_unit::{
        EntryStatus, FoldState, TuiAssistantBubble, TuiReasoningBlock,
    };
    use std::sync::Arc;
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let reasoning_only = || {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: String::new(),
            reasoning: Some(TuiReasoningBlock {
                text: "thinking".into(),
                fold: FoldState::Collapsed,
                status: EntryStatus::Completed,
                is_running: false,
                started_at: None,
                duration_ms: None,
            }),
            message_id: Some("m1".into()),
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };

    for mut items in [
        im::vector![answer("a1"), reasoning_only(), answer("a2")],
        im::vector![reasoning_only(), answer("a2")],
        im::vector![answer("a1"), reasoning_only()],
        im::vector![reasoning_only(), reasoning_only()],
    ] {
        let before = items.clone();
        super::insert_turn_dividers(&mut items, 0, false);
        assert_eq!(items, before, "不含实际正文的助手气泡不得形成回复分隔线");
    }

    let mut items = im::vector![answer("a1"), answer("a2")];
    super::insert_turn_dividers(&mut items, 0, false);
    assert_eq!(items.len(), 3);
    assert!(matches!(&items[1], TuiRenderUnit::TuiDivider(d) if d.label.is_none()));
}

#[test]
#[serial_test::serial]
fn prepended_history_does_not_separate_reasoning_only_from_cross_seam_body() {
    use crate::kit::acp_events::{SessionPhase, fold::FoldedHistory};
    use crate::kit::tui_render_unit::{
        EntryStatus, FoldState, TuiAssistantBubble, TuiReasoningBlock,
    };
    use std::sync::Arc;
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let reasoning_only = || {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: String::new(),
            reasoning: Some(TuiReasoningBlock {
                text: "thinking".into(),
                fold: FoldState::Collapsed,
                status: EntryStatus::Completed,
                is_running: false,
                started_at: None,
                duration_ms: None,
            }),
            message_id: Some("m1".into()),
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let mut state = FoldedHistory::default();
    let mut source = im::vector![reasoning_only(), answer("same message body")];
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
    assert_eq!(first.len(), 2);
    source.push_front(answer("older answer"));
    let next = publish(&mut state, &source);
    assert!(
        next.iter()
            .all(|unit| !matches!(unit, TuiRenderUnit::TuiDivider(_))),
        "跨页缝的 reasoning-only 与正文之间不得补分隔线：{next:?}"
    );
    let mut cold = source.clone();
    super::insert_turn_dividers(&mut cold, 0, false);
    assert_eq!(next, cold);

    // 反向跨缝：已有新页从正文开始，前插的旧页以同一消息的 reasoning-only 结尾。
    let mut reverse_state = FoldedHistory::default();
    let mut reverse_source = im::vector![answer("same message body")];
    assert_eq!(publish(&mut reverse_state, &reverse_source).len(), 1);
    reverse_source.push_front(reasoning_only());
    let reverse_next = publish(&mut reverse_state, &reverse_source);
    assert!(
        reverse_next
            .iter()
            .all(|unit| !matches!(unit, TuiRenderUnit::TuiDivider(_))),
        "旧页 reasoning-only 与新页正文之间不得补分隔线：{reverse_next:?}"
    );
    let mut reverse_cold = reverse_source.clone();
    super::insert_turn_dividers(&mut reverse_cold, 0, false);
    assert_eq!(reverse_next, reverse_cold);
    super::reset_body_gap_group_cache();
}

#[test]
#[serial_test::serial]
fn prepended_prompt_history_combines_reply_and_turn_seams_equal_to_cold() {
    use crate::kit::acp_events::{SessionPhase, fold::FoldedHistory};
    use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiUserBubble};
    use std::sync::Arc;
    let user = |text: &str| TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.into()));
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let mut state = FoldedHistory::default();
    let mut source = im::vector![answer("old"), user("q1"), answer("a1")];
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
    assert_eq!(first.len(), 3);
    source.push_front(answer("a0"));
    source.push_front(user("q0"));
    let next = publish(&mut state, &source);
    let mut cold = source.clone();
    super::insert_turn_dividers(&mut cold, 0, false);
    assert_eq!(next, cold);
    assert_eq!(next.len(), 7);
    assert!(matches!(&next[2], TuiRenderUnit::TuiDivider(d) if d.label.is_none()));
    assert!(matches!(&next[4], TuiRenderUnit::TuiDivider(d) if d.label.is_none()));
    super::reset_body_gap_group_cache();
}

#[test]
fn insert_quest_dividers_separates_every_adjacent_post_once_without_edges() {
    use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiUserBubble};
    use std::sync::Arc;
    let user = |text: &str| TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.into()));
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let divider = |vm: &TuiRenderUnit| matches!(vm, TuiRenderUnit::TuiDivider(d) if d.label.is_none() && d.content_hash == 0);
    let kinds = |items: &im::Vector<TuiRenderUnit>| {
        items
            .iter()
            .map(|unit| match unit {
                TuiRenderUnit::TuiUserBubble(_) => "P",
                TuiRenderUnit::TuiAssistantBubble(_) => "A",
                TuiRenderUnit::TuiDivider(_) => "D",
                _ => "?",
            })
            .collect::<String>()
    };

    // The synthetic title prompt at slot 0 is not a post: no leading rule.
    let mut single = im::vector![user("title"), answer("a1")];
    let before = single.clone();
    super::insert_quest_dividers(&mut single, 1);
    assert_eq!(single, before);
    assert_eq!(kinds(&single), "PA");

    // A follow-up as the first rendered post gets no leading rule.
    let mut follow_up_first = im::vector![user("title"), user("follow up"), answer("a1")];
    super::insert_quest_dividers(&mut follow_up_first, 1);
    assert_eq!(kinds(&follow_up_first), "PPDA");
    assert!(divider(&follow_up_first[2]));

    let mut posts = im::vector![user("title"), answer("a1"), answer("a2")];
    super::insert_quest_dividers(&mut posts, 1);
    assert_eq!(kinds(&posts), "PADA");

    let mut mixed = im::vector![
        user("title"),
        answer("a1"),
        user("follow up"),
        answer("a2"),
        user("follow up 2"),
        answer("a3")
    ];
    super::insert_quest_dividers(&mut mixed, 1);
    assert_eq!(kinds(&mixed), "PADPDADPDA");
    let dividers = mixed.iter().filter(|unit| divider(unit)).count();
    assert_eq!(dividers, 4);
    assert!(!divider(&mixed[0]) && !divider(&mixed[1]));
    assert!(!divider(mixed.back().unwrap()));

    // Existing shared rules are reused; a second pass changes nothing.
    let projected = mixed.clone();
    super::insert_quest_dividers(&mut mixed, 1);
    assert_eq!(mixed, projected);
}

#[test]
fn chat_turn_dividers_leave_ordinary_user_to_assistant_unchanged() {
    use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiUserBubble};
    use std::sync::Arc;
    let user = |text: &str| TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.into()));
    let answer = |text: &str| {
        TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
            text: text.into(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }))
    };
    let mut items = im::vector![user("q1"), answer("a1")];
    let before = items.clone();
    assert!(super::insert_turn_dividers(&mut items, 0, false));
    assert_eq!(items, before);
    assert!(matches!(&items[0], TuiRenderUnit::TuiUserBubble(_)));
    assert!(matches!(&items[1], TuiRenderUnit::TuiAssistantBubble(_)));
}
