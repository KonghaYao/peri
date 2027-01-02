use super::apply_single_step_tool_budget;

fn estimate_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

fn total_tokens(outputs: &[String]) -> u64 {
    outputs
        .iter()
        .map(|output| estimate_tokens(output))
        .fold(0, u64::saturating_add)
}

fn read_calls(count: usize) -> Vec<(String, serde_json::Value)> {
    (0..count)
        .map(|index| {
            (
                "Read".to_string(),
                serde_json::json!({"file_path": format!("src/file-{index}.rs")}),
            )
        })
        .collect()
}

fn numbered_read_output(index: usize, lines: usize, line_chars: usize) -> String {
    (1..=lines)
        .map(|line| {
            let prefix = format!("{:>6}\t", line);
            let marker = format!("r{index}-{line} ");
            let padding = line_chars.saturating_sub(marker.chars().count());
            format!("{prefix}{marker}{}", "x".repeat(padding))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_marker_number(output: &str, marker: &str) -> Option<usize> {
    let start = output.find(marker)? + marker.len();
    let digits: String = output[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

#[test]
fn small_tool_outputs_stay_unchanged() {
    let calls = read_calls(2);
    let mut outputs = vec!["ok".to_string(), "short result".to_string()];
    let original = outputs.clone();
    let report = apply_single_step_tool_budget(&calls, &mut outputs, Some(200_000));
    assert_eq!(outputs, original);
    assert_eq!(report.truncated_results, 0);
    assert_eq!(report.budget_tokens, 8_000);
    assert_eq!(report.original_tokens, report.final_tokens);
}

#[test]
fn sixty_four_k_parallel_read_batch_is_bounded_with_pairs_intact() {
    let calls = read_calls(8);
    let mut outputs: Vec<String> = (0..8)
        .map(|index| numbered_read_output(index, 90, 50))
        .collect();
    let original_tokens = total_tokens(&outputs);
    assert!(
        original_tokens > 6_400,
        "fixture must exceed the step budget"
    );
    let report = apply_single_step_tool_budget(&calls, &mut outputs, Some(64_000));
    assert_eq!(report.budget_tokens, 6_400);
    assert!(report.truncated_results > 0);
    assert!(
        total_tokens(&outputs) <= 6_400,
        "final={} must stay within the single-step budget",
        total_tokens(&outputs)
    );
    assert_eq!(outputs.len(), calls.len(), "every call keeps its result");
    for (index, output) in outputs.iter().enumerate() {
        assert!(
            output.contains(&format!("     1\tr{index}-1 ")),
            "result #{index} must retain useful visible content: {output}"
        );
    }
    let truncated: Vec<&String> = outputs
        .iter()
        .filter(|output| output.contains("truncated"))
        .collect();
    assert!(!truncated.is_empty());
    for output in &truncated {
        assert!(
            output.contains("Read offset="),
            "truncated Read result must suggest the next offset: {output}"
        );
        assert!(output.contains("limit="));
        assert!(output.contains("tokens"));
    }
}

#[test]
fn read_truncation_suggests_exact_next_offset_and_limit() {
    let calls = read_calls(8);
    let mut outputs: Vec<String> = (0..8)
        .map(|index| numbered_read_output(index, 100, 50))
        .collect();
    apply_single_step_tool_budget(&calls, &mut outputs, Some(32_000));
    let truncated = outputs
        .iter()
        .find(|output| output.contains("Read offset="))
        .expect("at least one Read result must be truncated with a continuation hint");
    let last_line = truncated
        .lines()
        .take_while(|line| {
            line.split_once('\t')
                .and_then(|(prefix, _)| prefix.trim().parse::<usize>().ok())
                .is_some()
        })
        .last()
        .and_then(|line| line.split_once('\t'))
        .and_then(|(prefix, _)| prefix.trim().parse::<usize>().ok())
        .expect("kept lines remain numbered");
    let next_offset =
        parse_marker_number(truncated, "offset=").expect("marker must carry the next offset");
    assert_eq!(next_offset, last_line + 1);
    let limit = parse_marker_number(truncated, "limit=").expect("marker must carry a limit");
    assert!(limit > 0);
    assert!(
        truncated.contains("edit the shown lines")
            || truncated.contains("edit shown lines")
            || truncated.contains("Read offset="),
        "Read marker must give actionable continuation: {truncated}"
    );
}

#[test]
fn thirty_two_k_large_parallel_batch_stays_within_step_budget() {
    let calls = read_calls(20);
    let mut outputs: Vec<String> = (0..20)
        .map(|index| numbered_read_output(index, 90, 50))
        .collect();
    assert!(total_tokens(&outputs) > 3_200);
    let report = apply_single_step_tool_budget(&calls, &mut outputs, Some(32_000));
    assert_eq!(report.budget_tokens, 3_200);
    assert!(report.truncated_results > 0);
    assert!(total_tokens(&outputs) <= 3_200);
    for output in &outputs {
        assert!(
            !output.is_empty(),
            "budget exhaustion must not silently drop a result message"
        );
    }
}

#[test]
fn exhausted_tool_budget_returns_short_guidance_not_empty_success() {
    let calls = read_calls(8);
    let mut outputs: Vec<String> = (0..8)
        .map(|index| numbered_read_output(index, 50, 50))
        .collect();
    let report = apply_single_step_tool_budget(&calls, &mut outputs, Some(32_000));
    assert_eq!(report.budget_tokens, 3_200);
    // 前几个结果按调用顺序保留完整正文或较长前缀，后面的结果拿到最短提示。
    let later = outputs.last().expect("last result exists");
    assert!(!later.is_empty());
    assert!(
        later.contains("truncated")
            || later.contains("Read offset=")
            || later.chars().count() <= 128,
        "exhausted result must carry a bounded marker or prefix: {later}"
    );
    assert!(total_tokens(&outputs) <= 3_200);
    // 真到预算耗尽（窗口极小）才允许空结果，且总输出仍不超预算。
    let mut tiny = vec!["x".repeat(400); 8];
    let tiny_report = apply_single_step_tool_budget(&read_calls(8), &mut tiny, Some(70));
    assert_eq!(tiny_report.budget_tokens, 7);
    assert!(total_tokens(&tiny) <= 7);
}

#[test]
fn generic_tool_output_truncation_keeps_utf8_prefix_and_marker() {
    let calls = vec![
        (
            "Bash".to_string(),
            serde_json::json!({"command": "cat big.log"}),
        ),
        ("Grep".to_string(), serde_json::json!({"pattern": "needle"})),
    ];
    let mut outputs = vec![
        format!("HEADER {}", "界".repeat(40_000)),
        "small grep result".to_string(),
    ];
    let report = apply_single_step_tool_budget(&calls, &mut outputs, Some(64_000));
    assert_eq!(report.budget_tokens, 6_400);
    assert!(report.truncated_results >= 1);
    assert!(total_tokens(&outputs) <= 6_400);
    assert!(outputs[0].starts_with("HEADER "));
    assert!(
        outputs[0].contains("truncated by single-step budget")
            || outputs[0].contains("Tool output truncated by single-step budget"),
        "generic truncation must carry a clear marker"
    );
    assert!(outputs[0].contains("tokens"));
    assert_eq!(outputs[1], "small grep result");
}
