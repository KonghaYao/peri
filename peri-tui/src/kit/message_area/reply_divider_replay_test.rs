//! Chat 历史回放：同一消息的 reasoning 与正文分开提交时，不得误插回复分隔线。

use super::grid::GridSpec;
use super::render;
use super::transcript::zone_transition;
use crate::kit::acp_events::acp_events_test::make_fold_test_state;
use crate::kit::acp_events::{PublicationIntent, SessionPhase, dispatch_for_bridge};
use crate::kit::acp_types::AcpEventData;
use crate::kit::atoms::{VIEW_MODELS, ViewModelsSnapshot};
use crate::kit::entry_render_cache::EntryRenderOptions;
use crate::kit::markdown::MarkdownRenderCache;
use crate::kit::tui_render_unit::TuiRenderUnit;
use ratatui_kit::ratatui::text::Line;

fn replay_snapshot(reasoning: &str, answer: &str) -> ViewModelsSnapshot {
    let mut state = make_fold_test_state();
    state.phase = SessionPhase::ReplayingHistory;
    for event in [
        AcpEventData::ReplayedUserBubble {
            input_id: "u1".into(),
            text: "问题".into(),
        },
        AcpEventData::CommittedAssistantText {
            text: String::new(),
            reasoning: Some(reasoning.into()),
            message_id: Some("m1".into()),
        },
        AcpEventData::CommittedAssistantText {
            text: answer.into(),
            reasoning: None,
            message_id: Some("m1".into()),
        },
    ] {
        let intent = dispatch_for_bridge(&mut state, &event);
        if matches!(event, AcpEventData::CommittedAssistantText { .. }) {
            assert_eq!(
                intent,
                PublicationIntent::Deferred,
                "回放条目应延迟到结束边界统一发布"
            );
        }
    }
    assert_eq!(
        dispatch_for_bridge(&mut state, &AcpEventData::SessionReplayDone),
        PublicationIntent::Published
    );
    VIEW_MODELS.state().read().clone()
}

fn chat_lines(snapshot: &ViewModelsSnapshot) -> Vec<Line<'static>> {
    let grid = GridSpec::grid_for(80);
    let mut cache = MarkdownRenderCache::default();
    let mut lines = Vec::new();
    for (slot, unit) in snapshot.items.iter().enumerate() {
        let (rendered, ..) = render::vm_to_lines_with_options(
            unit,
            &grid,
            &mut cache,
            None,
            EntryRenderOptions::timeline(zone_transition(&snapshot.items, slot), None),
        );
        lines.extend(rendered);
    }
    lines
}

fn line_text(line: &Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn is_divider_row(line: &Line<'static>) -> bool {
    line_text(line).trim_start().starts_with('\u{251c}')
}

fn assert_single_message_reasoning_then_text(
    snapshot: &ViewModelsSnapshot,
    expected_steps: usize,
    answer: &str,
) -> Vec<Line<'static>> {
    assert!(
        snapshot
            .items
            .iter()
            .all(|unit| !matches!(unit, TuiRenderUnit::TuiDivider(_))),
        "同一消息的 reasoning → 正文之间不得插入回复分隔线：{:?}",
        snapshot.items
    );
    assert_eq!(
        snapshot.items.len(),
        3,
        "user + 折叠组 + 正文：{:?}",
        snapshot.items
    );
    let TuiRenderUnit::TuiCollapsedGroup(group) = &snapshot.items[1] else {
        panic!("reasoning-only 应折叠为组，实际 {:?}", snapshot.items);
    };
    assert_eq!(group.count, 1);
    let TuiRenderUnit::TuiAssistantBubble(bubble) = &snapshot.items[2] else {
        panic!("最后一项应为正文气泡，实际 {:?}", snapshot.items);
    };
    assert_eq!(bubble.text, answer);

    let lines = chat_lines(snapshot);
    assert!(
        !lines.iter().any(is_divider_row),
        "渲染结果不得出现回复分隔线行：{:?}",
        lines.iter().map(line_text).collect::<Vec<_>>()
    );
    let step_count = lines
        .iter()
        .filter(|line| render::is_step_row(line))
        .count();
    assert_eq!(
        step_count,
        expected_steps,
        "台阶行数不符：{:?}",
        lines
            .iter()
            .filter(|line| render::is_step_row(line))
            .map(line_text)
            .collect::<Vec<_>>()
    );
    lines
}

/// 长正文（≥120 字，文本区）：组 → 正文只保留原有的退出台阶，不因分隔线多出行。
#[test]
#[serial_test::serial]
fn replay_reasoning_then_long_answer_has_no_reply_divider_or_extra_steps() {
    crate::i18n::init(Some("en"));
    let answer = "long answer ".repeat(20);
    let snapshot = replay_snapshot("先想一想", &answer);
    let lines = assert_single_message_reasoning_then_text(&snapshot, 2, &answer);
    assert!(
        lines
            .iter()
            .any(|line| line_text(line).contains("long answer")),
        "长正文应实际渲染"
    );
}

/// 短正文（<120 字，过程区）：组与正文同属过程区，全程零台阶且无回复分隔线。
#[test]
#[serial_test::serial]
fn replay_reasoning_then_brief_answer_has_no_reply_divider_or_steps() {
    crate::i18n::init(Some("en"));
    let snapshot = replay_snapshot("先想一想", "短答复");
    let lines = assert_single_message_reasoning_then_text(&snapshot, 1, "短答复");
    assert!(
        lines.iter().any(|line| line_text(line).contains("短答复")),
        "短正文应实际渲染"
    );
}
