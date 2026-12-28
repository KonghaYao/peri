//! determine_compact_action 阈值边界用例。

use super::*;

// ── determine_compact_action 测试 ──────────────────────────────────────

#[test]
fn test_determine_compact_action_below_threshold() {
    let config = CompactConfig::default();
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.50, &config, false),
        CompactAction::Skip
    );
}

#[test]
fn test_determine_compact_action_above_threshold() {
    let config = CompactConfig::default();
    // 默认 smart_compact_enabled = false → 应返回 Micro
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.80, &config, false),
        CompactAction::Micro
    );
}

#[test]
fn test_determine_compact_action_smart_enabled() {
    let config = CompactConfig {
        smart_compact_enabled: true,
        ..Default::default()
    };
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.80, &config, false),
        CompactAction::Smart
    );
}

#[test]
fn test_determine_compact_action_default_threshold_unchanged() {
    let config = CompactConfig::default();
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.749, &config, false),
        CompactAction::Skip
    );
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.75, &config, false),
        CompactAction::Micro
    );
}

#[test]
fn test_determine_compact_action_async_flag_thresholds() {
    let config = CompactConfig::default();
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.59, &config, true),
        CompactAction::Skip
    );
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.60, &config, true),
        CompactAction::Async
    );
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.75, &config, true),
        CompactAction::Async
    );
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.95, &config, true),
        CompactAction::Full
    );
}

#[test]
fn test_async_threshold_is_independent_of_micro_threshold() {
    let high_micro = CompactConfig {
        micro_compact_threshold: 0.85,
        ..Default::default()
    };
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.60, &high_micro, true),
        CompactAction::Async
    );
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.75, &high_micro, false),
        CompactAction::Skip
    );
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.85, &high_micro, false),
        CompactAction::Micro
    );

    let low_micro = CompactConfig {
        micro_compact_threshold: 0.50,
        ..Default::default()
    };
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.59, &low_micro, true),
        CompactAction::Skip
    );
    assert_eq!(
        crate::agent::compact_v2::determine_compact_action(0.50, &low_micro, false),
        CompactAction::Micro
    );
}
