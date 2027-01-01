//! Provider 适配器已将缓存计入输入。Langfuse 的扁平用量要求各分项互斥。

use langfuse_client::types::UsageDetails;
use peri_model::TokenUsage;

fn cache_tokens(usage: &TokenUsage) -> i64 {
    i64::from(usage.cache_creation_input_tokens.unwrap_or_default())
        + i64::from(usage.cache_read_input_tokens.unwrap_or_default())
}

pub(super) fn valid_cache_counts(usage: &TokenUsage) -> bool {
    cache_tokens(usage) <= i64::from(usage.input_tokens)
}

pub(super) fn build_usage_details(usage: &TokenUsage) -> UsageDetails {
    let input = i64::from(usage.input_tokens);
    let output = i64::from(usage.output_tokens);
    let mut details = UsageDetails::from([
        ("input".into(), input),
        ("output".into(), output),
        ("total".into(), input + output),
    ]);
    // 分项与总数冲突时保留模型报告的总用量，不推算虚构的缓存拆分。
    if valid_cache_counts(usage) {
        details.insert("input".into(), input - cache_tokens(usage));
        if let Some(read) = usage.cache_read_input_tokens {
            details.insert("cache_read_input_tokens".into(), i64::from(read));
        }
        if let Some(created) = usage.cache_creation_input_tokens {
            details.insert("cache_creation_input_tokens".into(), i64::from(created));
        }
    }
    details
}

#[cfg(test)]
#[path = "usage_test.rs"]
mod tests;
