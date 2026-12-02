//! Tri-state field writes shared by every `*.update` surface.
//!
//! The official Agents API distinguishes an omitted field (keep), an explicit
//! `null` (clear) and a replacement. A plain `Option<Option<T>>` cannot express
//! this: `null` deserializes as the outer `None`, i.e. "keep". Serde maps an
//! omitted field (through `#[serde(default)]`) to [`UpdateField::Keep`] and an
//! explicit `null` to [`UpdateField::Clear`].

use serde::{Deserialize, Serialize};

/// Tri-state write used by `sessions.update`, `agents.update`,
/// `environments.templates.update` and `automations.update`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UpdateField<T> {
    /// Field absent: keep the stored value.
    #[default]
    Keep,
    /// Explicit `null`: clear the stored value.
    Clear,
    /// Replacement value.
    Set(T),
}

impl<T> UpdateField<T> {
    #[must_use]
    pub fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }
}

impl<T: Serialize> Serialize for UpdateField<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Keep | Self::Clear => serializer.serialize_none(),
            Self::Set(value) => value.serialize(serializer),
        }
    }
}

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for UpdateField<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Null => Ok(Self::Clear),
            value => serde_json::from_value(value)
                .map(Self::Set)
                .map_err(serde::de::Error::custom),
        }
    }
}

/// Deserialize an optional field that may also be `null` into its default.
///
/// The official create/update params mark several objects nullable, while the
/// resolved resource always carries them. These fields need the default both
/// when the key is absent and when it is an explicit `null`.
pub(crate) fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}
