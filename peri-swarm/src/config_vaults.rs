use std::sync::Arc;

use zeroize::Zeroizing;

use super::{optional_env_name, parse_env_switch, ConfigError};
use crate::vaults::crypto::VaultKey;

const ENABLED_ENV: &str = "PERI_SWARM_VAULTS_ENABLED";
const KEY_ENV: &str = "PERI_SWARM_VAULT_KEY_ENV";
const DEFAULT_KEY_ENV: &str = "PERI_SWARM_VAULT_KEY";
const NEXT_KEY_ENV: &str = "PERI_SWARM_VAULT_NEXT_KEY_ENV";

#[derive(Clone, Default)]
pub struct VaultConfig {
    key_env: Option<String>,
    key: Option<Arc<VaultKey>>,
}

impl std::fmt::Debug for VaultConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultConfig")
            .field("enabled", &self.key.is_some())
            .finish()
    }
}

impl VaultConfig {
    pub fn from_env_map(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        if !parse_env_switch(lookup, ENABLED_ENV)? {
            // 关闭时只保留目标的名称，以便进程入口移除，不读取或验证目标的值。
            let env = current_key_env(lookup)
                .ok()
                .filter(|name| dedicated_key_target(name))
                .unwrap_or_else(|| DEFAULT_KEY_ENV.to_owned());
            return Ok(Self {
                key_env: Some(env),
                key: None,
            });
        }
        let env = current_key_env(lookup)?;
        let key = read_key(lookup, &env, KEY_ENV)?;
        Ok(Self {
            key_env: Some(env),
            key: Some(Arc::new(key)),
        })
    }

    pub fn key(&self) -> Option<&Arc<VaultKey>> {
        self.key.as_ref()
    }

    /// 名称在二进制入口用于阻止子进程继承；不记录该名称或目标值。
    pub fn key_env_name(&self) -> Option<&str> {
        self.key_env.as_deref()
    }
}

pub(crate) fn load_rekey_keys(
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<(VaultKey, VaultKey), ConfigError> {
    let current = current_key_env(lookup)?;
    let next = optional_env_name(lookup(NEXT_KEY_ENV), NEXT_KEY_ENV)?
        .ok_or(ConfigError::MissingEnv(NEXT_KEY_ENV))?;
    if current == next {
        return Err(ConfigError::invalid(
            NEXT_KEY_ENV,
            "must name a different variable from the current key",
        ));
    }
    Ok((
        read_key(lookup, &current, KEY_ENV)?,
        read_key(lookup, &next, NEXT_KEY_ENV)?,
    ))
}

fn current_key_env(lookup: &impl Fn(&str) -> Option<String>) -> Result<String, ConfigError> {
    Ok(optional_env_name(lookup(KEY_ENV), KEY_ENV)?.unwrap_or_else(|| DEFAULT_KEY_ENV.to_owned()))
}

fn dedicated_key_target(name: &str) -> bool {
    !matches!(name, ENABLED_ENV | KEY_ENV | NEXT_KEY_ENV)
}

fn read_key(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
    selector: &'static str,
) -> Result<VaultKey, ConfigError> {
    if !dedicated_key_target(name) {
        return Err(ConfigError::invalid(
            selector,
            "must name a dedicated key variable",
        ));
    }
    let encoded = lookup(name).map(Zeroizing::new).ok_or_else(|| {
        ConfigError::invalid(
            selector,
            "the selected vault key variable is not set or is not UTF-8",
        )
    })?;
    VaultKey::parse(encoded).map_err(|_| {
        ConfigError::invalid(
            selector,
            "the selected vault key must be 32 bytes in canonical unpadded base64url",
        )
    })
}

#[cfg(test)]
#[path = "config_vaults_test.rs"]
mod tests;
