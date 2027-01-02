use std::collections::BTreeMap;

use crate::app::{AppConfig, PeriConfig, ProfileConfig, ProviderAuthConfig, ProviderConfig};
use thiserror::Error;
use url::Url;

const DEFAULT_ANTHROPIC_MODEL: &str = "claude-sonnet-5-5";
const DEFAULT_OPENAI_MODEL: &str = "gpt-6.1-sol";
const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
const DEFAULT_CHATGPT_PLAN_CONTEXT_WINDOW: u32 = 1_000_000;

fn default_chatgpt_plan_context_window(model: &str) -> Option<u32> {
    matches!(
        model,
        "gpt-6.1-sol" | "gpt-6.1-terra" | "gpt-6-luna" | "gpt-6-astra"
    )
    .then_some(DEFAULT_CHATGPT_PLAN_CONTEXT_WINDOW)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponsesAuthentication {
    ApiKey {
        api_key: String,
    },
    ChatGptPlan {
        store: std::path::PathBuf,
        account: String,
        subject: String,
        client_id: String,
    },
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("unsupported provider type; use anthropic, openai, or openai_responses")]
    UnknownType,
    #[error("Responses requires a model and positive profile contextWindow unless the ChatGPT plan model has a supported default")]
    MissingModelCapacity,
    #[error(
        "Responses baseUrl must be an absolute HTTP(S) URL without user info, query, or fragment"
    )]
    InvalidEndpoint,
    #[error("ChatGPT plan requires an absolute credentials store, a valid account, and nonempty subject/clientId references, with no apiKey")]
    InvalidSubscriptionReference,
    #[error("ChatGPT plan requires the official https://api.openai.com/v1/responses endpoint")]
    InvalidSubscriptionEndpoint,
    #[error("auth configuration is only supported by openai_responses")]
    UnexpectedAuth,
    #[error("Responses API key mode requires apiKey; choose chatgpt_plan explicitly for subscription authentication")]
    MissingApiKey,
    #[error(
        "profile alias `{alias}` is not a known profile slot; valid slots: fable, opus, sonnet, haiku"
    )]
    UnknownProfileSlot { alias: String },
}

impl ProviderError {
    /// 稳定的机器可读原因码；不含任何凭据或上游载荷。
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Self::UnknownType => "unknown_provider_type",
            Self::MissingModelCapacity => "missing_model_capacity",
            Self::InvalidEndpoint => "invalid_endpoint",
            Self::InvalidSubscriptionReference => "invalid_subscription_reference",
            Self::InvalidSubscriptionEndpoint => "invalid_subscription_endpoint",
            Self::UnexpectedAuth => "unexpected_auth",
            Self::MissingApiKey => "missing_api_key",
            Self::UnknownProfileSlot { .. } => "unknown_profile_slot",
        }
    }

    /// 可放进 HTTP 错误 `details` 的脱敏诊断。
    ///
    /// 未知槽额外给出 `activeAlias` 与 `validSlots`；其余错误只给原因码，
    /// 不回显 endpoint、密钥或上游响应。
    #[must_use]
    pub fn failure_details(&self) -> serde_json::Value {
        match self {
            Self::UnknownProfileSlot { alias } => serde_json::json!({
                "reason": self.reason(),
                "activeAlias": alias,
                "validSlots": crate::app::Profiles::ALL,
            }),
            _ => serde_json::json!({ "reason": self.reason() }),
        }
    }
}

/// Provider-level Responses endpoint and authentication, validated independently of any
/// profile.
///
/// This is the single implementation shared by [`resolve_responses`] and configuration
/// editors: a Responses provider must be valid even before it owns a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponsesProviderAccess {
    pub endpoint: Url,
    pub auth: ResponsesAuthentication,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedProvider {
    Responses {
        auth: ResponsesAuthentication,
        endpoint: Url,
        model: String,
        effort: Option<String>,
        max_tokens: u32,
        context_window: u32,
    },
    Anthropic {
        api_key: String,
        model: String,
        base_url: Option<String>,
        effort: Option<String>,
        max_tokens: u32,
        context_1m: bool,
        context_window: u32,
    },
    OpenAi {
        api_key: String,
        model: String,
        base_url: String,
        effort: Option<String>,
        max_tokens: u32,
        context_1m: bool,
        context_window: u32,
    },
}

impl ResolvedProvider {
    #[must_use]
    pub fn effective_context_window(&self) -> u32 {
        match self {
            Self::Responses { context_window, .. }
            | Self::Anthropic { context_window, .. }
            | Self::OpenAi { context_window, .. } => *context_window,
        }
    }
}

/// 返回档位的有效容量，不要求认证已就绪，也不将默认值写回配置。
pub fn effective_context_window(settings: &PeriConfig, alias: &str) -> Option<u32> {
    let (provider, profile) = resolve_profile(&settings.config, alias)?;
    resolve_context_window(
        provider,
        profile,
        &resolve_model_name(provider, alias, profile),
    )
    .ok()
}

fn resolve_context_window(
    provider: &ProviderConfig,
    profile: &ProfileConfig,
    model: &str,
) -> Result<u32, ProviderError> {
    if provider.provider_type != "openai_responses" {
        return Ok(if profile.context_1m {
            1_000_000
        } else {
            profile
                .context_window
                .filter(|value| *value > 0)
                .unwrap_or(200_000)
        });
    }
    profile
        .context_window
        .or_else(|| match &provider.auth {
            Some(ProviderAuthConfig::ChatGptPlan { .. }) => {
                default_chatgpt_plan_context_window(model)
            }
            _ => None,
        })
        .filter(|value| *value > 0 && !model.trim().is_empty())
        .ok_or(ProviderError::MissingModelCapacity)
}

pub fn resolve(
    settings: &PeriConfig,
    environment: &BTreeMap<String, String>,
) -> Option<ResolvedProvider> {
    try_resolve(settings, environment).unwrap_or_else(|error| {
        tracing::warn!(%error, "provider configuration rejected");
        None
    })
}

/// Runtime resolution: the effective profile must resolve strictly.
///
/// Configured auxiliary tiers are scanned at the same boundary so an invalid subscription
/// tier cannot later become a factory's implicit primary fallback. Provider-level errors
/// (endpoint/auth) reject resolution; a missing model/window on an auxiliary tier is an
/// unfinished binding and is ignored until edited. Persistence uses
/// [`try_resolve_snapshot`], which additionally tolerates a capacity gap on the effective
/// profile.
pub fn try_resolve(
    settings: &PeriConfig,
    environment: &BTreeMap<String, String>,
) -> Result<Option<ResolvedProvider>, ProviderError> {
    resolve_with_policy(settings, environment, ResolutionPolicy::Runtime)
}

/// Resolve a candidate configuration document at the persistence boundary.
///
/// Provider-level defects (unknown type, unexpected auth, invalid endpoint or
/// subscription, missing API key) still reject the document. A profile that only lacks
/// model capacity is an unfinished binding: it yields no effective provider, but must not
/// turn every configuration save into a failure. Runtime resolution ([`try_resolve`])
/// stays strict for the effective profile.
///
/// Validate every configured provider before resolving profiles: unbound providers and
/// unfinished profile bindings cannot hide provider-level errors.
pub(crate) fn try_resolve_snapshot(
    settings: &PeriConfig,
    environment: &BTreeMap<String, String>,
) -> Result<Option<ResolvedProvider>, ProviderError> {
    resolve_with_policy(settings, environment, ResolutionPolicy::Snapshot)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResolutionPolicy {
    Runtime,
    Snapshot,
}

fn resolve_with_policy(
    settings: &PeriConfig,
    environment: &BTreeMap<String, String>,
    policy: ResolutionPolicy,
) -> Result<Option<ResolvedProvider>, ProviderError> {
    if policy == ResolutionPolicy::Snapshot {
        for provider in &settings.config.providers {
            validate_provider(provider)?;
        }
    }
    for alias in crate::app::Profiles::ALL {
        let Some(profile) = settings.config.profiles.get(alias) else {
            continue;
        };
        if profile.is_default() {
            continue;
        }
        match try_resolve_for_alias(settings, alias) {
            Ok(_) => {}
            Err(ProviderError::MissingModelCapacity) => {
                tracing::warn!(
                    alias,
                    "profile lacks model or context window; ignoring until edited"
                );
            }
            Err(error) => return Err(error),
        }
    }
    let selected = match (
        environment.get("MODEL_PROVIDER"),
        environment.get("MODEL_TYPE"),
    ) {
        (None, None) => try_resolve_for_alias(settings, &settings.config.active_alias),
        (Some(provider_id), Some(alias)) => {
            resolve_for_provider_alias(settings, provider_id, alias)
        }
        _ => Ok(None),
    };
    selected.or_else(|error| match error {
        ProviderError::MissingModelCapacity if policy == ResolutionPolicy::Snapshot => {
            tracing::warn!(
                "effective profile lacks model or context window; provider unavailable until edited"
            );
            Ok(None)
        }
        // 持久化边界不因未知 `active_alias` 拒收整份配置（否则用户无法通过一次
        // 保存修正它），但必须留下明确日志；运行期严格解析仍返回该错误。
        ProviderError::UnknownProfileSlot { ref alias }
            if policy == ResolutionPolicy::Snapshot =>
        {
            tracing::warn!(
                alias = %alias,
                valid_slots = %crate::app::Profiles::ALL.join(", "),
                "selected profile alias is not a known profile slot; provider unavailable until the alias is corrected"
            );
            Ok(None)
        }
        error => Err(error),
    })
}

/// Return a tier only when the profile or its selected provider names a model.
pub fn has_configured_model_for_alias(settings: &PeriConfig, alias: &str) -> bool {
    resolve_profile(&settings.config, alias).is_some_and(|(provider, profile)| {
        profile.model.as_deref().is_some_and(|s| !s.is_empty())
            || provider.models.model(alias).is_some_and(|s| !s.is_empty())
    })
}

pub fn resolve_for_alias(settings: &PeriConfig, alias: &str) -> Option<ResolvedProvider> {
    try_resolve_for_alias(settings, alias).unwrap_or_else(|error| {
        tracing::warn!(%error, "provider profile rejected");
        None
    })
}

pub fn try_resolve_for_alias(
    settings: &PeriConfig,
    alias: &str,
) -> Result<Option<ResolvedProvider>, ProviderError> {
    // 空 alias 表示“未选择”，不是未知槽；非空且不在 `Profiles` 时必须是
    // 可判定错误，不能像旧实现那样通过 `resolve_profile` 返回 `None` 静默降级。
    if let Some(error) = unknown_profile_slot(&settings.config, alias) {
        return Err(error);
    }
    let Some((provider, profile)) = resolve_profile(&settings.config, alias) else {
        return Ok(None);
    };
    resolve_configured(
        provider,
        profile,
        resolve_model_name(provider, alias, profile),
    )
}

/// 空 alias 视为未选择；非空且不是已知槽才是 [`ProviderError::UnknownProfileSlot`]。
fn unknown_profile_slot(app: &AppConfig, alias: &str) -> Option<ProviderError> {
    if alias.trim().is_empty() || app.profiles.get(alias).is_some() {
        return None;
    }
    Some(ProviderError::UnknownProfileSlot {
        alias: alias.to_owned(),
    })
}

/// Explicit environment selection binds a configured provider ID and a model tier.
/// The selected provider's model mapping owns the model name; a profile.model bound
/// to another provider must not silently replace it.
fn resolve_for_provider_alias(
    settings: &PeriConfig,
    provider_id: &str,
    alias: &str,
) -> Result<Option<ResolvedProvider>, ProviderError> {
    if let Some(error) = unknown_profile_slot(&settings.config, alias) {
        return Err(error);
    }
    let Some(provider) = settings
        .config
        .providers
        .iter()
        .find(|provider| provider.id == provider_id && !provider_id.is_empty())
    else {
        return Ok(None);
    };
    let Some(profile) = settings.config.profiles.get(alias) else {
        return Ok(None);
    };
    let Some(model) = provider
        .models
        .model(alias)
        .filter(|model| !model.is_empty())
    else {
        return Ok(None);
    };
    resolve_configured(provider, profile, model.to_owned())
}

fn resolve_configured(
    provider: &ProviderConfig,
    profile: &ProfileConfig,
    model: String,
) -> Result<Option<ResolvedProvider>, ProviderError> {
    if provider.provider_type == "openai_responses" {
        return resolve_responses(provider, profile, model);
    }
    validate_provider(provider)?;
    if provider.api_key.is_empty() {
        return Ok(None);
    }
    let effort = Some(profile.effort.clone());
    let max_tokens = profile.max_tokens;
    let context_1m = profile.context_1m;
    let context_window = resolve_context_window(provider, profile, &model)?;
    Ok(Some(match provider.provider_type.as_str() {
        "anthropic" => ResolvedProvider::Anthropic {
            api_key: provider.api_key.clone(),
            model,
            base_url: (!provider.base_url.is_empty()).then(|| provider.base_url.clone()),
            effort,
            max_tokens,
            context_1m,
            context_window,
        },
        "openai" | "" => ResolvedProvider::OpenAi {
            api_key: provider.api_key.clone(),
            model,
            base_url: if provider.base_url.is_empty() {
                DEFAULT_OPENAI_BASE_URL.to_owned()
            } else {
                provider.base_url.clone()
            },
            effort,
            max_tokens,
            context_1m,
            context_window,
        },
        _ => return Err(ProviderError::UnknownType),
    }))
}

fn validate_provider(provider: &ProviderConfig) -> Result<(), ProviderError> {
    if provider.provider_type == "openai_responses" {
        return validate_responses_provider(provider).map(|_| ());
    }
    if provider.auth.is_some() {
        return Err(ProviderError::UnexpectedAuth);
    }
    if !matches!(provider.provider_type.as_str(), "anthropic" | "openai" | "") {
        return Err(ProviderError::UnknownType);
    }
    Ok(())
}

fn resolve_responses(
    provider: &ProviderConfig,
    profile: &ProfileConfig,
    model: String,
) -> Result<Option<ResolvedProvider>, ProviderError> {
    let ResponsesProviderAccess { endpoint, auth } = validate_responses_provider(provider)?;
    let context_window = resolve_context_window(provider, profile, &model)?;
    Ok(Some(ResolvedProvider::Responses {
        auth,
        endpoint,
        model,
        effort: (!profile.effort.is_empty()).then(|| profile.effort.clone()),
        max_tokens: profile.max_tokens,
        context_window,
    }))
}

/// Validate the endpoint and authentication of a Responses provider without consulting a
/// profile.
///
/// Editors use this to locate provider-field errors before any profile is bound; the
/// resolver calls it at the same authority boundary so both paths accept exactly the same
/// configurations. Profile model/capacity remains the caller's responsibility.
pub fn validate_responses_provider(
    provider: &ProviderConfig,
) -> Result<ResponsesProviderAccess, ProviderError> {
    let endpoint = Url::parse(if provider.base_url.is_empty() {
        DEFAULT_RESPONSES_URL
    } else {
        &provider.base_url
    })
    .map_err(|_| ProviderError::InvalidEndpoint)?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host_str().is_none()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(ProviderError::InvalidEndpoint);
    }
    let auth = match &provider.auth {
        Some(ProviderAuthConfig::ChatGptPlan {
            store,
            account,
            subject,
            client_id,
        }) => {
            if !provider.api_key.is_empty()
                || !store.is_absolute()
                || !peri_acp_types::model::valid_account_reference(account)
                || subject.trim().is_empty()
                || client_id.trim().is_empty()
            {
                return Err(ProviderError::InvalidSubscriptionReference);
            }
            if endpoint.as_str() != DEFAULT_RESPONSES_URL {
                return Err(ProviderError::InvalidSubscriptionEndpoint);
            }
            ResponsesAuthentication::ChatGptPlan {
                store: store.clone(),
                account: account.clone(),
                subject: subject.clone(),
                client_id: client_id.clone(),
            }
        }
        Some(ProviderAuthConfig::ApiKey) | None => {
            if provider.api_key.is_empty() {
                return Err(ProviderError::MissingApiKey);
            }
            ResponsesAuthentication::ApiKey {
                api_key: provider.api_key.clone(),
            }
        }
    };
    Ok(ResponsesProviderAccess { endpoint, auth })
}

fn resolve_profile<'a>(
    app: &'a AppConfig,
    alias: &str,
) -> Option<(&'a ProviderConfig, &'a ProfileConfig)> {
    let profile = app.profiles.get(alias)?;
    let provider = if profile.provider.is_empty() {
        app.providers.first()
    } else {
        app.providers
            .iter()
            .find(|provider| provider.id == profile.provider)
    }?;
    Some((provider, profile))
}

fn resolve_model_name(provider: &ProviderConfig, alias: &str, profile: &ProfileConfig) -> String {
    if let Some(model) = profile.model.as_ref().filter(|model| !model.is_empty()) {
        return model.clone();
    }
    provider
        .models
        .model(alias)
        .filter(|model| !model.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| default_model_name(&provider.provider_type).to_owned())
}

fn default_model_name(provider_type: &str) -> &str {
    if provider_type == "anthropic" {
        DEFAULT_ANTHROPIC_MODEL
    } else if provider_type == "openai_responses" {
        ""
    } else {
        DEFAULT_OPENAI_MODEL
    }
}

pub const ENVIRONMENT_KEYS: &[&str] = &["MODEL_PROVIDER", "MODEL_TYPE"];

#[cfg(test)]
#[path = "provider_responses_test.rs"]
mod responses_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ProviderModels;
    use std::collections::BTreeMap;

    fn env(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn environment_keys_are_unique() {
        let mut keys = ENVIRONMENT_KEYS.to_vec();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), ENVIRONMENT_KEYS.len());
    }

    #[test]
    fn environment_pair_selects_configured_provider_and_tier() {
        let mut config = settings("anthropic");
        config.config.providers.push(ProviderConfig {
            id: "second".into(),
            provider_type: "openai".into(),
            api_key: "second-key".into(),
            models: ProviderModels {
                sonnet: "second-sonnet".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        config.config.profiles.sonnet.model = Some("first-provider-model".into());
        assert_eq!(
            resolve(
                &config,
                &env(&[("MODEL_PROVIDER", "second"), ("MODEL_TYPE", "sonnet")])
            ),
            Some(ResolvedProvider::OpenAi {
                api_key: "second-key".into(),
                model: "second-sonnet".into(),
                base_url: DEFAULT_OPENAI_BASE_URL.into(),
                effort: Some("xhigh".into()),
                max_tokens: 32000,
                context_1m: false,
                context_window: 200_000,
            })
        );
    }

    #[test]
    fn unknown_active_alias_is_a_structured_error() {
        let mut config = settings("openai");
        config.config.active_alias = "custom".into();
        let error = try_resolve(&config, &BTreeMap::new()).expect_err("unknown profile slot");
        assert_eq!(error.reason(), "unknown_profile_slot");
        let details = error.failure_details();
        assert_eq!(details["reason"], "unknown_profile_slot");
        assert_eq!(details["activeAlias"], "custom");
        assert_eq!(
            details["validSlots"],
            serde_json::json!(["fable", "opus", "sonnet", "haiku"])
        );
        for surface in [error.to_string(), details.to_string()] {
            assert!(
                !surface.contains("configured-key"),
                "diagnostics must not echo credentials: {surface}"
            );
        }

        // 持久化边界仍容忍该配置：保存不能被永久阻塞，但解析器已 warn。
        assert_eq!(
            try_resolve_snapshot(&config, &BTreeMap::new()).unwrap(),
            None
        );
        // 已知但未配置的槽不是未知槽。
        assert!(
            matches!(
                try_resolve_for_alias(&config, "haiku").unwrap(),
                Some(ResolvedProvider::OpenAi { .. })
            ),
            "a known slot must keep resolving"
        );
    }

    #[test]
    fn unknown_environment_profile_alias_is_a_structured_error() {
        let config = settings("openai");
        let error = try_resolve(
            &config,
            &env(&[("MODEL_PROVIDER", "configured"), ("MODEL_TYPE", "custom")]),
        )
        .expect_err("unknown environment profile alias");
        assert_eq!(error.reason(), "unknown_profile_slot");
        assert_eq!(error.failure_details()["activeAlias"], "custom");
    }

    #[test]
    fn an_empty_alias_is_unset_not_an_unknown_slot() {
        let mut config = settings("openai");
        config.config.active_alias.clear();
        assert_eq!(try_resolve(&config, &BTreeMap::new()).unwrap(), None);
        assert_eq!(
            try_resolve_for_alias(&config, "").unwrap(),
            None,
            "an empty alias names no profile"
        );
    }

    #[test]
    fn incomplete_or_invalid_selection_does_not_use_active_profile() {
        let config = settings("openai");
        for selection in [
            env(&[("MODEL_PROVIDER", "configured")]),
            env(&[("MODEL_TYPE", "opus")]),
            env(&[("MODEL_PROVIDER", "missing"), ("MODEL_TYPE", "opus")]),
            env(&[("MODEL_PROVIDER", "configured"), ("MODEL_TYPE", "bad")]),
            env(&[("MODEL_PROVIDER", "configured"), ("MODEL_TYPE", "sonnet")]),
        ] {
            assert_eq!(resolve(&config, &selection), None);
        }
    }

    #[test]
    fn legacy_vendor_variables_do_not_select_or_supply_credentials() {
        let mut config = settings("openai");
        config.config.providers[0].api_key.clear();
        assert_eq!(
            resolve(
                &config,
                &env(&[
                    ("OPENAI_API_KEY", "legacy"),
                    ("ANTHROPIC_API_KEY", "legacy")
                ])
            ),
            None
        );
    }

    #[test]
    fn configured_provider_is_required_for_environment_selection() {
        let mut config = settings("anthropic");
        config.config.providers[0].api_key.clear();
        assert_eq!(
            resolve(
                &config,
                &env(&[("MODEL_PROVIDER", "configured"), ("MODEL_TYPE", "opus")])
            ),
            None
        );
    }

    fn settings(provider_type: &str) -> PeriConfig {
        PeriConfig {
            config: AppConfig {
                active_alias: "opus".into(),
                providers: vec![ProviderConfig {
                    id: "configured".into(),
                    provider_type: provider_type.into(),
                    api_key: "configured-key".into(),
                    models: ProviderModels {
                        opus: "tier-model".into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn active_profile_is_used_without_environment_selection() {
        let mut config = settings("openai");
        config.config.profiles.opus = ProfileConfig {
            provider: "configured".into(),
            model: Some("selected-model".into()),
            effort: "max".into(),
            max_tokens: 64000,
            context_1m: true,
            context_window: None,
        };
        assert_eq!(
            resolve(&config, &BTreeMap::new()),
            Some(ResolvedProvider::OpenAi {
                api_key: "configured-key".into(),
                base_url: DEFAULT_OPENAI_BASE_URL.into(),
                model: "selected-model".into(),
                effort: Some("max".into()),
                max_tokens: 64000,
                context_1m: true,
                context_window: 1_000_000,
            })
        );
    }

    #[test]
    fn invalid_settings_do_not_fall_back_to_vendor_credentials() {
        let environment = env(&[("OPENAI_API_KEY", "environment-key")]);
        let mut config = settings("openai");
        config.config.providers[0].api_key.clear();
        assert_eq!(resolve_for_alias(&config, "opus"), None);
        assert_eq!(resolve(&config, &environment), None);
    }

    #[test]
    fn provider_binding_is_exact_and_empty_binding_uses_first_provider() {
        let mut config = settings("anthropic");
        assert!(matches!(
            resolve_for_alias(&config, "OPUS"),
            Some(ResolvedProvider::Anthropic { .. })
        ));
        config.config.profiles.opus.provider = "missing".into();
        assert_eq!(resolve_for_alias(&config, "opus"), None);
        assert_eq!(resolve_for_alias(&config, "unknown"), None);
        config.config.providers.push(ProviderConfig {
            id: "second".into(),
            api_key: "second-key".into(),
            ..Default::default()
        });
        config.config.profiles.opus.provider = "second".into();
        assert!(
            matches!(resolve_for_alias(&config, "opus"), Some(ResolvedProvider::OpenAi { api_key, .. }) if api_key == "second-key")
        );
    }

    #[test]
    fn model_resolution_preserves_fable_fallback_and_vendor_defaults() {
        let mut config = settings("anthropic");
        assert!(
            matches!(resolve_for_alias(&config, "fable"), Some(ResolvedProvider::Anthropic { model, base_url: None, .. }) if model == "tier-model")
        );
        config.config.profiles.fable.model = Some(String::new());
        config.config.providers[0].models.opus.clear();
        assert!(
            matches!(resolve_for_alias(&config, "fable"), Some(ResolvedProvider::Anthropic { model, .. }) if model == DEFAULT_ANTHROPIC_MODEL)
        );
        config.config.providers[0].provider_type = "openai".into();
        config.config.providers[0].base_url = "https://configured.example/v1".into();
        assert!(
            matches!(resolve_for_alias(&config, "fable"), Some(ResolvedProvider::OpenAi { model, base_url, .. }) if model == DEFAULT_OPENAI_MODEL && base_url == "https://configured.example/v1")
        );
    }

    #[test]
    fn legacy_provider_capacity_is_resolved_once_for_both_protocols() {
        for provider_type in ["anthropic", "openai"] {
            let mut config = settings(provider_type);
            for (window, context_1m, expected) in [
                (Some(128_000), false, 128_000),
                (None, false, 200_000),
                (Some(0), false, 200_000),
                (Some(0), true, 1_000_000),
                (Some(128_000), true, 1_000_000),
                (None, true, 1_000_000),
            ] {
                config.config.profiles.opus.context_window = window;
                config.config.profiles.opus.context_1m = context_1m;
                let resolved = try_resolve_for_alias(&config, "opus").unwrap().unwrap();
                assert_eq!(
                    resolved.effective_context_window(),
                    expected,
                    "{provider_type}"
                );
                assert_eq!(effective_context_window(&config, "opus"), Some(expected));
            }
        }
    }

    #[test]
    fn settings_json_context_window_applies_to_openai_compatible_profile() {
        let config: PeriConfig = serde_json::from_value(serde_json::json!({
            "config": {
                "active_alias": "sonnet",
                "providers": [{
                    "id": "deepseek",
                    "type": "openai",
                    "apiKey": "configured-key",
                    "baseUrl": "https://api.deepseek.com/v1",
                    "models": { "sonnet": "deepseek-v4-flash" }
                }],
                "profiles": {
                    "sonnet": {
                        "provider": "deepseek",
                        "model": "deepseek-v4-flash",
                        "effort": "max",
                        "contextWindow": 32000
                    }
                }
            }
        }))
        .expect("settings JSON with contextWindow should deserialize");
        let resolved = try_resolve(&config, &BTreeMap::new())
            .expect("profile resolves")
            .expect("active profile binds provider");
        assert_eq!(resolved.effective_context_window(), 32_000);
        assert_eq!(effective_context_window(&config, "sonnet"), Some(32_000));
    }

    #[test]
    fn resolved_debug_preserves_both_variants() {
        for provider_type in ["anthropic", "openai"] {
            let mut config = settings(provider_type);
            config.config.providers[0].base_url = "https://private-key.example".into();
            let provider = resolve_for_alias(&config, "opus").unwrap();
            let debug = format!("{provider:?}");
            assert!(debug.contains("configured-key"));
            assert!(debug.contains("private-key"));
            assert!(!debug.contains("[REDACTED]"));
        }
    }
}
