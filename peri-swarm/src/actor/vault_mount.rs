//! 专用挂载编排：Session owner 持有生命周期；bridge 只执行受信控制操作。
//!
//! 模块按阶段拆分：`bridge` 是受信控制契约，`config` 是运行时装配，
//! `create`/`update`/`preflight` 处理挂载代变更，`start` 负责 run 启动与活句柄。

mod bridge;
mod config;
mod create;
mod preflight;
mod start;
mod update;

pub use super::vault_host::VaultHostHandoff;
pub use bridge::{
    VaultBridge, VaultBridgeError, VaultHostEntry, VaultPermit, VaultReservation, VaultRun,
    VaultStart, WirePermit,
};
pub use config::VaultRuntimeConfig;
#[cfg(test)]
pub(crate) use start::test_support::TestVault;
pub(crate) use start::{VaultHold, VaultLive};

use crate::domain::{EnvironmentKind, ErrorCode, ErrorKind, SessionState, SwarmError};
use crate::store::{SwarmSessionRow, SwarmStore, VaultStore};
use crate::vaults::crypto::VaultKey;
use crate::vaults::model::{Mount, MountIdentity, SealedMount};
use crate::vaults::session::{self, dedicated, error, session_error};
use crate::vaults::VaultError;

pub(super) fn runtime_unavailable() -> SwarmError {
    error(
        ErrorKind::Unavailable,
        ErrorCode::VaultRuntimeUnavailable,
        "the dedicated Vault runtime is unavailable",
        None,
    )
}

pub(super) fn stop_unconfirmed() -> SwarmError {
    error(
        ErrorKind::Unavailable,
        ErrorCode::VaultRuntimeUnavailable,
        "the dedicated sandbox and ACP host stop was not confirmed",
        None,
    )
}

pub(crate) struct VaultMounts<'a> {
    store: &'a dyn SwarmStore,
    config: &'a VaultRuntimeConfig,
}

impl<'a> VaultMounts<'a> {
    pub(crate) fn new(store: &'a dyn SwarmStore, config: &'a VaultRuntimeConfig) -> Self {
        Self { store, config }
    }

    pub(super) fn store(&self) -> Result<&dyn VaultStore, SwarmError> {
        self.store.swarm_vaults().map_err(session_error)
    }

    pub(crate) async fn mount(&self, row: &SwarmSessionRow) -> Result<Mount, SwarmError> {
        self.store()?
            .get_mount(&row.logical_id)
            .await
            .map_err(session_error)?
            .ok_or_else(snapshot_unavailable)
    }

    async fn identity(&self, row: &SwarmSessionRow) -> Result<MountIdentity, SwarmError> {
        if row.environment.kind != EnvironmentKind::OpenAiHosted || !row.mcp_tools.is_empty() {
            return Err(snapshot_unavailable());
        }
        let env = row
            .environment
            .id
            .as_deref()
            .filter(|id| dedicated(id))
            .ok_or_else(snapshot_unavailable)?;
        let binding = self
            .store
            .swarm_get_binding(env)
            .await
            .map_err(|_| snapshot_unavailable())?
            .ok_or_else(snapshot_unavailable)?;
        if binding.logical_env_id != env
            || binding.logical_id != row.logical_id
            || !session::is_absolute_workspace(&binding.workspace_path)
            || binding.sandbox_id.is_empty()
        {
            return Err(snapshot_unavailable());
        }
        Ok(MountIdentity {
            root_session_id: row.root_session_id.clone(),
            logical_env_id: env.to_owned(),
            sandbox_id: binding.sandbox_id,
            workspace_path: binding.workspace_path,
        })
    }

    async fn read(
        &self,
        row: &SwarmSessionRow,
    ) -> Result<(SealedMount, MountIdentity), SwarmError> {
        let identity = self.identity(row).await?;
        let sealed = self
            .store()?
            .sealed_mount(&row.logical_id, &identity)
            .await
            .map_err(session_error)?
            .ok_or_else(snapshot_unavailable)?;
        Ok((sealed, identity))
    }

    async fn require_reservation(
        &self,
        logical_id: &str,
        identity: &MountIdentity,
    ) -> Result<(), SwarmError> {
        let current = self.config.bridge()?.reservation(logical_id, false).await?;
        if current
            .as_ref()
            .is_some_and(|(_, current)| current == identity)
        {
            return Ok(());
        }
        // 也覆盖第二次对账之后才提交的旧 owner。只隔离旧身份，绝不重铸或删除 root。
        let isolated = match self.store() {
            Ok(store) => store
                .reconcile_mount_create(logical_id, Some(identity))
                .await
                .is_ok(),
            Err(_) => false,
        };
        if !isolated {
            tracing::warn!(logical_id, "无法持久化已关闭 Vault 预留的会话隔离状态");
        }
        Err(runtime_unavailable())
    }

    pub(crate) async fn fence(&self, row: &SwarmSessionRow) -> Result<(), SwarmError> {
        self.key()?;
        self.config
            .bridge()?
            .fence(&self.mount(row).await?, &self.identity(row).await?)
            .await
            .map_err(Into::into)
    }

    pub(crate) async fn close(&self, row: &SwarmSessionRow) -> Result<(), SwarmError> {
        self.key()?;
        self.config
            .bridge()?
            .close(&self.mount(row).await?, &self.identity(row).await?)
            .await
            .map_err(Into::into)
    }

    pub(super) async fn drain(&self, row: &SwarmSessionRow) -> Result<(), SwarmError> {
        self.config
            .bridge()?
            .drain(&self.mount(row).await?, &self.identity(row).await?)
            .await
            .map_err(Into::into)
    }

    pub(super) fn require_enabled(&self) -> Result<(), SwarmError> {
        self.key().map(|_| ())
    }

    fn key(&self) -> Result<&VaultKey, SwarmError> {
        self.config
            .key
            .as_deref()
            .ok_or_else(|| session_error(VaultError::Disabled))
    }
}

pub(crate) fn is_vault_session(row: &SwarmSessionRow) -> bool {
    row.environment.id.as_deref().is_some_and(dedicated)
}

fn require_unquarantined(row: &SwarmSessionRow) -> Result<(), SwarmError> {
    if is_vault_session(row) && row.state == SessionState::Stopped {
        return Err(runtime_unavailable());
    }
    Ok(())
}

fn snapshot_unavailable() -> SwarmError {
    session_error(VaultError::SnapshotUnavailable)
}

fn identity_conflict() -> SwarmError {
    error(
        ErrorKind::Conflict,
        ErrorCode::IdentityConflict,
        "explicit Vault intent differs from the persisted session",
        Some("vault_ids"),
    )
}
