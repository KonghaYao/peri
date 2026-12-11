use std::collections::HashMap;

use peri_acp_types::meta_harness::{BUILTIN_INSTANCE_POLICY_KEYS, MIDDLEWARE_NAMES};

use super::unknown_profile_slots_in;
use super::warn_unknown_profile_slots;
use super::AppConfig;
use super::PeriConfig;
use super::ProfileConfig;
use super::Profiles;
use super::ProviderAuthConfig;
use super::ProviderConfig;
use super::ProviderModels;

use super::{all_middleware_disabled, legacy_compact_keys_in};

mod extract_overrides;
mod merge_workspace;
mod meta_harness;
mod meta_harness_policy;
mod provider_profile;
mod validation;

/// 「已知 MetaHarness 键全集」= 链槽位名 ∪ builtin 旧策略键（兼容 adapter）∪ v5 能力名。
///
/// 测试用它构造「全关」输入：三张表都进入关闭集，保险丝判定面缺项即失败。
fn all_known_middleware_keys() -> Vec<&'static str> {
    MIDDLEWARE_NAMES
        .iter()
        .chain(BUILTIN_INSTANCE_POLICY_KEYS.iter())
        .copied()
        .chain(
            peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES
                .iter()
                .map(|capability| capability.name),
        )
        .collect()
}

fn make_global() -> AppConfig {
    AppConfig {
        active_alias: "sonnet".to_string(),
        providers: vec![ProviderConfig {
            id: "openai-1".to_string(),
            provider_type: "openai".to_string(),
            api_key: "sk-global".to_string(),
            ..Default::default()
        }],
        profiles: Profiles {
            sonnet: ProfileConfig {
                effort: "medium".to_string(),
                ..Default::default()
            },
            ..Default::default()
        },
        language: Some("zh".to_string()),
        ..Default::default()
    }
}

// ─── meta_harness（设计 §2.1）───────────────────────────────────────────────

fn mh(entries: &[(&str, bool)]) -> HashMap<String, bool> {
    entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

// ─── extract_overrides（与 merge_overrides 严格互逆，分层写回契约）─────────

/// roundtrip 恒等式：merge(global, extract(merge(global, ws), global)) == merge(global, ws)
fn assert_roundtrip(global: &AppConfig, ws: &AppConfig) {
    let mut merged = global.clone();
    merged.merge_overrides(ws.clone());
    let extracted = merged.extract_overrides(global);
    let mut back = global.clone();
    back.merge_overrides(extracted);
    assert_eq!(
        back, merged,
        "extract 必须与 merge 严格互逆（分层写回 roundtrip 破坏）"
    );
}
