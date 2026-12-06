//! 新建专用会话：意图判定、预留对账与提交；失败时只关闭本操作的预留。

use std::path::Path;

use uuid::Uuid;

use crate::domain::{EnvironmentKind, EnvironmentRef, SessionState, SwarmError};
use crate::service::CreateSessionCommand;
use crate::store::{SwarmBindingRow, SwarmSessionRow};
use crate::vaults::model::{Mount, MountIdentity};
use crate::vaults::session::{self, session_error, ENV_PREFIX};
use crate::vaults::{validation, VaultError};

use super::{
    identity_conflict, is_vault_session, require_unquarantined, runtime_unavailable,
    snapshot_unavailable, VaultMounts,
};

impl<'a> VaultMounts<'a> {
    pub(crate) fn create_intent(&self, command: &CreateSessionCommand) -> Result<bool, SwarmError> {
        let ids = command.vault_ids.normalized()?;
        if let Some(domains) = &command.vault_allowed_domains {
            if validation::allowed_domains(domains.clone())
                .map_err(|_| session::network_unsupported())?
                != *domains
            {
                return Err(session::network_unsupported());
            }
        }
        session::wants_dedicated(
            self.config.key.is_some(),
            command.environment,
            command.environment_id.as_deref(),
            !command.mcp_tools.is_empty(),
            ids.as_deref(),
            command.vault_allowed_domains.as_deref(),
        )
    }

    pub(crate) async fn check_create_identity(
        &self,
        row: &SwarmSessionRow,
        command: &CreateSessionCommand,
    ) -> Result<(), SwarmError> {
        require_unquarantined(row)?;
        let ids = command.vault_ids.normalized()?;
        let mount = if is_vault_session(row) {
            let identity = self.identity(row).await?;
            self.require_reservation(&row.logical_id, &identity).await?;
            Some(self.mount(row).await?)
        } else {
            None
        };
        let current = mount.as_ref().map_or(&[][..], |m| m.vault_ids.as_slice());
        if ids.as_deref().is_some_and(|ids| ids != current)
            || command
                .vault_allowed_domains
                .as_ref()
                .is_some_and(|domains| {
                    mount.as_ref().and_then(|m| m.allowed_domains.as_ref()) != Some(domains)
                })
        {
            return Err(identity_conflict());
        }
        Ok(())
    }

    /// 对所有新建意图查同一操作槽，避免省略 Vault 字段的重试绕过专用预留。
    pub(crate) async fn reconcile_create(
        &self,
        logical_id: &str,
        dedicated: bool,
    ) -> Result<(Option<SwarmSessionRow>, Option<String>), SwarmError> {
        // 关闭态未装配控制桥。启用部署不能把暂时失联当成普通创建。
        let Some(bridge) = &self.config.bridge else {
            return if dedicated {
                Err(runtime_unavailable())
            } else {
                Ok((None, None))
            };
        };
        if dedicated {
            self.config.check_admission()?;
        }
        let store = self.store()?;
        let status = bridge.reservation(logical_id, dedicated).await;
        // 已拿到事务锁的旧 COMMIT 必须先终结；已持久化的行不重新分配 root。
        let row = store
            .reconcile_mount_create(logical_id, None)
            .await
            .map_err(session_error)?;
        if let Some((row, _)) = row {
            return Ok((Some(row), None));
        }
        let Some((operation_id, identity)) = status.map_err(SwarmError::from)? else {
            return Ok((None, None));
        };
        // 省略专用意图的请求不能替未绑定的 Vault 预留发起普通创建，也不能
        // 关闭自己无法接续的预留、丢掉可供显式重试使用的 root。
        if !dedicated
            || !session::dedicated(&identity.logical_env_id)
            || identity.root_session_id.is_empty()
            || identity.sandbox_id.is_empty()
            || !session::is_absolute_workspace(&identity.workspace_path)
        {
            return Err(runtime_unavailable());
        }
        // close_reservation 先废止许可再关闭；不能持数据库锁等待桥。
        self.config.check_admission()?;
        bridge.close_reservation(operation_id, &identity).await?;
        // 重读并隔离匹配已关闭身份的迟到行，任何已出现的行都不在此路径采用。
        if store
            .reconcile_mount_create(logical_id, Some(&identity))
            .await
            .map_err(|_| runtime_unavailable())?
            .is_some()
        {
            return Err(runtime_unavailable());
        }
        // 只重试同一逻辑会话的 root；新环境 ID 与旧预留隔离。
        Ok((None, Some(identity.root_session_id)))
    }

    pub(crate) async fn create(
        &self,
        mut row: SwarmSessionRow,
        command: &CreateSessionCommand,
    ) -> Result<SwarmSessionRow, SwarmError> {
        let bridge = self.config.bridge()?;
        let store = self.store()?;
        let operation_id = Uuid::now_v7();
        let mount = Mount {
            logical_id: row.logical_id.clone(),
            generation: 1,
            vault_ids: command.vault_ids.normalized()?.unwrap_or_default(),
            allowed_domains: command.vault_allowed_domains.clone(),
        };
        let mut candidate = self.preflight(&mount, None, None).await?;
        self.config.check_admission()?;
        let env = format!("{ENV_PREFIX}{}", Uuid::now_v7());
        let reserved = bridge
            .reserve(operation_id, &row.logical_id, &env, &row.root_session_id)
            .await?;
        let identity = MountIdentity {
            root_session_id: row.root_session_id.clone(),
            logical_env_id: env.clone(),
            sandbox_id: reserved.sandbox_id,
            workspace_path: reserved.workspace_path,
        };
        let path = Path::new(&identity.workspace_path);
        if !session::is_absolute_workspace(&identity.workspace_path)
            || identity.sandbox_id.is_empty()
        {
            bridge.close_reservation(operation_id, &identity).await?;
            return Err(snapshot_unavailable());
        }
        let binding = SwarmBindingRow {
            logical_env_id: env.clone(),
            logical_id: row.logical_id.clone(),
            sandbox_id: identity.sandbox_id.clone(),
            workspace_path: identity.workspace_path.clone(),
            sandbox_root: path.parent().unwrap_or(path).to_string_lossy().into_owned(),
            settings_profile: None,
            token_file: None,
            last_run_id: None,
            last_used_at: row.created_at.clone(),
        };
        row.state = SessionState::VaultCreating;
        row.environment = EnvironmentRef {
            kind: EnvironmentKind::OpenAiHosted,
            id: Some(env),
        };
        for attempt in 0..3 {
            self.require_reservation(&row.logical_id, &identity).await?;
            let write = candidate.finish(
                mount.clone(),
                identity.clone(),
                None,
                self.config.key.clone(),
            );
            let failure = match store
                .create_mounted_session(row.clone(), binding.clone(), write)
                .await
            {
                Ok(()) => {
                    // 写入成功不能证明旧 owner 的预留尚未被对账关闭。
                    self.require_reservation(&row.logical_id, &identity).await?;
                    return Ok(row);
                }
                Err(VaultError::CommitUnknown) => {
                    let persisted = store
                        .reconcile_mount_create(&row.logical_id, None)
                        .await
                        .map_err(session_error)?;
                    if let Some((persisted, Some(persisted_mount))) = persisted {
                        require_unquarantined(&persisted)?;
                        if persisted.root_session_id == row.root_session_id
                            && persisted.environment == row.environment
                            && persisted_mount == mount
                            && self.identity(&persisted).await? == identity
                        {
                            self.require_reservation(&row.logical_id, &identity).await?;
                            return Ok(persisted);
                        }
                    }
                    // 下一次 create 走租约对账；本次不释放可能已绑定的预留。
                    return Err(runtime_unavailable());
                }
                Err(VaultError::PreflightChanged) if attempt < 2 => {
                    match self.preflight(&mount, None, None).await {
                        Ok(next) => {
                            candidate = next;
                            continue;
                        }
                        Err(error) => {
                            bridge.close_reservation(operation_id, &identity).await?;
                            return Err(error);
                        }
                    }
                }
                Err(VaultError::Conflict) => {
                    bridge.close_reservation(operation_id, &identity).await?;
                    // 若旧写入晚于第二次对账，它仍可能赢得唯一行；不能把它作为成功重放。
                    if let Some((persisted, _)) = store
                        .reconcile_mount_create(&row.logical_id, None)
                        .await
                        .map_err(session_error)?
                    {
                        self.check_create_identity(&persisted, command).await?;
                    }
                    return Err(session_error(VaultError::Conflict));
                }
                Err(error) => error,
            };
            bridge.close_reservation(operation_id, &identity).await?;
            return Err(session_error(failure));
        }
        Err(snapshot_unavailable())
    }
}
