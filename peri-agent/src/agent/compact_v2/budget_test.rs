use super::{
    effective_summary_target_tokens, single_step_tool_budget_tokens, tail_budget_tokens,
    SummaryWindow, MAX_SINGLE_STEP_TOOL_BUDGET_TOKENS,
};
use crate::agent::compact_v2::CompactConfig;

fn window(context_window: u32, hard_cap: u64, fixed: u64) -> SummaryWindow {
    SummaryWindow {
        context_window: Some(context_window),
        hard_cap_tokens: Some(hard_cap),
        fixed_prefix_tokens: fixed,
    }
}

#[test]
fn single_step_tool_budget_scales_with_window_and_caps_at_eight_thousand() {
    assert_eq!(single_step_tool_budget_tokens(Some(64_000)), 6_400);
    assert_eq!(single_step_tool_budget_tokens(Some(32_000)), 3_200);
    assert_eq!(single_step_tool_budget_tokens(Some(200_000)), 8_000);
    assert_eq!(
        single_step_tool_budget_tokens(Some(500_000)),
        MAX_SINGLE_STEP_TOOL_BUDGET_TOKENS
    );
    assert_eq!(
        single_step_tool_budget_tokens(None),
        MAX_SINGLE_STEP_TOOL_BUDGET_TOKENS
    );
    assert_eq!(single_step_tool_budget_tokens(Some(0)), 8_000);
}

#[test]
fn summary_target_caps_at_window_tenth_without_changing_32k_or_200k() {
    let config = CompactConfig::default();
    let target = |window: SummaryWindow| window.summary_target_tokens(config.summary_max_tokens);
    assert_eq!(target(window(64_000, 61_440, 21_967)), 6_400);
    assert_eq!(target(window(64_000, 61_440, 22_000)), 6_400);
    assert_eq!(target(window(32_000, 30_720, 21_967)), 2_188);
    assert_eq!(target(window(32_000, 30_720, 22_000)), 2_180);
    assert_eq!(target(window(200_000, 192_000, 0)), 16_000);
    assert_eq!(target(window(200_000, 192_000, 21_967)), 16_000);
    // 余量极小时仍保留 512 的最小自适应下界（32k 窗口/10 高于下界）。
    assert_eq!(target(window(32_000, 30_720, 30_720)), 512);
    // 无窗口信息时保留配置上限。
    assert_eq!(
        SummaryWindow::default().summary_target_tokens(config.summary_max_tokens),
        16_000
    );
}

#[test]
fn tail_budget_keeps_one_full_single_step_batch_for_default_windows() {
    let config = CompactConfig::default();
    // 64k：fixed 21,967 / target 6,400 → available 13,233，单步 6,400，尾 6,833。
    assert_eq!(
        tail_budget_tokens(&config, Some(64_000), Some(61_440), 21_967),
        6_833
    );
    assert_eq!(
        tail_budget_tokens(&config, Some(64_000), Some(61_440), 22_000),
        6_800
    );
    assert_eq!(
        tail_budget_tokens(&config, Some(64_000), None, 21_967),
        6_833
    );
    // 32k：hard_cap 30,720 / fixed 21,967 / target 2,188 → available 6,565，
    // 单步 3,200，尾 3,365（原公式 4,565 被收紧）。
    assert_eq!(
        tail_budget_tokens(&config, Some(32_000), Some(30_720), 21_967),
        3_365
    );
    assert_eq!(
        tail_budget_tokens(&config, Some(32_000), Some(30_720), 22_000),
        3_340
    );
    assert_eq!(
        tail_budget_tokens(&config, Some(32_000), None, 22_000),
        3_340
    );
    // 200k：保持配置上限 20,000。
    assert_eq!(
        tail_budget_tokens(&config, Some(200_000), Some(192_000), 0),
        20_000
    );
    assert_eq!(
        tail_budget_tokens(&config, Some(200_000), Some(192_000), 21_967),
        20_000
    );
}

#[test]
fn tail_budget_invariant_reserves_step_budget_below_caps() {
    let config = CompactConfig::default();
    let cases = [
        (64_000u32, 61_440u64, 21_967u64, 41_600u64),
        (64_000, 61_440, 22_000, 41_600),
        (64_000, 61_440, 25_000, 41_600),
        (32_000, 30_720, 21_967, 30_720),
        (32_000, 30_720, 22_000, 30_720),
        (200_000, 192_000, 0, 130_000),
        (200_000, 192_000, 21_967, 130_000),
    ];
    for (window, hard_cap, fixed, cap) in cases {
        let target = u64::from(
            SummaryWindow {
                context_window: Some(window),
                hard_cap_tokens: Some(hard_cap),
                fixed_prefix_tokens: fixed,
            }
            .summary_target_tokens(config.summary_max_tokens),
        );
        let step_cap = single_step_tool_budget_tokens(Some(window));
        let tail = tail_budget_tokens(&config, Some(window), Some(hard_cap), fixed);
        let available = cap.saturating_sub(fixed).saturating_sub(target);
        let step = step_cap.min(available / 2);
        assert!(tail >= step, "window={window} tail={tail} step={step}");
        assert!(
            fixed + target + tail <= cap - step,
            "window={window} fixed={fixed} target={target} tail={tail} must stay <= cap-step"
        );
    }
    // 64k/32k 最坏情况正好贴住 cap - step。
    assert_eq!(21_967 + 6_400 + 6_833, 41_600 - 6_400);
    assert_eq!(21_967 + 2_188 + 3_365, 30_720 - 3_200);
}

#[test]
fn tiny_or_explicit_tail_shrinks_step_budget_proportionally() {
    let config = CompactConfig::default();
    // 32k fixed=27,000：target=930，原尾公式 790 < 单步 3,200；两者收缩到 790。
    let tail = tail_budget_tokens(&config, Some(32_000), Some(30_720), 27_000);
    assert_eq!(tail, 790);
    let available = 30_720 - 27_000 - 930;
    assert!(tail * 2 <= available, "available={available} tail={tail}");
    // 最极端：fixed 占满硬顶，两侧归零，不溢出。
    assert_eq!(
        tail_budget_tokens(&config, Some(32_000), Some(30_720), 30_720),
        0
    );
    // 显式配置的小尾部上限不被不变式覆盖。
    let small_tail = CompactConfig {
        compact_user_message_max_tokens: 300,
        ..CompactConfig::default()
    };
    assert_eq!(
        tail_budget_tokens(&small_tail, Some(100_000), Some(96_000), 15),
        300
    );
    // 无窗口信息时沿用配置上限。
    assert_eq!(tail_budget_tokens(&config, None, None, 20_000), 20_000);
}

#[test]
fn low_threshold_caps_summary_target_at_half_threshold_and_keeps_tail() {
    let config = CompactConfig {
        async_compact_threshold: 0.1,
        ..CompactConfig::default()
    };
    let window = window(2_000, 1_920, 0);
    assert_eq!(window.summary_target_tokens(config.summary_max_tokens), 200);
    // 正常窗口阈值 200，摘要目标封顶在 threshold/2 = 100，尾部仍能保留最近消息。
    assert_eq!(
        effective_summary_target_tokens(window, config.summary_max_tokens, &config),
        100
    );
    let tail = tail_budget_tokens(&config, Some(2_000), Some(1_920), 0);
    assert!(
        tail > 0,
        "low-threshold tail must not collapse to zero: {tail}"
    );
    assert!(tail >= 50);
}

#[test]
fn zero_threshold_keeps_configured_tail_under_hard_cap() {
    let config = CompactConfig {
        async_compact_threshold: 0.0,
        ..CompactConfig::default()
    };
    let tail = tail_budget_tokens(&config, Some(64_000), Some(61_440), 22_000);
    // hard_cap 61,440 - fixed 22,000 - target 6,400 = 33,040 available，
    // 单步 6,400，尾取配置上限 12,800（低于 available - step）。
    assert_eq!(tail, 12_800);
}
