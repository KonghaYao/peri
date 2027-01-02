//! 同一 assistant step 全部工具输出的合计窗口预算。
//!
//! 单步预算与 Async Compact 的保留尾部预算共用 `compact_v2::budget` 的窗口公式：
//! `min(8_000, window / 10)`。超出时按工具调用顺序截断正文并附加清晰标记，
//! 每个 tool call 仍保留自己的 tool result 消息（配对与持久化身份不变）；
//! Read 结果按完整行截断并给出下一 offset/limit，便于模型读最小片段后立即编辑。

use crate::agent::compact_v2::budget::single_step_tool_budget_tokens;

/// 为每个后续结果预留的最短截断提示预算（tokens）。
///
/// 预留保证前面的结果不会吃光预算后把后续结果压成无信息空串；实际提示
/// 文案远短于此值（约 90–120 字符），并会按需选择更短标记。
const SHORT_NOTICE_RESERVE_TOKENS: u64 = 32;

/// 单步工具预算应用结果（用于日志与回归断言）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StepToolBudgetReport {
    pub(crate) budget_tokens: u64,
    pub(crate) original_tokens: u64,
    pub(crate) final_tokens: u64,
    pub(crate) truncated_results: usize,
}

fn estimate_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

/// 对同一 assistant step 的工具结果合计应用窗口预算。
///
/// `calls` 与 `outputs` 按模型调用顺序一一对应；返回实际截断的结果数量与
/// 前后估算。输入未超出预算时原样返回（不触碰任何输出）。
pub(crate) fn apply_single_step_tool_budget(
    calls: &[(String, serde_json::Value)],
    outputs: &mut [String],
    context_window: Option<u32>,
) -> StepToolBudgetReport {
    let budget_tokens = single_step_tool_budget_tokens(context_window);
    let count = calls.len().min(outputs.len());
    let costs: Vec<u64> = outputs[..count]
        .iter()
        .map(|output| estimate_tokens(output))
        .collect();
    let original_tokens = costs
        .iter()
        .fold(0u64, |sum, cost| sum.saturating_add(*cost));
    let mut report = StepToolBudgetReport {
        budget_tokens,
        original_tokens,
        final_tokens: original_tokens,
        truncated_results: 0,
    };
    if count == 0 || original_tokens <= budget_tokens {
        return report;
    }

    let mut remaining = budget_tokens;
    let reserve_each = SHORT_NOTICE_RESERVE_TOKENS;
    if budget_tokens < reserve_each.saturating_mul(count as u64) {
        // 极端小窗口：连每个结果一份最短提示都放不下，只能按预算均分；
        // 分到 0 的结果属于预算耗尽，才允许返回空结果。
        let share = budget_tokens / count as u64;
        for (index, output) in outputs[..count].iter_mut().enumerate() {
            let allocation = if index + 1 == count {
                remaining
            } else {
                share.min(remaining)
            };
            remaining = remaining.saturating_sub(allocation);
            let cost = costs[index];
            if cost > allocation {
                *output =
                    truncate_output(&calls[index].0, &calls[index].1, output, cost, allocation);
                report.truncated_results += 1;
            }
        }
    } else {
        for (index, output) in outputs[..count].iter_mut().enumerate() {
            let later = (count - index - 1) as u64;
            let available = remaining.saturating_sub(later.saturating_mul(reserve_each));
            let cost = costs[index];
            if cost <= available {
                remaining = remaining.saturating_sub(cost);
                continue;
            }
            *output = truncate_output(&calls[index].0, &calls[index].1, output, cost, available);
            report.truncated_results += 1;
            remaining = remaining.saturating_sub(available);
        }
    }
    report.final_tokens = outputs[..count]
        .iter()
        .map(|output| estimate_tokens(output))
        .fold(0u64, |sum, cost| sum.saturating_add(cost));
    report
}

fn truncate_output(
    call_name: &str,
    _input: &serde_json::Value,
    output: &str,
    original_tokens: u64,
    allocation_tokens: u64,
) -> String {
    let allowed_chars = usize::try_from(allocation_tokens.saturating_mul(4)).unwrap_or(usize::MAX);
    if allowed_chars == 0 || output.is_empty() {
        return String::new();
    }
    if original_tokens <= allocation_tokens {
        return output.to_owned();
    }
    if call_name.eq_ignore_ascii_case("Read") {
        if let Some(truncated) = truncate_read_lines(output, original_tokens, allowed_chars) {
            return truncated;
        }
    }
    truncate_generic(output, original_tokens, allowed_chars)
}

fn numbered_line(line: &str) -> Option<usize> {
    let (prefix, _) = line.split_once('\t')?;
    if prefix.is_empty() || !prefix.chars().all(|c| c == ' ' || c.is_ascii_digit()) {
        return None;
    }
    prefix
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|number| *number > 0)
}

fn truncate_read_lines(output: &str, original_tokens: u64, allowed_chars: usize) -> Option<String> {
    let lines: Vec<(usize, &str)> = output
        .split('\n')
        .take_while(|line| numbered_line(line).is_some())
        .map(|line| {
            (
                numbered_line(line).expect("take_while checked numbered lines"),
                line,
            )
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    let total_lines = lines.len();
    for keep in (1..=total_lines).rev() {
        let content = lines[..keep]
            .iter()
            .map(|(_, line)| *line)
            .collect::<Vec<_>>()
            .join("\n");
        let first = lines[0].0;
        let last = lines[keep - 1].0;
        let next_offset = last.saturating_add(1);
        let remaining_lines = total_lines.saturating_sub(keep);
        let shown_tokens = estimate_tokens(&content);
        let Some(marker) = read_truncation_marker(
            first,
            last,
            total_lines,
            next_offset,
            remaining_lines,
            shown_tokens,
            original_tokens,
            allowed_chars.saturating_sub(content.chars().count()),
        ) else {
            continue;
        };
        if content
            .chars()
            .count()
            .saturating_add(marker.chars().count())
            <= allowed_chars
        {
            return Some(format!("{content}{marker}"));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn read_truncation_marker(
    first: usize,
    last: usize,
    total_lines: usize,
    next_offset: usize,
    remaining_lines: usize,
    shown_tokens: u64,
    original_tokens: u64,
    max_chars: usize,
) -> Option<String> {
    if remaining_lines == 0 {
        let all_shown = format!(
            "\n[Tool output truncated by single-step budget: showed lines {first}..={last} of {total_lines}; \
             showed {shown_tokens}/{original_tokens} tokens; trailing text omitted.]"
        );
        return (all_shown.chars().count() <= max_chars).then_some(all_shown);
    }
    let verbose = format!(
        "\n[Tool output truncated by single-step budget: showed lines {first}..={last} of {total_lines} \
         ({remaining_lines} remaining); showed {shown_tokens}/{original_tokens} tokens; continue with Read \
         offset={next_offset}, limit={remaining_lines} or edit the shown lines.]"
    );
    if verbose.chars().count() <= max_chars {
        return Some(verbose);
    }
    let compact = format!(
        "\n[truncated: lines {first}..={last} of {total_lines}; {shown_tokens}/{original_tokens} tokens; \
         continue with Read offset={next_offset}, limit={remaining_lines} or edit shown lines]"
    );
    if compact.chars().count() <= max_chars {
        return Some(compact);
    }
    let shortest = format!(
        "\n[truncated: lines {first}..={last} of {total_lines}; {shown_tokens}/{original_tokens} tokens; Read offset={next_offset} limit={remaining_lines}]"
    );
    (shortest.chars().count() <= max_chars).then_some(shortest)
}

fn truncate_generic(output: &str, original_tokens: u64, allowed_chars: usize) -> String {
    if allowed_chars == 0 {
        return String::new();
    }
    let full = |shown: u64| {
        format!(
            "\n[Tool output truncated by single-step budget: showed {shown}/{original_tokens} tokens; narrow the range or call this tool in smaller steps.]"
        )
    };
    let short = |shown: u64| {
        format!(
            "\n[truncated by single-step budget: {shown}/{original_tokens} tokens shown; narrow range or split calls]"
        )
    };
    let minimal = |shown: u64| format!("\n[truncated {shown}/{original_tokens} tokens]");
    let fit = |builder: &dyn Fn(u64) -> String| -> Option<(usize, String)> {
        // 先按标记最大长度估算正文预算，再循环收紧直到总字符数落入上限。
        let marker_max = builder(original_tokens).chars().count();
        if allowed_chars <= marker_max {
            return None;
        }
        let mut prefix_chars = allowed_chars - marker_max;
        loop {
            let prefix: String = output.chars().take(prefix_chars).collect();
            let shown = estimate_tokens(&prefix);
            let marker = builder(shown);
            let total = prefix
                .chars()
                .count()
                .saturating_add(marker.chars().count());
            if total <= allowed_chars {
                return Some((prefix_chars, format!("{prefix}{marker}")));
            }
            let excess = total - allowed_chars;
            if prefix_chars <= excess {
                return None;
            }
            prefix_chars -= excess;
        }
    };
    let full_fit = fit(&full);
    // 只有留得下足够正文时才使用完整提示；空间紧张时优先更短但仍带范围的提示，
    // 避免更长的提示文案反而把正文挤成无信息前缀。
    if let Some((prefix_chars, text)) = &full_fit {
        if *prefix_chars >= 64 {
            return text.clone();
        }
    }
    let short_fit = fit(&short);
    if let Some((_, text)) = short_fit {
        return text;
    }
    if let Some((_, text)) = full_fit {
        return text;
    }
    if let Some((_, text)) = fit(&minimal) {
        return text;
    }
    // 预算耗尽到连最短提示都放不下：仍尽量给出简短截断提示，不伪造完整结果。
    let notice = "[truncated]";
    if notice.chars().count() <= allowed_chars {
        return notice.to_string();
    }
    output.chars().take(allowed_chars).collect()
}

#[cfg(test)]
#[path = "tool_output_budget_test.rs"]
mod tests;
