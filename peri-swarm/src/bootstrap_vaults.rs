#[cfg(unix)]
use std::{path::PathBuf, sync::Arc};

#[path = "bootstrap_vaults/tls.rs"]
mod tls;
pub(super) use tls::serve_gateway;
pub(crate) use tls::validate as validate_tls;
use tokio_rustls::TlsAcceptor;

use super::{BootstrapConfig, BootstrapError, STATE_STORE_ENV};
use crate::actor::vault_mount::VaultRuntimeConfig;
use crate::config::{load_rekey_keys, ConfigError, PostgresLocator, VaultConfig};
use crate::store::{SwarmStateStore, SwarmStateStoreConfig, VaultRekeyError, VaultRekeyOutcome};
use crate::vaults::VaultError;

impl BootstrapConfig {
    pub(super) fn state_store_config(&self) -> SwarmStateStoreConfig {
        SwarmStateStoreConfig {
            locator: self.state_store_locator.clone(),
        }
    }
}

pub(super) async fn open_state_store(
    config: &BootstrapConfig,
) -> Result<SwarmStateStore, BootstrapError> {
    tracing::info!(state_store = %config.state_store_locator.target(), "opening the independent swarm state store");
    open_with_vault_key(&config.state_store_config(), &config.vaults).await
}

pub(super) async fn runtime_config(
    config: &BootstrapConfig,
) -> Result<(VaultRuntimeConfig, Option<TlsAcceptor>), BootstrapError> {
    let Some(key) = config.vaults.key() else {
        return Ok((VaultRuntimeConfig::default(), None));
    };
    #[cfg(unix)]
    {
        let tls = tls::from_env()?;
        let path = socket_path();
        let bearer = config
            .sandbox
            .as_ref()
            .and_then(|sandbox| sandbox.token.as_deref())
            .ok_or(ConfigError::MissingEnv(crate::config::SANDBOX_TOKEN_ENV))?;
        let bridge = crate::sandbox::vault::NativeVaultClient::new(path, bearer)
            .and_then(|client| client.writer())
            .map_err(|_| bridge_unavailable())?;
        bridge.probe().await.map_err(|_| bridge_unavailable())?;
        Ok((
            VaultRuntimeConfig::new(Some(key.clone()), Some(Arc::new(bridge))),
            Some(tls),
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = key;
        Err(BootstrapError::Gateway(
            "此平台不支持私有 Vault Unix socket".into(),
        ))
    }
}

#[cfg(unix)]
fn socket_path() -> PathBuf {
    std::env::var_os(peri_sandbox_protocol::VAULT_SOCKET_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(peri_sandbox_protocol::VAULT_DEFAULT_SOCKET))
}

#[cfg(unix)]
fn bridge_unavailable() -> BootstrapError {
    BootstrapError::Gateway("私有 Vault 桥不可用或未确认上一运行周期停止".into())
}

pub(crate) async fn open_with_vault_key(
    config: &SwarmStateStoreConfig,
    vaults: &VaultConfig,
) -> Result<SwarmStateStore, BootstrapError> {
    let store = SwarmStateStore::open(config)
        .await
        .map_err(|error| BootstrapError::StateStoreOpen(error.to_string()))?;
    if let Some(key) = vaults.key() {
        if store.verify_vault_key(key).await.is_err() {
            let _ = store.close().await;
            return Err(BootstrapError::StateStoreOpen(
                VaultError::KeyUnavailable.to_string(),
            ));
        }
    }
    Ok(store)
}

#[derive(Debug, thiserror::Error)]
pub enum MaintenanceError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Rekey(#[from] VaultRekeyError),
    #[error("Vault 排空未确认：{0}")]
    Drain(&'static str),
}

pub async fn vault_drain_from_env(id: &crate::domain::LogicalId) -> Result<(), MaintenanceError> {
    #[cfg(unix)]
    {
        use crate::actor::vault_drain::VaultDrain;
        let path = socket_path();
        let guard = VaultDrain::acquire(&path).map_err(|_| {
            MaintenanceError::Drain("无法锁定私有目录；请确认全部 Swarm 进程已退出")
        })?;
        let bearer = std::env::var(crate::config::SANDBOX_TOKEN_ENV)
            .ok()
            .map(zeroize::Zeroizing::new)
            .ok_or(ConfigError::MissingEnv(crate::config::SANDBOX_TOKEN_ENV))?;
        let bridge = crate::sandbox::vault::NativeVaultClient::new(path, &bearer)
            .map_err(|_| MaintenanceError::Drain("私有桥配置不可用"))?;
        let raw = std::env::var(STATE_STORE_ENV)
            .ok()
            .map(zeroize::Zeroizing::new)
            .ok_or(ConfigError::MissingEnv(STATE_STORE_ENV))?;
        let config = SwarmStateStoreConfig {
            locator: PostgresLocator::parse(&raw, STATE_STORE_ENV)?,
        };
        let store = SwarmStateStore::open_existing_current(&config)
            .await
            .map_err(|_| MaintenanceError::Drain("无法打开现有状态库"))?;
        let runtime = VaultRuntimeConfig::new(None, Some(Arc::new(bridge)));
        let result = guard.session(&store, &runtime, id).await;
        let close = store.close().await;
        result.map_err(|_| {
            MaintenanceError::Drain("未确认沙箱服务无操作、会话无未结 turn 或状态写入")
        })?;
        close.map_err(|_| MaintenanceError::Drain("状态库连接未确认关闭"))
    }
    #[cfg(not(unix))]
    {
        let _ = id;
        Err(MaintenanceError::Drain("此平台不支持 Unix socket 维护屏障"))
    }
}

/// 离线命令不读取网关、ACP、Rivet 或 sandbox 配置，也不启动它们。
pub async fn vault_rekey_from_env() -> Result<VaultRekeyOutcome, MaintenanceError> {
    let lookup = |name: &str| std::env::var(name).ok();
    let raw = lookup(STATE_STORE_ENV).ok_or(ConfigError::MissingEnv(STATE_STORE_ENV))?;
    let config = SwarmStateStoreConfig {
        locator: PostgresLocator::parse(&raw, STATE_STORE_ENV)?,
    };
    let (current, next) = load_rekey_keys(&lookup)?;
    let outcome = SwarmStateStore::rekey_vaults(&config, &current, &next).await?;
    if outcome == VaultRekeyOutcome::Applied {
        tracing::info!(event = "vault.rekey_completed", outcome = "confirmed");
    }
    Ok(outcome)
}
