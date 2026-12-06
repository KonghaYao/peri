//! 专用 Vault 运行时装配：写密钥、控制桥与本人份实例的停止登记表。

use std::sync::Arc;

use crate::domain::SwarmError;
use crate::vaults::crypto::VaultKey;

use super::super::vault_host::VaultHostStops;
use super::{runtime_unavailable, stop_unconfirmed, VaultBridge};

#[derive(Clone, Default)]
pub struct VaultRuntimeConfig {
    pub(super) key: Option<Arc<VaultKey>>,
    pub(super) bridge: Option<Arc<dyn VaultBridge>>,
    // 每个 AcpSwarmService 构造自己的登记表；配置克隆不共享 actor 的停止证明。
    pub(in crate::actor) stops: Arc<VaultHostStops>,
}

impl VaultRuntimeConfig {
    pub fn new(key: Option<Arc<VaultKey>>, bridge: Option<Arc<dyn VaultBridge>>) -> Self {
        Self {
            key,
            bridge,
            stops: Arc::default(),
        }
    }

    pub(in crate::actor) fn check_admission(&self) -> Result<(), SwarmError> {
        if self.stops.is_retired() {
            return Err(stop_unconfirmed());
        }
        Ok(())
    }

    pub(super) fn bridge(&self) -> Result<&Arc<dyn VaultBridge>, SwarmError> {
        self.bridge.as_ref().ok_or_else(runtime_unavailable)
    }
}

impl std::fmt::Debug for VaultRuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultRuntimeConfig")
            .field("enabled", &self.key.is_some())
            .field("bridge", &self.bridge.is_some())
            .finish()
    }
}
