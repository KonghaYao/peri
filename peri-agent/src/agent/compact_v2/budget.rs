//! Async Compact 的共享 token 预算公式。
//!
//! 摘要长度目标、保留尾部预算与单步工具输出预算必须来自同一组 helper：
//! 单步工具预算约束同一 assistant step 的全部工具输出合计，尾部预算则保证
//! 压缩后至少能容纳一个满额单步工具批，避免摘要目标或尾部预算各自漂移后
//! 再次出现“压缩后立刻重压”的循环。

use super::CompactConfig;

/// 摘要长度目标的最小自适应下界：余量极小时仍给出可用的最小目标，避免被压成零。
const MIN_SUMMARY_TARGET_TOKENS: u64 = 512;

/// 单步工具输出合计预算的固定上限（tokens）。
pub(crate) const MAX_SINGLE_STEP_TOOL_BUDGET_TOKENS: u64 = 8_000;

/// 单步工具输出预算取窗口比例的分母（`window / 10`）。
const SINGLE_STEP_WINDOW_DIVISOR: u64 = 10;

/// 摘要长度目标取窗口比例的分母（`window / 10`）。
const SUMMARY_WINDOW_DIVISOR: u64 = 10;

/// 摘要预算所处窗口的固定边界。
///
/// `context_window` 与 `hard_cap_tokens` 来自会话上下文预算（硬顶即窗口扣除输出
/// 预留后的输入上限），`fixed_prefix_tokens` 是本轮不可压缩的固定前缀估算
/// （含 pin 阶段绑定的动态 system 补差）。无窗口信息时保持配置上限。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SummaryWindow {
    pub(crate) context_window: Option<u32>,
    pub(crate) hard_cap_tokens: Option<u64>,
    pub(crate) fixed_prefix_tokens: u64,
}

impl SummaryWindow {
    /// 按硬顶余量与窗口比例收紧摘要长度目标。
    ///
    /// 自适应目标先在「硬顶 - 固定前缀」余量的四分之一与窗口十分之一之间取小，
    /// 再受配置上限约束：64k 窗口目标由 9,868 收紧到 6,400；32k 小窗口保持
    /// 2,180；200k 保持 16,000。窗口/固定前缀余量极小时仍保留最小自适应下界。
    pub(crate) fn summary_target_tokens(self, configured: u32) -> u32 {
        let Some(window_u32) = self.context_window.filter(|window| *window > 0) else {
            return configured;
        };
        let window = u64::from(window_u32);
        let hard_cap = self
            .hard_cap_tokens
            .unwrap_or_else(|| window.saturating_sub(window / 25));
        let headroom = hard_cap.saturating_sub(self.fixed_prefix_tokens);
        let adaptive = (headroom / 4).max(MIN_SUMMARY_TARGET_TOKENS);
        let window_bound = (window / SUMMARY_WINDOW_DIVISOR).max(1);
        let bound = adaptive.min(window_bound);
        u32::try_from(u64::from(configured).min(bound).max(1)).unwrap_or(u32::MAX)
    }
}

/// 生效的摘要长度目标：在基础窗口公式之上，正常窗口（固定前缀低于比例阈值）
/// 再限制在比例阈值的一半以内，避免低阈值配置下摘要目标吃光全部阈值余量。
/// 64k/32k/200k 默认配置下该上限不改变基础数值。
pub(crate) fn effective_summary_target_tokens(
    window: SummaryWindow,
    configured: u32,
    config: &CompactConfig,
) -> u32 {
    let base = window.summary_target_tokens(configured);
    let Some(window_u32) = window.context_window.filter(|window| *window > 0) else {
        return base;
    };
    let ratio = config.effective_async_compact_threshold();
    if ratio <= 0.0 {
        return base;
    }
    let threshold = (f64::from(window_u32) * ratio).ceil() as u64;
    if window.fixed_prefix_tokens >= threshold {
        return base;
    }
    let cap = u32::try_from((threshold / 2).max(1)).unwrap_or(u32::MAX);
    base.min(cap)
}

/// 同一 assistant step 全部工具输出的合计预算（tokens）。
///
/// `min(8_000, window / 10)`：64k 为 6,400、32k 为 3,200、200k 为 8,000；
/// 无窗口信息时沿用 8,000 固定上限。工具结果必须保留每个调用对应的消息，
/// 超出时按调用顺序截断正文并附加续读提示，不能丢弃结果破坏配对。
pub(crate) fn single_step_tool_budget_tokens(context_window: Option<u32>) -> u64 {
    match context_window.filter(|window| *window > 0) {
        Some(window) => {
            MAX_SINGLE_STEP_TOOL_BUDGET_TOKENS.min(u64::from(window) / SINGLE_STEP_WINDOW_DIVISOR)
        }
        None => MAX_SINGLE_STEP_TOOL_BUDGET_TOKENS,
    }
}

/// 压缩后保留尾部的 token 预算。
///
/// 先计算原有尾部公式（配置上限、窗口五分之一，以及比例阈值或硬顶余量扣除
/// 摘要目标后的空间）；再应用「压缩后至少能容纳一个满额单步工具批」不变式：
/// 设 `cap` 为正常窗口的 65% 阈值或小窗口的硬顶，
/// `available = cap - fixed_prefix - summary_target`，
/// `single_step_budget = min(single_step_cap, available / 2)`，
/// `tail_budget = min(原公式, available - single_step_budget)`。尾部上限小于
/// 单步预算时（极小窗口或显式小尾部配置），单步预算同比例收缩到同一上限，
/// 保持 `tail_budget >= single_step_budget` 且二者之和不超过 `available`。
///
/// 数值：64k 固定前缀 21,967 / 目标 6,400 → available 13,233、单步 6,400、
/// 尾部 6,833；32k 硬顶 30,720 / 固定前缀 21,967 / 目标 2,188 → available
/// 6,565、单步 3,200、尾部 3,365；200k 目标 16,000、尾部保持 20,000。
pub(crate) fn tail_budget_tokens(
    config: &CompactConfig,
    context_window: Option<u32>,
    hard_cap_tokens: Option<u64>,
    fixed_prefix_tokens: u64,
) -> u64 {
    let configured_tail = u64::from(config.compact_user_message_max_tokens);
    let Some(window_u32) = context_window.filter(|window| *window > 0) else {
        return configured_tail;
    };
    let window = u64::from(window_u32);
    let hard_cap = hard_cap_tokens.unwrap_or_else(|| window.saturating_sub(window / 25));
    let summary_window = SummaryWindow {
        context_window: Some(window_u32),
        hard_cap_tokens: Some(hard_cap),
        fixed_prefix_tokens,
    };
    let summary_target = u64::from(effective_summary_target_tokens(
        summary_window,
        config.summary_max_tokens,
        config,
    ));
    let tail_cap = configured_tail.min(window / 5);
    let ratio = config.effective_async_compact_threshold();
    let threshold = if ratio > 0.0 {
        (window as f64 * ratio).ceil() as u64
    } else {
        0
    };
    let (cap, existing_tail) = if ratio <= 0.0 {
        (hard_cap, tail_cap)
    } else if fixed_prefix_tokens >= threshold {
        let work_margin = window / 16;
        (
            hard_cap,
            tail_cap.min(
                hard_cap
                    .saturating_sub(fixed_prefix_tokens)
                    .saturating_sub(summary_target)
                    .saturating_sub(work_margin),
            ),
        )
    } else {
        let summary_reserve = summary_target.min(threshold / 2);
        (
            threshold,
            tail_cap.min(
                threshold
                    .saturating_sub(fixed_prefix_tokens)
                    .saturating_sub(summary_reserve),
            ),
        )
    };
    let available = cap
        .saturating_sub(fixed_prefix_tokens)
        .saturating_sub(summary_target);
    let single_step_cap = single_step_tool_budget_tokens(Some(window_u32));
    let single_step_budget = single_step_cap.min(available / 2).min(existing_tail);
    let tail_limit = available.saturating_sub(single_step_budget);
    existing_tail.min(tail_limit).max(single_step_budget)
}

#[cfg(test)]
#[path = "budget_test.rs"]
mod tests;
