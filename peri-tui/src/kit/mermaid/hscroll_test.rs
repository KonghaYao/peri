//! 横向偏移状态：按围栏身份保存、按当前视口 clamp、帧整体可见时归零。
//!
//! `OffsetPolicy` 由帧的引擎决定：mermaid-text 保留阅读列，limu 在请求列宽
//! 变化（重排世代）时归零。

use super::{OffsetPolicy, offset_for, reset_for_test, revision, scroll_by, set_offset};
use crate::kit::markdown::{MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef};

fn key(name: &str) -> MermaidFenceKey {
    MermaidFenceKey {
        message: MermaidMessageIdentity {
            session_id: "session".to_string(),
            message: MermaidMessageRef::Persistent(name.to_string()),
        },
        open_start: 12,
    }
}

#[test]
#[serial_test::serial]
fn offset_clamps_to_the_current_viewport_and_survives_streaming_growth() {
    reset_for_test();
    let key = key("msg");
    assert!(set_offset(&key, 30, 40, 100, 40, OffsetPolicy::Keep));
    assert_eq!(offset_for(&key, 40, 100, 40, OffsetPolicy::Keep), 30);
    // 流式变宽：保留阅读列。
    assert_eq!(offset_for(&key, 40, 140, 40, OffsetPolicy::Keep), 30);
    // 窗口变宽：clamp 到新的最大值。
    assert_eq!(offset_for(&key, 120, 140, 120, OffsetPolicy::Keep), 20);
    // 视口覆盖整图：回到 0。
    assert_eq!(offset_for(&key, 140, 140, 140, OffsetPolicy::Keep), 0);
}

#[test]
#[serial_test::serial]
fn narrowing_content_keeps_the_reading_column_while_it_still_overflows() {
    reset_for_test();
    let key = key("narrow");
    set_offset(&key, 40, 20, 100, 20, OffsetPolicy::Keep);
    assert_eq!(offset_for(&key, 20, 100, 20, OffsetPolicy::Keep), 40);
    // 流式变窄但仍溢出：保留阅读列，只按新上界 clamp。
    assert_eq!(offset_for(&key, 20, 60, 20, OffsetPolicy::Keep), 40);
    assert_eq!(
        offset_for(&key, 20, 50, 20, OffsetPolicy::Keep),
        30,
        "clamp 到变窄后的最大值"
    );
    // 帧整体可见才回到最左列，之后变宽从 0 开始。
    assert_eq!(offset_for(&key, 20, 20, 20, OffsetPolicy::Keep), 0);
    assert_eq!(offset_for(&key, 20, 100, 20, OffsetPolicy::Keep), 0);
}

#[test]
#[serial_test::serial]
fn resize_keeps_or_clamps_the_offset_instead_of_resetting() {
    reset_for_test();
    let key = key("resize");
    set_offset(&key, 40, 20, 100, 20, OffsetPolicy::Keep);
    // 窗口变宽 + 重排后帧宽变小：仍是同一张图，保留阅读列并 clamp。
    assert_eq!(offset_for(&key, 40, 80, 40, OffsetPolicy::Keep), 40);
    assert_eq!(
        offset_for(&key, 100, 80, 100, OffsetPolicy::Keep),
        0,
        "视口覆盖整图时回到 0"
    );
}

#[test]
#[serial_test::serial]
fn limu_reflow_resets_to_the_leftmost_column() {
    reset_for_test();
    let key = key("limu-resize");
    set_offset(&key, 40, 20, 100, 20, OffsetPolicy::ResetOnReflow);
    assert_eq!(
        offset_for(&key, 20, 100, 20, OffsetPolicy::ResetOnReflow),
        40
    );
    // 流式增长不改请求列宽：保留阅读列。
    assert_eq!(
        offset_for(&key, 20, 140, 20, OffsetPolicy::ResetOnReflow),
        40
    );
    // resize 触发重排：旧阅读列已无意义，归零。
    assert_eq!(
        offset_for(&key, 20, 140, 40, OffsetPolicy::ResetOnReflow),
        0
    );
    // 再缩回原列宽仍从最左列开始（不会恢复旧列）。
    assert_eq!(
        offset_for(&key, 20, 140, 20, OffsetPolicy::ResetOnReflow),
        0
    );
}

#[test]
#[serial_test::serial]
fn limu_scroll_after_reflow_applies_to_the_new_layout() {
    reset_for_test();
    let key = key("limu-scroll");
    set_offset(&key, 40, 20, 100, 20, OffsetPolicy::ResetOnReflow);
    // 新列宽的滚动写入不得被随后的渲染读路径再次归零。
    assert!(scroll_by(&key, 8, 20, 100, 40, OffsetPolicy::ResetOnReflow));
    assert_eq!(
        offset_for(&key, 20, 100, 40, OffsetPolicy::ResetOnReflow),
        8
    );
}

#[test]
#[serial_test::serial]
fn wheel_steps_clamp_at_both_ends_and_bump_the_revision() {
    reset_for_test();
    let key = key("wheel");
    let before = revision();
    assert!(scroll_by(&key, 8, 40, 100, 40, OffsetPolicy::Keep));
    assert_eq!(offset_for(&key, 40, 100, 40, OffsetPolicy::Keep), 8);
    assert!(revision() > before);
    for _ in 0..20 {
        scroll_by(&key, 8, 40, 100, 40, OffsetPolicy::Keep);
    }
    assert_eq!(offset_for(&key, 40, 100, 40, OffsetPolicy::Keep), 60);
    for _ in 0..20 {
        scroll_by(&key, -8, 40, 100, 40, OffsetPolicy::Keep);
    }
    assert_eq!(offset_for(&key, 40, 100, 40, OffsetPolicy::Keep), 0);
}

#[test]
#[serial_test::serial]
fn fitting_diagrams_do_not_allocate_state() {
    reset_for_test();
    let key = key("fits");
    assert_eq!(offset_for(&key, 60, 60, 60, OffsetPolicy::Keep), 0);
    assert!(
        !set_offset(&key, 0, 60, 60, 60, OffsetPolicy::Keep),
        "no visible movement, no revision"
    );
}

/// 两条策略在同一组输入下必须给出不同结果：Keep 保留阅读列，ResetOnReflow 归零。
#[test]
#[serial_test::serial]
fn keep_and_reset_policies_diverge_on_the_same_reflow() {
    reset_for_test();
    let kept = key("policy-keep");
    let reset = key("policy-reset");
    for target in [&kept, &reset] {
        assert!(set_offset(target, 30, 20, 100, 20, OffsetPolicy::Keep));
    }

    // 同一重排：请求列宽 20 → 40。
    assert_eq!(
        offset_for(&kept, 20, 100, 40, OffsetPolicy::Keep),
        30,
        "mermaid-text 保留阅读列"
    );
    assert_eq!(
        offset_for(&reset, 20, 100, 40, OffsetPolicy::ResetOnReflow),
        0,
        "limu 在重排后归零"
    );

    // 回到原列宽：Keep 仍在原列，ResetOnReflow 不从旧列恢复。
    assert_eq!(offset_for(&kept, 20, 100, 20, OffsetPolicy::Keep), 30);
    assert_eq!(
        offset_for(&reset, 20, 100, 20, OffsetPolicy::ResetOnReflow),
        0
    );
}
