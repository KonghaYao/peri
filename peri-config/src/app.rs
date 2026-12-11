use std::collections::{BTreeMap, HashMap, HashSet};

use peri_acp_types::meta_harness::{
    BUILTIN_INSTANCE_POLICY_KEYS, BUILT_IN_SUBAGENTS_KEY, MIDDLEWARE_NAMES, PREDICTION_KEY,
    SECTION_IDS, SESSION_TITLE_KEY,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::mcp_registries::McpRegistrySourceConfig;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PeriConfig {
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    #[serde(default)]
    pub config: AppConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProviderModels {
    #[serde(default)]
    pub opus: String,
    #[serde(default)]
    pub sonnet: String,
    #[serde(default)]
    pub haiku: String,
    #[serde(default)]
    pub fable: String,
}

impl ProviderModels {
    pub fn model(&self, alias: &str) -> Option<&str> {
        match alias.to_lowercase().as_str() {
            "opus" => Some(&self.opus),
            "sonnet" => Some(&self.sonnet),
            "haiku" => Some(&self.haiku),
            "fable" => Some(if self.fable.is_empty() {
                &self.opus
            } else {
                &self.fable
            }),
            _ => None,
        }
    }
}

fn default_alias() -> String {
    "opus".to_owned()
}

fn default_profile_effort() -> String {
    "xhigh".to_owned()
}

fn default_profile_max_tokens() -> u32 {
    32000
}

fn is_default_effort(value: &str) -> bool {
    *value == default_profile_effort()
}

fn is_default_max_tokens(value: &u32) -> bool {
    *value == default_profile_max_tokens()
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileConfig {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(
        default = "default_profile_effort",
        skip_serializing_if = "is_default_effort"
    )]
    pub effort: String,
    #[serde(
        default = "default_profile_max_tokens",
        skip_serializing_if = "is_default_max_tokens"
    )]
    pub max_tokens: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub context_1m: bool,
    /// Exact model capacity, required for Responses profiles; never inferred from a model name.
    #[serde(
        rename = "contextWindow",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub context_window: Option<u32>,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            provider: String::new(),
            model: None,
            effort: default_profile_effort(),
            max_tokens: default_profile_max_tokens(),
            context_1m: false,
            context_window: None,
        }
    }
}

impl ProfileConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Profiles {
    #[serde(default, skip_serializing_if = "ProfileConfig::is_default")]
    pub fable: ProfileConfig,
    #[serde(default, skip_serializing_if = "ProfileConfig::is_default")]
    pub opus: ProfileConfig,
    #[serde(default, skip_serializing_if = "ProfileConfig::is_default")]
    pub sonnet: ProfileConfig,
    #[serde(default, skip_serializing_if = "ProfileConfig::is_default")]
    pub haiku: ProfileConfig,
}

impl Profiles {
    pub const ALL: [&'static str; 4] = ["fable", "opus", "sonnet", "haiku"];

    /// 已知槽中声明了任何非默认值的条目，按 [`Self::ALL`] 顺序。
    ///
    /// 消费方（OpenAI 直通、会话预检）必须用它与 ACP 共用同一份槽集合，
    /// 不得自行把 `profiles` 当任意 map 解析。
    pub fn configured(&self) -> impl Iterator<Item = (&'static str, &ProfileConfig)> + '_ {
        Self::ALL.into_iter().filter_map(move |alias| {
            let profile = self.get(alias)?;
            (!profile.is_default()).then_some((alias, profile))
        })
    }

    pub fn get(&self, alias: &str) -> Option<&ProfileConfig> {
        match alias.to_lowercase().as_str() {
            "fable" => Some(&self.fable),
            "opus" => Some(&self.opus),
            "sonnet" => Some(&self.sonnet),
            "haiku" => Some(&self.haiku),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, alias: &str) -> Option<&mut ProfileConfig> {
        match alias.to_lowercase().as_str() {
            "fable" => Some(&mut self.fable),
            "opus" => Some(&mut self.opus),
            "sonnet" => Some(&mut self.sonnet),
            "haiku" => Some(&mut self.haiku),
            _ => None,
        }
    }
}

/// `config.betas`：flag id → bool 的稀疏覆盖表（序列化形状即 `{"<id>": true}`）。
///
/// 键必须在 ACP 注册表或本 crate 的 TUI 本地 beta 白名单内；未知键在解析后由
/// [`Self::validate`] 从内存剔除并 warn（不进入快照、投影与面板），磁盘残留键在
/// 下一次经权威保存路径写回时清理。值必须是 bool：非 bool 使该来源解析失败，
/// 不静默降级。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct BetasConfig {
    pub overrides: BTreeMap<String, bool>,
}

impl BetasConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.overrides.is_empty()
    }

    /// 已覆盖条目的值（未覆盖返回 `None`，与显式 `false` 区分）。
    ///
    /// 规范键缺失时回退旧 `kanban-v1`（只读兼容；下一次权威保存会清理旧键）。
    pub fn get(&self, id: &str) -> Option<bool> {
        let canonical = peri_acp_types::beta_flags::canonical_id(id).unwrap_or(id);
        self.overrides.get(canonical).copied().or_else(|| {
            (canonical == peri_acp_types::beta_flags::COORDINATOR_V1)
                .then(|| {
                    self.overrides
                        .get(peri_acp_types::beta_flags::LEGACY_KANBAN_V1)
                        .copied()
                })
                .flatten()
        })
    }

    /// 写入覆盖（面板与装配层共用的唯一写入口）。
    ///
    /// 只写规范 id；传旧 `kanban-v1` 时归一化为 `coordinator-v1` 并删除旧键。
    pub fn set(&mut self, id: impl Into<String>, enabled: bool) {
        let id = id.into();
        let canonical = peri_acp_types::beta_flags::canonical_id(&id)
            .unwrap_or(&id)
            .to_string();
        if canonical != id {
            self.overrides.remove(&id);
        }
        self.overrides.insert(canonical, enabled);
    }

    /// 旧键迁移与未知键剔除（`validate_meta_harness` 同款语义与接入点）。
    ///
    /// 迁移只在内存发生；权威保存写回时旧键即落盘清理。新旧同时存在时新键胜出。
    pub(crate) fn validate(&mut self) {
        let mut canonical = BTreeMap::new();
        for (id, enabled) in std::mem::take(&mut self.overrides) {
            if !crate::betas::is_known(&id) {
                tracing::warn!(flag = %id, "config.betas: unknown flag id ignored");
                continue;
            }
            let target = peri_acp_types::beta_flags::canonical_id(&id)
                .unwrap_or(&id)
                .to_string();
            if target != id {
                tracing::info!(
                    from = %id,
                    to = %target,
                    "config.betas: legacy flag id migrated in memory; the next authoritative save removes the old key"
                );
            }
            if id == peri_acp_types::beta_flags::LEGACY_KANBAN_V1
                && canonical.contains_key(peri_acp_types::beta_flags::COORDINATOR_V1)
            {
                continue;
            }
            canonical.insert(target, enabled);
        }
        self.overrides = canonical;
    }
}

/// 原始配置文档里仍存在的已删除 compact 键（判定与诊断分离，判定可测）。
///
/// 在**解析类型之前**调用：类型化模型已不认识这些键，只靠反序列化无法发现它们。
#[must_use]
pub fn legacy_compact_keys_in(document: &serde_json::Value) -> Vec<&'static str> {
    let Some(compact) = document.pointer("/config/compact") else {
        return Vec::new();
    };
    peri_acp_types::compact::LEGACY_COMPACT_KEYS
        .into_iter()
        .filter(|key| compact.get(*key).is_some())
        .collect()
}

/// 对原始配置文档中已删除的 compact 键给出显式迁移诊断（当前无运行作用）。
pub fn warn_legacy_compact_keys(document: &serde_json::Value) {
    for key in legacy_compact_keys_in(document) {
        tracing::warn!(
            key,
            "compact 配置键已移除：{key} 从未参与运行，直接删除即可（本次按默认值继续，不静默换语义）"
        );
    }
}

/// 原始配置文档里仍存在、但类型化 [`Profiles`] 不认识的槽名。
///
/// 在**解析类型之前**调用：`Profiles` 只有四个命名字段，serde 会静默丢弃其余
/// 键；只靠反序列化无法发现它们。返回值只含键名，不含任何值或凭据。
#[must_use]
pub fn unknown_profile_slots_in(document: &serde_json::Value) -> Vec<String> {
    let Some(profiles) = document
        .pointer("/config/profiles")
        .and_then(serde_json::Value::as_object)
    else {
        return Vec::new();
    };
    let mut unknown: Vec<String> = profiles
        .keys()
        .filter(|key| !Profiles::ALL.contains(&key.as_str()))
        .cloned()
        .collect();
    // 稳定顺序：同一文档重复加载时日志可比对。
    unknown.sort();
    unknown
}

/// 未知 profile 槽的显式诊断：列出被忽略的键名与合法槽名。
///
/// 配置仍按默认值继续解析（不拒收、不要求迁移）；`active_alias` 指向未知槽时
/// 由 [`crate::provider::try_resolve`] 返回结构化错误，不再静默得到 `None`。
pub fn warn_unknown_profile_slots(document: &serde_json::Value) {
    let ignored = unknown_profile_slots_in(document);
    if ignored.is_empty() {
        return;
    }
    tracing::warn!(
        ignored_slots = %ignored.join(", "),
        valid_slots = %Profiles::ALL.join(", "),
        "config.profiles: unknown profile slot(s) ignored; only the fixed slots resolve"
    );
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_alias", skip_serializing_if = "String::is_empty")]
    pub active_alias: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub profiles: Profiles,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact: Option<peri_acp_types::compact::CompactConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_meta_harness",
        skip_serializing_if = "Option::is_none"
    )]
    pub meta_harness: Option<HashMap<String, bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_md_excludes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proactiveness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_cache_warning: Option<bool>,
    #[serde(default, skip_serializing_if = "BetasConfig::is_default")]
    pub betas: BetasConfig,
    /// Market 目录来源（别名 → URL / disabled）。缺省空表；有效投影见
    /// [`crate::mcp_registries::effective_mcp_registries`]，不得仅因缺省写回。
    #[serde(
        default,
        rename = "mcpRegistries",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub mcp_registries: BTreeMap<String, McpRegistrySourceConfig>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl AppConfig {
    pub fn merge_overrides(&mut self, workspace: AppConfig) {
        if !workspace.providers.is_empty() {
            let mut providers = workspace.providers;
            Self::inherit_provider_credentials(&mut providers, &self.providers);
            self.providers = providers;
        }
        if !workspace.active_alias.is_empty() {
            self.active_alias = workspace.active_alias;
        }
        for alias in Profiles::ALL {
            if let Some(override_profile) = workspace.profiles.get(alias) {
                if override_profile != &ProfileConfig::default() {
                    if let Some(profile) = self.profiles.get_mut(alias) {
                        *profile = override_profile.clone();
                    }
                }
            }
        }
        match (&mut self.meta_harness, workspace.meta_harness) {
            (Some(global), Some(overrides)) => global.extend(overrides),
            (None, Some(overrides)) => self.meta_harness = Some(overrides),
            (_, None) => {}
        }
        // beta flag 覆盖逐 key 合并（与 MetaHarness 同款）：workspace 同名键胜出，
        // 显式 false 可关闭 global 的 true；不做整体替换。
        self.betas.overrides.extend(workspace.betas.overrides);
        if workspace.env.is_some() {
            self.env = workspace.env;
        }
        if workspace.compact.is_some() {
            self.compact = workspace.compact;
        }
        if workspace.language.is_some() {
            self.language = workspace.language;
        }
        if workspace.persona.is_some() {
            self.persona = workspace.persona;
        }
        if workspace.tone.is_some() {
            self.tone = workspace.tone;
        }
        if workspace.claude_md_excludes.is_some() {
            self.claude_md_excludes = workspace.claude_md_excludes;
        }
        if workspace.proactiveness.is_some() {
            self.proactiveness = workspace.proactiveness;
        }
        if workspace.show_cache_warning.is_some() {
            self.show_cache_warning = workspace.show_cache_warning;
        }
        if !workspace.mcp_registries.is_empty() {
            self.mcp_registries = workspace.mcp_registries;
        }
        self.extra.extend(workspace.extra);
    }

    /// workspace 只保存 global 相对差异：同 id、凭据绑定上下文一致且未声明
    /// `apiKey` 的 provider 从 global 继承凭据。ChatGPT plan 以空 `apiKey`
    /// 表示，不能回填；上下文不一致时宁可不继承，避免把凭据发往其他 endpoint。
    fn inherit_provider_credentials(providers: &mut [ProviderConfig], global: &[ProviderConfig]) {
        for provider in providers {
            if !provider.api_key.is_empty()
                || matches!(provider.auth, Some(ProviderAuthConfig::ChatGptPlan { .. }))
            {
                continue;
            }
            if let Some(base) = global.iter().find(|base| {
                base.id == provider.id && Self::same_credential_binding(provider, base)
            }) {
                provider.api_key = base.api_key.clone();
            }
        }
    }

    /// 凭据只回到它原本绑定的 endpoint/认证上下文：`type`、`baseUrl` 与 `auth`
    /// （含 plan 引用）全部一致才继承；无法证明一致时不继承。
    fn same_credential_binding(provider: &ProviderConfig, base: &ProviderConfig) -> bool {
        provider.provider_type == base.provider_type
            && provider.base_url == base.base_url
            && provider.auth == base.auth
    }

    #[must_use]
    pub fn extract_overrides(&self, global: &AppConfig) -> AppConfig {
        let mut overrides = AppConfig::default();
        if self.providers != global.providers {
            overrides.providers = self
                .providers
                .iter()
                .map(|provider| {
                    let mut provider = provider.clone();
                    // 与 global 同 id 同值的 key 可能是继承/复制的全局凭据，写回时
                    // 剥离，避免凭据落进工作区；仅当 endpoint/type/auth 一致时读取期
                    // 才回填，上下文被改写的 provider 保持无密钥。
                    if !provider.api_key.is_empty()
                        && global
                            .providers
                            .iter()
                            .find(|base| base.id == provider.id)
                            .is_some_and(|base| base.api_key == provider.api_key)
                    {
                        provider.api_key.clear();
                    }
                    provider
                })
                .collect();
        }
        overrides.active_alias = self.active_alias.clone();
        for alias in Profiles::ALL {
            if self.profiles.get(alias) != global.profiles.get(alias) {
                if let Some(profile) = self.profiles.get(alias) {
                    *overrides.profiles.get_mut(alias).expect("known profile") = profile.clone();
                }
            }
        }
        if self.env != global.env {
            overrides.env = self.env.clone();
        }
        if self.compact != global.compact {
            overrides.compact = self.compact.clone();
        }
        if self.language != global.language {
            overrides.language = self.language.clone();
        }
        if self.persona != global.persona {
            overrides.persona = self.persona.clone();
        }
        if self.tone != global.tone {
            overrides.tone = self.tone.clone();
        }
        if self.claude_md_excludes != global.claude_md_excludes {
            overrides.claude_md_excludes = self.claude_md_excludes.clone();
        }
        if self.proactiveness != global.proactiveness {
            overrides.proactiveness = self.proactiveness.clone();
        }
        if self.show_cache_warning != global.show_cache_warning {
            overrides.show_cache_warning = self.show_cache_warning;
        }
        match (&self.meta_harness, &global.meta_harness) {
            (Some(current), Some(base)) => {
                let diff: HashMap<_, _> = current
                    .iter()
                    .filter(|(key, value)| base.get(*key) != Some(*value))
                    .map(|(key, value)| (key.clone(), *value))
                    .collect();
                if !diff.is_empty() {
                    overrides.meta_harness = Some(diff);
                }
            }
            (Some(current), None) => overrides.meta_harness = Some(current.clone()),
            (None, _) => {}
        }
        // beta flag 差异提取（与 MetaHarness 同款：只写与 global 不同的键）。
        overrides.betas.overrides = self
            .betas
            .overrides
            .iter()
            .filter(|(id, enabled)| global.betas.get(id) != Some(**enabled))
            .map(|(id, enabled)| (id.clone(), *enabled))
            .collect();
        if self.mcp_registries != global.mcp_registries {
            overrides.mcp_registries = self.mcp_registries.clone();
        }
        overrides.extra = self
            .extra
            .iter()
            .filter(|(key, value)| global.extra.get(*key) != Some(*value))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        overrides
    }

    /// 解析后校验全部覆盖键（MetaHarness + beta flags）：未知键从内存剔除并 warn。
    pub(crate) fn validate_overrides(&mut self) {
        self.validate_meta_harness();
        self.betas.validate();
    }

    pub(crate) fn validate_meta_harness(&mut self) {
        let Some(map) = self.meta_harness.as_mut() else {
            return;
        };
        let known: HashSet<&str> = SECTION_IDS
            .iter()
            .chain(MIDDLEWARE_NAMES.iter())
            .chain(BUILTIN_INSTANCE_POLICY_KEYS.iter())
            .copied()
            .chain(std::iter::once(BUILT_IN_SUBAGENTS_KEY))
            .chain([SESSION_TITLE_KEY, PREDICTION_KEY])
            // v5 能力名是 builtin 能力的开关身份；旧 `*Middleware` 键保留为
            // 确定性映射的兼容 adapter（#409 §8.6），M4 清理时删除。
            .chain(
                peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES
                    .iter()
                    .map(|capability| capability.name),
            )
            .collect();
        map.retain(|key, _| {
            if known.contains(key.as_str()) {
                if peri_acp_types::builtin_mcp::capability_of_legacy_policy_key(key).is_ok() {
                    tracing::warn!(
                        key = %key,
                        "meta_harness: legacy builtin policy key mapped to its capability; \
                         use the capability name (retired at M4)"
                    );
                }
                true
            } else {
                tracing::warn!(key = %key, "meta_harness: unknown key ignored");
                false
            }
        });
        if all_middleware_disabled(map) {
            tracing::warn!(
                middleware_count = MIDDLEWARE_NAMES.len()
                    + peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES.len(),
                "meta_harness: ALL middleware disabled — every tool/hook/section holder \
                 will be unavailable; if this was not intentional, remove the meta_harness \
                 keys from settings.json"
            );
        }
    }
}

fn all_middleware_disabled(map: &HashMap<String, bool>) -> bool {
    MIDDLEWARE_NAMES
        .iter()
        .all(|name| map.get(*name).copied() == Some(false))
        && peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES
            .iter()
            .all(|capability| {
                [capability.name, capability.legacy_policy_key]
                    .iter()
                    .any(|key| map.get(*key).copied() == Some(false))
            })
}

/// Keep duplicate keys observable before JSON is collected into a map.
fn deserialize_meta_harness<'de, D>(
    deserializer: D,
) -> Result<Option<HashMap<String, bool>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct UniqueSwitches;
    impl<'de> serde::de::Visitor<'de> for UniqueSwitches {
        type Value = HashMap<String, bool>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a map of unique MetaHarness keys to booleans")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut switches = HashMap::new();
            while let Some((key, enabled)) = map.next_entry::<String, bool>()? {
                match switches.entry(key) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(enabled);
                    }
                    std::collections::hash_map::Entry::Occupied(slot) => {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate meta_harness key '{}'",
                            slot.key()
                        )));
                    }
                }
            }
            Ok(switches)
        }
    }
    #[derive(Deserialize)]
    struct Switches(#[serde(deserialize_with = "unique")] HashMap<String, bool>);
    fn unique<'de, D: serde::Deserializer<'de>>(d: D) -> Result<HashMap<String, bool>, D::Error> {
        d.deserialize_map(UniqueSwitches)
    }
    Ok(Option::<Switches>::deserialize(deserializer)?.map(|switches| switches.0))
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            active_alias: String::new(),
            providers: Vec::new(),
            profiles: Profiles::default(),
            env: None,
            compact: None,
            language: None,
            persona: None,
            tone: None,
            meta_harness: None,
            claude_md_excludes: None,
            proactiveness: None,
            show_cache_warning: None,
            betas: BetasConfig::default(),
            mcp_registries: BTreeMap::new(),
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ProviderConfig {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default)]
    pub provider_type: String,
    #[serde(rename = "apiKey", default)]
    pub api_key: String,
    #[serde(rename = "baseUrl", default)]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ProviderAuthConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub models: ProviderModels,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Responses authentication is selected explicitly. Subscription credentials stay in
/// the credentials capability; settings contain only a store/account reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderAuthConfig {
    ApiKey,
    #[serde(rename = "chatgpt_plan")]
    ChatGptPlan {
        store: std::path::PathBuf,
        account: String,
        subject: String,
        #[serde(rename = "clientId")]
        client_id: String,
    },
}

impl ProviderConfig {
    #[must_use]
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

#[cfg(test)]
#[path = "app_test/mod.rs"]
mod tests;

#[cfg(test)]
#[path = "app_betas_test.rs"]
mod betas_tests;
