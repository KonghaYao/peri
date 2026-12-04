use super::{CurrentTurn, TuiRenderUnit};

use crate::kit::acp_types::ToolCardAccumulator;
use crate::kit::tui_render_unit::{FoldState, TuiToolCard};

fn card(turn: &mut CurrentTurn) -> &TuiToolCard {
    match &turn.view_models()[0] {
        TuiRenderUnit::TuiToolCard(card) => card,
        other => panic!("expected tool card, got {other:?}"),
    }
}

fn running_turn() -> CurrentTurn {
    let mut turn = CurrentTurn::new();
    turn.start_tool(ToolCardAccumulator::new(
        "tool".into(),
        "Bash".into(),
        "中文 input".repeat(512),
    ));
    turn
}

#[test]
fn growing_publications_materialize_once_and_leave_old_snapshot_immutable() {
    use std::sync::Arc;
    let mut turn = CurrentTurn::new();
    turn.append_text("initial", Some("message"));
    let old = turn.view_models().clone();
    let TuiRenderUnit::TuiAssistantBubble(previous) = &old[0] else {
        panic!("expected assistant");
    };
    crate::kit::acp_bridge::reset_perf_counters();
    let mut expected_bytes = 0;
    for _ in 0..20 {
        turn.append_text(" 中文", Some("message"));
        expected_bytes += turn.text.len() as u64;
        let snapshot = turn.view_models().clone();
        let TuiRenderUnit::TuiAssistantBubble(current) = &snapshot[0] else {
            panic!("expected assistant");
        };
        assert!(!Arc::ptr_eq(previous, current));
        assert_eq!(previous.text, "initial");
    }
    assert_eq!(
        crate::kit::acp_bridge::perf_counters().projection_copied_bytes,
        expected_bytes
    );
    assert_eq!(
        crate::kit::acp_bridge::perf_counters().assistant_clone_bytes,
        0
    );
    crate::kit::acp_bridge::reset_perf_counters();
    turn.invalidate_cache();
    turn.view_models();
    assert_eq!(
        crate::kit::acp_bridge::perf_counters().projection_copied_bytes,
        0
    );
}

/// [回归测试] 相同秒内的 publication 不重建未变工具；跨秒刷新保留 fold 与 hash 契约。
#[tokio::test(start_paused = true)]
async fn test_tool_projection_reuses_unchanged_and_ticks_with_fold() {
    let mut turn = running_turn();
    let initial_hash = card(&mut turn).content_hash;
    crate::kit::acp_bridge::reset_perf_counters();
    for _ in 0..40 {
        turn.invalidate_cache();
        assert_eq!(card(&mut turn).content_hash, initial_hash);
    }
    assert_eq!(crate::kit::acp_bridge::perf_counters().tool_hash_calls, 0);
    if let TuiRenderUnit::TuiToolCard(card) = &mut turn.cached_view_models[0] {
        card.fold = FoldState::Expanded;
        card.user_modified = true;
        card.recompute_hash();
    }
    crate::kit::acp_bridge::reset_perf_counters();
    tokio::time::advance(std::time::Duration::from_secs(2)).await;
    turn.invalidate_cache();
    let updated = card(&mut turn).clone();
    assert_eq!(updated.running_duration_ms, Some(2000));
    assert_eq!(updated.fold, FoldState::Expanded);
    assert!(updated.user_modified);
    assert_ne!(updated.content_hash, initial_hash);
    assert_eq!(crate::kit::acp_bridge::perf_counters().tool_hash_calls, 1);
    let mut recomputed = updated.clone();
    recomputed.recompute_hash();
    assert_eq!(updated.content_hash, recomputed.content_hash);
}

/// [回归测试] 工具输入升级与结束仍失效，已结束长输出不再反复构建或哈希。
#[tokio::test(start_paused = true)]
async fn test_tool_projection_input_upgrade_and_terminal_output() {
    let mut turn = running_turn();
    let initial_hash = card(&mut turn).content_hash;
    turn.start_tool(ToolCardAccumulator::with_input(
        "tool".into(),
        "Bash".into(),
        "updated".into(),
        serde_json::json!({"command": "true"}),
        None,
    ));
    assert_eq!(card(&mut turn).input_summary, "updated");
    assert_ne!(card(&mut turn).content_hash, initial_hash);
    tokio::time::advance(std::time::Duration::from_millis(1234)).await;
    assert!(turn.end_tool("tool", "失败输出".repeat(512), true, Vec::new(), 0));
    let completed = card(&mut turn).clone();
    assert!(!completed.is_running);
    assert!(completed.is_error);
    assert_eq!(completed.completed_duration_ms, Some(1234));
    assert_eq!(completed.fold, FoldState::Collapsed);
    crate::kit::acp_bridge::reset_perf_counters();
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    for _ in 0..40 {
        turn.invalidate_cache();
        assert_eq!(card(&mut turn).content_hash, completed.content_hash);
    }
    assert_eq!(crate::kit::acp_bridge::perf_counters().tool_hash_calls, 0);
}

/// [回归测试] 无 ToolEnded 的取消必须退出 running，之后空输出不能反复失效。
#[tokio::test(start_paused = true)]
async fn test_tool_projection_cancel_without_output() {
    let mut turn = running_turn();
    assert!(card(&mut turn).is_running);
    turn.deactivate();
    let cancelled = card(&mut turn).clone();
    assert!(!cancelled.is_running);
    assert_eq!(cancelled.running_duration_ms, None);
    crate::kit::acp_bridge::reset_perf_counters();
    turn.invalidate_cache();
    assert_eq!(card(&mut turn).content_hash, cancelled.content_hash);
    assert_eq!(crate::kit::acp_bridge::perf_counters().tool_hash_calls, 0);
}

#[tokio::test(start_paused = true)]
async fn child_bubbles_keep_independent_fold_keys_and_thinking_clocks() {
    use std::time::Duration;
    let mut turn = CurrentTurn::new();
    turn.append_child_chunk("first", None, true);
    let TuiRenderUnit::TuiAssistantBubble(first) = &turn.view_models()[0] else {
        panic!("expected first thought");
    };
    let key = first.message_id.clone();
    assert!(key.is_some());
    tokio::time::advance(Duration::from_secs(2)).await;
    turn.append_child_chunk("answer", Some("same"), false);
    tokio::time::advance(Duration::from_secs(60)).await;
    turn.append_child_chunk("second", Some("same"), true);
    tokio::time::advance(Duration::from_secs(3)).await;
    turn.start_tool(ToolCardAccumulator::new(
        "tool".into(),
        "Shell".into(),
        "pwd".into(),
    ));
    let units = turn.view_models();
    let TuiRenderUnit::TuiAssistantBubble(first) = &units[0] else {
        panic!("expected first thought");
    };
    let TuiRenderUnit::TuiAssistantBubble(second) = &units[1] else {
        panic!("expected second thought");
    };
    assert_eq!(first.message_id, key);
    assert_ne!(second.message_id, key);
    assert_eq!(first.text, "answer");
    for (bubble, ms) in [(first, 2000), (second, 3000)] {
        let block = bubble.reasoning.as_ref().expect("thought");
        assert!(!block.is_running);
        assert!(block.collapsed());
        assert_eq!(block.duration_ms, Some(ms));
        assert!(block.started_at.is_none());
    }
}
