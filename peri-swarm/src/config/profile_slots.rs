//! Project the same typed profile slots the Peri host resolves.
//! No bootstrap, HTTP transport or host lifecycle dependencies.

use peri_config::app::{unknown_profile_slots_in, PeriConfig, Profiles};
use serde_json::Value;

/// One configured profile slot exactly as written in the trusted document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProfileBinding {
    pub alias: &'static str,
    pub provider: String,
    pub model: String,
}

/// `config.profiles` projected through the same typed model the ACP resolver uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SettingsProfiles {
    /// Known slots that declare a non-default profile, in canonical order.
    pub bindings: Vec<ProfileBinding>,
    /// Keys the typed model ignores. Only key names, never values.
    pub unknown_slots: Vec<String>,
    /// `config.active_alias` exactly as written; absence stays `None`.
    pub active_alias: Option<String>,
}

impl SettingsProfiles {
    /// Slots the typed model accepts, in canonical order.
    #[must_use]
    pub(crate) fn valid_slots(&self) -> &'static [&'static str] {
        &Profiles::ALL
    }
}

/// Parse one trusted settings document without reimplementing profile rules.
pub(crate) fn parse_settings_profiles(document: &str) -> Result<SettingsProfiles, String> {
    let raw: Value = serde_json::from_str(document)
        .map_err(|error| format!("expected a settings JSON document: {error}"))?;
    let typed = <PeriConfig as serde::Deserialize>::deserialize(&raw)
        .map_err(|_| "invalid Peri settings profile configuration".to_owned())?;
    let bindings = typed
        .config
        .profiles
        .configured()
        .map(|(alias, profile)| ProfileBinding {
            alias,
            provider: profile.provider.clone(),
            model: profile.model.clone().unwrap_or_default(),
        })
        .collect();
    let active_alias = raw
        .pointer("/config/active_alias")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(SettingsProfiles {
        bindings,
        unknown_slots: unknown_profile_slots_in(&raw),
        active_alias,
    })
}
