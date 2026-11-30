//! 内联裁剪：非 flowchart 的 limu 帧超过行预算时保留前 20 行并透传总行数。

use super::*;
use crate::mermaid::overview::OVERVIEW_ROW_BUDGET;

const SEQUENCE: &str = include_str!("../testdata/sequence.mmd");
const DENSE: &str = include_str!("../testdata/dense.mmd");

fn sequence_full_rows() -> usize {
    engine::render_full_with(RenderEngine::Limu, SEQUENCE, DiagramMode::Sequence, 80)
        .expect("full render")
        .lines()
        .len()
}

#[test]
fn long_sequence_is_clipped_to_the_row_budget_with_a_total_count() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let sequence = fence(SEQUENCE, true);
    engine.observe(key("m1"), &sequence, 80, true, now);
    let job = engine.take_due(now).expect("final is due");
    let output = render_job(&job).expect("limu renders sequence");
    let total = output
        .clipped()
        .expect("样例必须超过 21 行才能覆盖裁剪路径");
    assert!(total > OVERVIEW_ROW_BUDGET, "total={total}");
    assert!(engine.complete(job, Ok(output), now));

    let view = engine.view(&key("m1")).expect("state exists");
    match &view.content {
        PreviewContent::Frame { lines, clipped, .. } => {
            assert_eq!(
                lines.len(),
                OVERVIEW_ROW_BUDGET - 1,
                "前 20 行 + 一行提示 = 21 行预算"
            );
            assert_eq!(*clipped, Some(total));
        }
        PreviewContent::Source => panic!("expected a clipped frame"),
    }
    match view.notice {
        Some(PreviewNotice::Clipped {
            shown,
            total: notice_total,
        }) => {
            assert_eq!(shown, OVERVIEW_ROW_BUDGET - 1);
            assert_eq!(notice_total, total);
        }
        other => panic!("expected Clipped notice, got {other:?}"),
    }
}

#[test]
fn short_sequence_is_not_clipped() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let short = fence("sequenceDiagram\n  A->>B: hi\n", true);
    engine.observe(key("m1"), &short, 80, true, now);
    let job = engine.take_due(now).expect("final is due");
    let output = render_job(&job).expect("limu renders sequence");
    assert_eq!(output.clipped(), None);
    assert!(engine.complete(job, Ok(output), now));
    assert!(
        !matches!(
            engine.view(&key("m1")).expect("state").notice,
            Some(PreviewNotice::Clipped { .. })
        ),
        "短图不得出现裁剪提示"
    );
}

/// flowchart 走语义概览，不进入裁剪；详情全图也不裁剪。
#[test]
fn flowchart_overview_and_full_renders_bypass_clipping() {
    let policy = limu_policy();
    let inline = policy
        .render_inline(DENSE, DiagramMode::Flowchart, 80)
        .expect("dense inline");
    assert_eq!(inline.clipped(), None);
    assert!(inline.lines().len() <= OVERVIEW_ROW_BUDGET);

    let full = policy
        .render_full(SEQUENCE, DiagramMode::Sequence, 80)
        .expect("sequence full");
    assert_eq!(full.clipped(), None);
    assert!(full.lines().len() > OVERVIEW_ROW_BUDGET, "详情全图不得裁剪");
}

/// mermaid-text 路径行为不变：没有裁剪，也没有 Clipped 提示。
#[test]
fn mermaid_text_sequence_is_not_clipped() {
    let mut engine = text_engine();
    let now = Instant::now();
    let sequence = fence(SEQUENCE, true);
    engine.observe(key("m1"), &sequence, 80, true, now);
    let job = engine.take_due(now).expect("final is due");
    let output = render_job(&job).expect("mermaid-text renders sequence");
    assert_eq!(output.clipped(), None);
    assert!(engine.complete(job, Ok(output), now));
    match &engine.view(&key("m1")).expect("state").content {
        PreviewContent::Frame { clipped, .. } => assert_eq!(*clipped, None),
        PreviewContent::Source => panic!("expected a frame"),
    }
}

/// 历史重建与实时终稿同一裁剪口径。
#[test]
fn history_rebuild_reports_the_same_clipping() {
    let total = sequence_full_rows();
    let sequence = fence(SEQUENCE, true);
    let replay = rebuild_history(limu_policy(), &sequence, 80, None);
    match &replay.content {
        PreviewContent::Frame { lines, clipped, .. } => {
            assert_eq!(lines.len(), OVERVIEW_ROW_BUDGET - 1);
            assert_eq!(*clipped, Some(total));
        }
        PreviewContent::Source => panic!("expected a clipped history frame"),
    }
    match replay.notice {
        Some(PreviewNotice::Clipped {
            shown,
            total: notice_total,
        }) => {
            assert_eq!(shown, OVERVIEW_ROW_BUDGET - 1);
            assert_eq!(notice_total, total);
        }
        other => panic!("expected Clipped notice, got {other:?}"),
    }
}
