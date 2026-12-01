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

/// 终稿几何只保存前 20 行；再次命中必须恢复裁剪总数与提示。
#[test]
fn final_geometry_cache_hit_keeps_the_clipped_total() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let sequence = fence(SEQUENCE, true);
    engine.observe(key("m1"), &sequence, 80, true, now);
    let job = engine.take_due(now).expect("final is due");
    let output = render_job(&job).expect("limu renders sequence");
    let total = output.clipped().expect("样例必须超过 21 行");
    assert!(engine.complete(job, Ok(output), now));
    assert_eq!(engine.layouts(), 1);

    // 同一份源码换一条消息：终稿几何命中，`cached_output` 不得把结果当完整帧。
    engine.observe(key("m2"), &sequence, 80, true, now);
    let cached_job = engine.take_due(now).expect("second final is due");
    let cached = engine
        .cached_output(&cached_job)
        .expect("identical source hits the final geometry");
    assert_eq!(cached.clipped(), Some(total), "缓存命中仍带裁剪总数");
    assert_eq!(cached.lines().len(), OVERVIEW_ROW_BUDGET - 1);
    assert!(engine.complete(cached_job, Ok(cached), now));
    let view = engine.view(&key("m2")).expect("state exists");
    match &view.content {
        PreviewContent::Frame { lines, clipped, .. } => {
            assert_eq!(lines.len(), OVERVIEW_ROW_BUDGET - 1);
            assert_eq!(*clipped, Some(total));
        }
        PreviewContent::Source => panic!("expected a clipped frame"),
    }
    assert!(
        matches!(
            view.notice,
            Some(PreviewNotice::Clipped {
                shown,
                total: notice_total,
            }) if shown == OVERVIEW_ROW_BUDGET - 1 && notice_total == total
        ),
        "缓存命中必须恢复「已截断」提示: {:?}",
        view.notice
    );
    assert_eq!(engine.layouts(), 1, "缓存命中不重新排版");
}

/// 会话切换释放实例状态后，`peek` 直接命中终稿几何：裁剪总数与提示都不能丢。
#[test]
fn peek_after_session_switch_restores_the_clipped_frame_and_notice() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let sequence = fence(SEQUENCE, true);
    engine.observe(key("m1"), &sequence, 80, true, now);
    let job = engine.take_due(now).expect("final is due");
    let output = render_job(&job).expect("limu renders sequence");
    let total = output.clipped().expect("样例必须超过 21 行");
    assert!(engine.complete(job, Ok(output), now));

    let mut other = key("m2");
    other.message.session_id = "other-session".to_string();
    engine.observe(other, &sequence, 80, true, now);
    assert!(
        engine.view(&key("m1")).is_none(),
        "会话切换应释放上一会话的实例状态"
    );

    let view = engine.peek(&key("m1"), &sequence, 80);
    match &view.content {
        PreviewContent::Frame { lines, clipped, .. } => {
            assert_eq!(lines.len(), OVERVIEW_ROW_BUDGET - 1);
            assert_eq!(*clipped, Some(total), "几何命中必须返回存储的裁剪总数");
        }
        PreviewContent::Source => panic!("expected the cached final geometry"),
    }
    assert!(
        matches!(
            view.notice,
            Some(PreviewNotice::Clipped {
                shown,
                total: notice_total,
            }) if shown == OVERVIEW_ROW_BUDGET - 1 && notice_total == total
        ),
        "peek 命中必须保留「已截断」提示: {:?}",
        view.notice
    );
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
