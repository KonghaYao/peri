use serde_json::json;

use super::*;

/// One observation that carried a provider token count.
fn reported(
    input: u64,
    output: u64,
    read: Option<u64>,
    creation: Option<u64>,
    request_id: &str,
) -> UsageSample {
    UsageSample {
        context_used: Some(input),
        context_size: Some(200_000),
        tokens: Some(TokenSample {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: read,
            cache_creation_tokens: creation,
        }),
        call_observed: true,
        model: Some("claude-test".to_owned()),
        request_id: Some(request_id.to_owned()),
        stop_reason: None,
    }
}

/// One call receipt: the host observed a call but the provider reported no
/// usage (`tokensReported=false`). Context placeholders are deliberately absent.
fn receipt(request_id: &str) -> UsageSample {
    UsageSample {
        context_used: None,
        context_size: None,
        tokens: None,
        call_observed: true,
        model: Some("claude-test".to_owned()),
        request_id: Some(request_id.to_owned()),
        stop_reason: None,
    }
}

fn observe_all(samples: &[UsageSample]) -> TurnUsage {
    let mut usage = TurnUsage::default();
    for sample in samples {
        usage.observe(sample);
    }
    usage
}

fn coverage_of(usage: &TurnUsage) -> Option<Value> {
    usage
        .to_json()
        .and_then(|value| value.get("coverage").cloned())
}

// ─── 四组输入（§3.1）────────────────────────────────────────────────────────

#[test]
fn two_calls_without_usage_report_calls_as_missing_not_zero() {
    // A：缺失 / 缺失。calls 缺省（不是 0），model_calls=2，total 缺省，
    // coverage=none —— A 与 B 的差异必须同时体现在这三处。
    let usage = observe_all(&[receipt("req-1"), receipt("req-2")]);

    assert_eq!(usage.calls, None, "没有一次上报 token，calls 必须缺省");
    assert_eq!(usage.model_calls, Some(2), "两次调用都必须计入 model_calls");
    assert_eq!(usage.total_tokens, None, "没有上报就不能写 0");
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.output_tokens, None);
    assert_eq!(usage.cache_read_tokens, None);
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.coverage(), Some(UsageCoverage::NoReported));

    let value = usage.to_json().expect("call receipts are a usage fact");
    assert_eq!(value["coverage"], json!("none"));
    assert_eq!(value["model_calls"], json!(2));
    assert_eq!(value["model"], json!("claude-test"));
    assert_eq!(value["request_id"], json!("req-2"));
    assert_eq!(value["request_ids"], json!(["req-1", "req-2"]));
    for key in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_creation_tokens",
        "total_tokens",
        "calls",
    ] {
        assert!(
            value.get(key).is_none(),
            "`{key}` must be absent instead of a fabricated zero: {value}"
        );
    }
}

#[test]
fn two_explicit_zero_reports_stay_complete_with_zero_total() {
    // B：0/0。显式 0 与缺失必须可区分：calls=2、total=0、coverage=complete。
    let usage = observe_all(&[
        reported(0, 0, None, None, "req-1"),
        reported(0, 0, None, None, "req-2"),
    ]);

    assert_eq!(usage.calls, Some(2), "显式 0 是有效上报，calls 必须计数");
    assert_eq!(usage.model_calls, Some(2));
    assert_eq!(usage.total_tokens, Some(0), "明确上报的 0 必须写成 0");
    assert_eq!(usage.input_tokens, Some(0));
    assert_eq!(usage.output_tokens, Some(0));
    assert_eq!(usage.cache_read_tokens, None, "cache 未提供时键必须缺失");
    assert_eq!(usage.coverage(), Some(UsageCoverage::Complete));

    let value = usage.to_json().expect("usage");
    assert_eq!(value["coverage"], json!("complete"));
    assert_eq!(value["calls"], json!(2));
    assert_eq!(value["total_tokens"], json!(0));
    assert!(
        value.get("cache_read_tokens").is_none(),
        "cache 缺失不得写成 0: {value}"
    );
}

#[test]
fn one_missing_and_one_reported_call_is_partial() {
    // C：缺失 / 33。calls=1（旧语义务）、model_calls=2、total=33、partial。
    let usage = observe_all(&[receipt("req-1"), reported(30, 3, None, None, "req-2")]);

    assert_eq!(usage.calls, Some(1), "只有一次携带 token 的调用");
    assert_eq!(usage.model_calls, Some(2));
    assert_eq!(usage.total_tokens, Some(33));
    assert_eq!(usage.coverage(), Some(UsageCoverage::Partial));
    assert_eq!(usage.request_id.as_deref(), Some("req-2"));
    assert_eq!(
        usage.request_ids.as_deref(),
        Some(["req-1".to_owned(), "req-2".to_owned()].as_slice())
    );

    let value = usage.to_json().expect("usage");
    assert_eq!(value["coverage"], json!("partial"));
    assert_eq!(value["calls"], json!(1));
    assert_eq!(value["model_calls"], json!(2));
    assert_eq!(value["total_tokens"], json!(33));
    assert!(value["input_tokens"].as_u64().unwrap() <= 33);
}

#[test]
fn two_reported_calls_add_up_and_stay_complete() {
    // D：22 / 33。calls=2、model_calls=2、total=55、complete。
    let usage = observe_all(&[
        reported(22, 0, None, None, "req-1"),
        reported(30, 3, None, None, "req-2"),
    ]);

    assert_eq!(usage.calls, Some(2));
    assert_eq!(usage.model_calls, Some(2));
    assert_eq!(usage.total_tokens, Some(55));
    assert_eq!(usage.coverage(), Some(UsageCoverage::Complete));
    assert_eq!(usage.request_ids.as_ref().map(Vec::len), Some(2));
    assert_eq!(usage.request_id.as_deref(), Some("req-2"));
}

#[test]
fn a_missing_usage_call_with_an_id_only_adds_model_calls_and_request_ids() {
    let mut usage = TurnUsage::default();
    usage.observe(&receipt("req-only"));

    assert_eq!(usage.calls, None);
    assert_eq!(usage.model_calls, Some(1));
    assert_eq!(usage.request_id.as_deref(), Some("req-only"));
    assert_eq!(
        usage.request_ids.as_deref(),
        Some(["req-only".to_owned()].as_slice())
    );
    assert_eq!(usage.total_tokens, None);
}

// ─── cache 缺失 vs 显式 0 ───────────────────────────────────────────────────

#[test]
fn cache_missing_and_explicit_zero_stay_distinguishable() {
    let missing = observe_all(&[reported(10, 2, None, None, "req-1")]);
    let explicit_zero = observe_all(&[reported(10, 2, Some(0), Some(0), "req-1")]);

    assert_eq!(missing.total_tokens, Some(12));
    assert_eq!(explicit_zero.total_tokens, Some(12), "cache 0 不改变总数");
    assert_eq!(missing.cache_read_tokens, None);
    assert_eq!(explicit_zero.cache_read_tokens, Some(0));
    assert_eq!(missing.cache_creation_tokens, None);
    assert_eq!(explicit_zero.cache_creation_tokens, Some(0));

    let missing_value = missing.to_json().expect("usage");
    let zero_value = explicit_zero.to_json().expect("usage");
    assert!(missing_value.get("cache_read_tokens").is_none());
    assert_eq!(zero_value["cache_read_tokens"], json!(0));
    assert_eq!(zero_value["cache_creation_tokens"], json!(0));
}

#[test]
fn cache_buckets_are_subtracted_from_input_but_summed_once() {
    let mut usage = TurnUsage::default();
    usage.observe(&UsageSample {
        context_used: Some(100),
        context_size: Some(1000),
        tokens: Some(TokenSample {
            input_tokens: 40,
            output_tokens: 10,
            cache_read_tokens: Some(50),
            cache_creation_tokens: Some(0),
        }),
        call_observed: true,
        model: None,
        request_id: None,
        stop_reason: None,
    });
    assert_eq!(usage.input_tokens, Some(40));
    assert_eq!(usage.cache_read_tokens, Some(50));
    assert_eq!(usage.total_tokens, Some(100));
}

// ─── request_ids 上限 ──────────────────────────────────────────────────────

#[test]
fn request_ids_keep_the_newest_ids_and_count_the_dropped_ones() {
    let mut usage = TurnUsage::default();
    for index in 0..MAX_TURN_REQUEST_IDS + 1 {
        usage.observe(&receipt(&format!("req-{index}")));
    }

    let ids = usage.request_ids.as_ref().expect("request ids");
    assert_eq!(ids.len(), MAX_TURN_REQUEST_IDS);
    assert_eq!(ids.first().map(String::as_str), Some("req-1"));
    assert_eq!(ids.last().map(String::as_str), Some("req-32"));
    assert_eq!(usage.request_ids_omitted, Some(1));
    assert_eq!(usage.request_id.as_deref(), Some("req-32"));
    assert_eq!(usage.model_calls, Some(33));

    let value = usage.to_json().expect("usage");
    assert_eq!(value["request_ids"].as_array().map(Vec::len), Some(32));
    assert_eq!(value["request_ids_omitted"], json!(1));
}

// ─── coverage 派生 ─────────────────────────────────────────────────────────

#[test]
fn coverage_is_absent_without_any_observed_call() {
    let mut usage = TurnUsage::default();
    usage.observe(&UsageSample {
        context_used: Some(1200),
        context_size: Some(200_000),
        tokens: None,
        call_observed: false,
        model: None,
        request_id: None,
        stop_reason: None,
    });
    assert_eq!(usage.coverage(), None, "旧 host 只发上下文，不是调用事实");
    assert_eq!(usage.to_json().expect("usage").get("coverage"), None);
}

#[test]
fn a_context_only_observation_never_writes_token_or_call_counters() {
    let mut usage = TurnUsage::default();
    usage.observe(&UsageSample {
        context_used: Some(1200),
        context_size: Some(200_000),
        tokens: None,
        call_observed: false,
        model: None,
        request_id: None,
        stop_reason: None,
    });

    let value = usage.to_json().expect("context occupancy is a usage fact");
    assert_eq!(value["context_used"], json!(1200));
    assert_eq!(value["context_size"], json!(200_000));
    for key in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_creation_tokens",
        "total_tokens",
        "calls",
        "model_calls",
        "coverage",
    ] {
        assert!(
            value.get(key).is_none(),
            "`{key}` must be absent instead of a fabricated zero: {value}"
        );
    }
}

// ─── 持久化形状与旧行 ──────────────────────────────────────────────────────

#[test]
fn the_persisted_shape_is_stable_and_round_trips() {
    let mut usage = TurnUsage::default();
    usage.observe(&reported(30, 7, Some(60), Some(10), "req-1"));
    let value = usage.to_json().expect("usage");
    assert_eq!(
        value,
        json!({
            "input_tokens": 30,
            "output_tokens": 7,
            "cache_read_tokens": 60,
            "cache_creation_tokens": 10,
            "total_tokens": 107,
            "context_used": 30,
            "context_size": 200_000,
            "model": "claude-test",
            "request_id": "req-1",
            "calls": 1,
            "model_calls": 1,
            "request_ids": ["req-1"],
            "coverage": "complete",
        }),
        "snake_case keys are the persisted contract"
    );
    assert_eq!(TurnUsage::from_json(&value), Some(usage));
}

#[test]
fn a_legacy_usage_json_decodes_without_the_new_fields() {
    // 旧行没有 model_calls/request_ids/coverage：serde default 解码，新字段为 None，
    // 不重写历史值，也不推断 coverage。
    let legacy = json!({
        "input_tokens": 5,
        "output_tokens": 0,
        "total_tokens": 5,
        "calls": 1,
    });
    let usage = TurnUsage::from_json(&legacy).expect("legacy usage_json must decode");
    assert_eq!(usage.input_tokens, Some(5));
    assert_eq!(usage.calls, Some(1));
    assert_eq!(usage.model_calls, None);
    assert_eq!(usage.request_ids, None);
    assert_eq!(usage.request_ids_omitted, None);
    assert_eq!(usage.coverage(), None);
    assert_eq!(usage.to_json(), Some(legacy), "round trip is unchanged");
}

#[test]
fn an_external_coverage_key_is_ignored_and_recomputed() {
    // coverage 是派生值：外部写入的键不得参与解码，输出以计数为准。
    let value = json!({
        "model_calls": 2,
        "calls": 1,
        "coverage": "complete",
    });
    let usage = TurnUsage::from_json(&value).expect("decode");
    assert_eq!(usage.coverage(), Some(UsageCoverage::Partial));
    assert_eq!(
        usage.to_json().expect("usage")["coverage"],
        json!("partial")
    );
}

#[test]
fn an_empty_accumulator_has_no_json() {
    assert!(TurnUsage::default().is_empty());
    assert_eq!(TurnUsage::default().to_json(), None);
    assert_eq!(TurnUsage::from_json(&json!("not-an-object")), None);
}

// ─── 聚合 ─────────────────────────────────────────────────────────────────

#[test]
fn totals_absorb_turns_in_chronological_order() {
    let first = observe_all(&[reported(10, 2, Some(30), Some(5), "req-1")]);
    let second = observe_all(&[reported(4, 3, Some(40), Some(6), "req-2")]);

    let mut totals = UsageTotals::default();
    totals.absorb(&first);
    totals.absorb(&second);
    assert_eq!(totals.turns, 2);
    assert_eq!(totals.calls, 2);
    assert_eq!(totals.model_calls, Some(2));
    assert_eq!(totals.coverage, Some(UsageCoverage::Complete));
    assert_eq!(totals.turns_without_model_calls, 0);
    assert_eq!(totals.input_tokens, Some(14));
    assert_eq!(totals.output_tokens, Some(5));
    assert_eq!(totals.cache_read_tokens, Some(70));
    assert_eq!(totals.cache_creation_tokens, Some(11));
    assert_eq!(totals.total_tokens, Some(100));
    assert_eq!(totals.context_used, Some(4), "latest turn wins");
    assert_eq!(totals.model.as_deref(), Some("claude-test"));
}

#[test]
fn a_turn_with_only_call_receipts_is_not_treated_as_free() {
    // 「未知 ≠ 免费」：只含收据的 turn 仍是一个 usage 事实，参与聚合，
    // 并让 coverage 表达“有调用但没有上报”。
    let only_receipts = observe_all(&[receipt("req-1"), receipt("req-2")]);
    let mut totals = UsageTotals::default();
    totals.absorb(&only_receipts);

    assert_eq!(totals.turns, 1);
    assert_eq!(totals.calls, 0, "聚合 calls 必填，此时为 0");
    assert_eq!(totals.model_calls, Some(2));
    assert_eq!(totals.coverage, Some(UsageCoverage::NoReported));
    let value = serde_json::to_value(&totals).expect("totals");
    assert_eq!(value["coverage"], json!("none"));
    assert_eq!(value["calls"], json!(0));
    assert_eq!(value["model_calls"], json!(2));
    assert!(value.get("total_tokens").is_none(), "{value}");
}

#[test]
fn mixed_turns_report_partial_coverage() {
    let receipts = observe_all(&[receipt("req-1"), receipt("req-2")]);
    let zeroes = observe_all(&[
        reported(0, 0, None, None, "req-3"),
        reported(0, 0, None, None, "req-4"),
    ]);
    let mut totals = UsageTotals::default();
    totals.absorb(&receipts);
    totals.absorb(&zeroes);

    assert_eq!(totals.turns, 2);
    assert_eq!(totals.calls, 2);
    assert_eq!(totals.model_calls, Some(4));
    assert_eq!(totals.total_tokens, Some(0));
    assert_eq!(totals.coverage, Some(UsageCoverage::Partial));
}

#[test]
fn legacy_rows_make_the_aggregate_unknown_and_model_calls_a_lower_bound() {
    let zeroes = observe_all(&[
        reported(0, 0, None, None, "req-3"),
        reported(0, 0, None, None, "req-4"),
    ]);
    let legacy = TurnUsage::from_json(&json!({
        "input_tokens": 5,
        "total_tokens": 5,
        "calls": 1,
    }))
    .expect("legacy decode");

    let mut totals = UsageTotals::default();
    totals.absorb(&zeroes);
    totals.absorb(&legacy);

    assert_eq!(totals.turns, 2);
    assert_eq!(totals.calls, 3);
    assert_eq!(
        totals.model_calls,
        Some(2),
        "known turns only: a lower bound"
    );
    assert_eq!(totals.turns_without_model_calls, 1);
    assert_eq!(totals.coverage, Some(UsageCoverage::Unknown));
    let value = serde_json::to_value(&totals).expect("totals");
    assert_eq!(value["coverage"], json!("unknown"));
    assert_eq!(value["turns_without_model_calls"], json!(1));
}

#[test]
fn totals_skip_empty_usage_and_keep_token_keys_absent() {
    let mut totals = UsageTotals::default();
    totals.absorb(&TurnUsage::default());
    assert!(totals.is_empty());

    let mut context_only = TurnUsage::default();
    context_only.observe(&UsageSample {
        context_used: Some(5),
        context_size: Some(10),
        tokens: None,
        call_observed: false,
        model: None,
        request_id: None,
        stop_reason: None,
    });
    totals.absorb(&context_only);
    assert_eq!(totals.turns, 1);
    assert_eq!(
        totals.turns_without_model_calls, 1,
        "context-only rows carry no call fact"
    );
    let value = serde_json::to_value(&totals).expect("totals");
    assert_eq!(value["turns"], json!(1));
    assert_eq!(value["calls"], json!(0));
    assert_eq!(value["coverage"], json!("unknown"));
    assert!(value.get("input_tokens").is_none(), "{value}");
    assert!(value.get("model_calls").is_none(), "{value}");
}

#[test]
fn merging_counters_does_not_claim_a_latest_context_across_sessions() {
    let mut first = UsageTotals {
        input_tokens: Some(10),
        total_tokens: Some(10),
        turns: 1,
        calls: 1,
        model_calls: Some(1),
        context_used: Some(500),
        context_size: Some(1000),
        model: Some("a".to_owned()),
        ..UsageTotals::default()
    };
    first.coverage = first.derive_coverage();
    let second = UsageTotals {
        input_tokens: Some(20),
        total_tokens: Some(20),
        turns: 2,
        calls: 3,
        model_calls: Some(3),
        ..UsageTotals::default()
    };
    first.merge_counters(&second);
    assert_eq!(first.input_tokens, Some(30));
    assert_eq!(first.total_tokens, Some(30));
    assert_eq!(first.turns, 3);
    assert_eq!(first.calls, 4);
    assert_eq!(first.model_calls, Some(4));
    assert_eq!(first.coverage, Some(UsageCoverage::Complete));
    assert_eq!(first.context_used, Some(500));
    assert_eq!(first.model.as_deref(), Some("a"));
}

#[test]
fn merging_an_unknown_aggregate_stays_unknown() {
    let known = UsageTotals {
        turns: 1,
        calls: 1,
        model_calls: Some(1),
        coverage: Some(UsageCoverage::Complete),
        ..UsageTotals::default()
    };
    let legacy = UsageTotals {
        turns: 1,
        calls: 1,
        turns_without_model_calls: 1,
        coverage: Some(UsageCoverage::Unknown),
        ..UsageTotals::default()
    };
    let mut totals = known;
    totals.merge_counters(&legacy);
    assert_eq!(totals.turns, 2);
    assert_eq!(totals.turns_without_model_calls, 1);
    assert_eq!(totals.coverage, Some(UsageCoverage::Unknown));
}

#[test]
fn metrics_window_seconds_widen_fractional_bounds() {
    let window = MetricsWindow {
        start_time: 1_700_000_000_500_000,
        end_time: 1_700_000_060_999_999,
        limit: 10,
    };
    assert_eq!(window.second_bounds(), (1_700_000_000, 1_700_000_060));
}

#[test]
fn a_metrics_session_prefers_the_observed_model() {
    let totals = UsageTotals {
        input_tokens: Some(3),
        output_tokens: Some(4),
        cache_read_tokens: Some(5),
        cache_creation_tokens: Some(6),
        total_tokens: Some(18),
        turns: 2,
        calls: 2,
        model: Some("observed".to_owned()),
        model_calls: Some(2),
        coverage: Some(UsageCoverage::Complete),
        turns_without_model_calls: 0,
        ..UsageTotals::default()
    };
    let row = metrics_session("agent-1", &totals, Some("configured".to_owned()), "t");
    assert_eq!(row.session_id, "agent-1");
    assert_eq!(row.agent_id, "root");
    assert_eq!(row.model.as_deref(), Some("observed"));
    assert_eq!(row.total_tokens, Some(18));
    assert_eq!(row.turns, 2);
    assert_eq!(row.model_calls, Some(2));
    assert_eq!(row.coverage, Some(UsageCoverage::Complete));
    assert_eq!(row.turns_without_model_calls, 0);
    assert_eq!(row.last_active_at, "t");

    let configured = metrics_session("agent-1", &UsageTotals::default(), Some("x".into()), "t");
    assert_eq!(configured.model.as_deref(), Some("x"));
}

#[test]
fn coverage_serializes_none_as_the_wire_value_none() {
    assert_eq!(
        serde_json::to_value(UsageCoverage::NoReported).expect("coverage"),
        json!("none")
    );
    assert_eq!(
        serde_json::to_value(UsageCoverage::Unknown).expect("coverage"),
        json!("unknown")
    );
    assert_eq!(
        serde_json::to_value(UsageCoverage::Complete).expect("coverage"),
        json!("complete")
    );
    assert_eq!(
        serde_json::to_value(UsageCoverage::Partial).expect("coverage"),
        json!("partial")
    );
}

#[test]
fn coverage_of_a_receipt_only_turn_is_exposed_via_the_helper() {
    let usage = observe_all(&[receipt("req-1")]);
    assert_eq!(coverage_of(&usage), Some(json!("none")));
}
