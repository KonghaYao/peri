use std::collections::BTreeMap;

use async_trait::async_trait;

use crate::domain::{EnvironmentKind, SessionState};

use crate::vaults::model::{
    CredentialDescriptor, Metadata, Mount, MountIdentity, SealedCredential, SealedMount, Vault,
    VaultCredential, VaultPatch, VaultWindow,
};
use crate::vaults::snapshot::{MountWrite, RunAdmission};
use crate::vaults::{validation, VaultError};

use super::{InputPut, SwarmBindingRow, SwarmInputRow, SwarmSessionPatch, SwarmSessionRow};

/// `SwarmStore` 的 Vault 专用端口。投影不读取 nonce 或密文；只有可信装配/恢复
/// 调用可取密文。持久配额、父行约束、级联和 CAS 均由实现原子执行。
#[async_trait]
pub trait VaultStore: Send + Sync {
    async fn create_vault(&self, row: Vault) -> Result<Vault, VaultError>;
    async fn get_vault(&self, id: &str) -> Result<Vault, VaultError>;
    async fn list_vaults(&self, window: &VaultWindow) -> Result<Vec<Vault>, VaultError>;
    async fn update_vault(&self, id: &str, patch: VaultPatch) -> Result<Vault, VaultError>;
    async fn delete_vault(&self, id: &str) -> Result<(), VaultError>;

    async fn create_credential(&self, row: SealedCredential)
        -> Result<VaultCredential, VaultError>;
    async fn get_credential(&self, vault_id: &str, id: &str)
        -> Result<VaultCredential, VaultError>;
    async fn list_credentials(
        &self,
        vault_id: &str,
        window: &VaultWindow,
    ) -> Result<Vec<VaultCredential>, VaultError>;
    async fn credential_descriptor(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<CredentialDescriptor, VaultError>;
    async fn sealed_credential(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<SealedCredential, VaultError>;
    async fn update_credential(
        &self,
        vault_id: &str,
        id: &str,
        metadata: Option<Metadata>,
        rotation: Option<SealedCredential>,
        now: i64,
    ) -> Result<VaultCredential, VaultError>;
    async fn delete_credential(&self, vault_id: &str, id: &str) -> Result<(), VaultError>;

    async fn get_mount(&self, logical_id: &str) -> Result<Option<Mount>, VaultError>;
    /// 仅加载公开的会话 ID 和挂载 ID，不读计划或密封字段。
    async fn get_mounts(
        &self,
        logical_ids: &[&str],
    ) -> Result<BTreeMap<String, Vec<String>>, VaultError>;
    async fn mount_credentials(
        &self,
        vault_ids: &[String],
    ) -> Result<Vec<CredentialDescriptor>, VaultError>;
    async fn create_mounted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        write: MountWrite,
    ) -> Result<(), VaultError>;
    /// 等待在途 create 事务结束。若预留已确认关闭，仅隔离匹配该身份的行，保留其 root 和挂载供历史读取及清理。
    async fn reconcile_mount_create(
        &self,
        logical_id: &str,
        closed: Option<&MountIdentity>,
    ) -> Result<Option<(SwarmSessionRow, Option<Mount>)>, VaultError>;
    async fn patch_mounted_session(
        &self,
        patch: SwarmSessionPatch,
        write: MountWrite,
    ) -> Result<(), VaultError>;
    async fn delete_mounted_session(&self, row: &SwarmSessionRow) -> Result<(), VaultError>;
    async fn authorize_run(&self, permit: &RunAdmission) -> Result<(), VaultError>;
    /// 将 Creating 的启动授权与可能打开宿主的 durable 阶段原子记录。
    async fn claim_vault_run(
        &self,
        permit: &RunAdmission,
        state: SessionState,
    ) -> Result<(), VaultError>;
    /// A conditional mismatch is Ok(false). A busy session preventing entry
    /// into VaultMutating is Err(VaultError::Conflict), before host shutdown.
    async fn transition_vault_state(
        &self,
        row: &SwarmSessionRow,
        from: &[SessionState],
        to: SessionState,
    ) -> Result<bool, VaultError>;
    async fn admit_mounted_input(
        &self,
        row: SwarmInputRow,
        permit: &RunAdmission,
    ) -> Result<InputPut, VaultError>;
    async fn sealed_mount(
        &self,
        logical_id: &str,
        identity: &MountIdentity,
    ) -> Result<Option<SealedMount>, VaultError>;
    /// 已存在的 session/binding 上的窄持久化原语；不创建 session 或分配环境。
    /// None 只接受新行 generation=1；否则要求在匹配的代上推进一代。
    async fn put_mount(
        &self,
        row: SealedMount,
        identity: &MountIdentity,
        expected_generation: Option<i64>,
    ) -> Result<(), VaultError>;
}

pub(super) fn validate_vault(row: &Vault) -> Result<(), VaultError> {
    validation::vault_id(&row.id)?;
    if row.created_at < 0 {
        return Err(VaultError::Invalid("created_at"));
    }
    validate_vault_patch(row.name.as_ref(), Some(&row.metadata))
}

pub(super) fn validate_vault_patch(
    name: Option<&String>,
    metadata: Option<&Metadata>,
) -> Result<(), VaultError> {
    if let Some(name) = name {
        if validation::name(name)? != *name {
            return Err(VaultError::Invalid("name"));
        }
    }
    metadata.map_or(Ok(()), validation::metadata_fields)
}

pub(super) fn validate_rotation(
    existing: &CredentialDescriptor,
    next: &SealedCredential,
) -> Result<(), VaultError> {
    let current = &existing.public;
    let replacement = &next.descriptor.public;
    if current.id != replacement.id
        || current.vault_id != replacement.vault_id
        || current.auth != replacement.auth
        || existing.secret_revision.checked_add(1) != Some(next.descriptor.secret_revision)
    {
        return Err(VaultError::Conflict);
    }
    Ok(())
}

pub(super) fn validate_credential(row: &SealedCredential) -> Result<(), VaultError> {
    let public = &row.descriptor.public;
    validate_vault_patch(Some(&public.name), Some(&public.metadata))?;
    if public.created_at < 0
        || public.updated_at != public.created_at
        || row.descriptor.secret_revision != 1
    {
        return Err(VaultError::Conflict);
    }
    Ok(())
}

pub(super) fn validate_mounted_create(
    row: &SwarmSessionRow,
    binding: &SwarmBindingRow,
    write: &MountWrite,
) -> Result<(), VaultError> {
    if row.state != SessionState::VaultCreating
        || row.environment.kind != EnvironmentKind::OpenAiHosted
        || !row.mcp_tools.is_empty()
        || binding.logical_env_id != write.identity.logical_env_id
        || binding.token_file.is_some()
        || write.mount.logical_id != row.logical_id
        || !mount_identity_matches(
            &write.identity,
            &row.root_session_id,
            row.environment.id.as_deref(),
            &binding.logical_id,
            &binding.sandbox_id,
            &binding.workspace_path,
            &row.logical_id,
        )
    {
        return Err(VaultError::SnapshotUnavailable);
    }
    write.validate(None)
}

pub(super) fn mount_identity_matches(
    identity: &MountIdentity,
    root_session_id: &str,
    session_env_id: Option<&str>,
    binding_logical_id: &str,
    binding_sandbox_id: &str,
    binding_workspace_path: &str,
    logical_id: &str,
) -> bool {
    crate::vaults::session::dedicated(&identity.logical_env_id)
        && !identity.sandbox_id.is_empty()
        && crate::vaults::session::is_absolute_workspace(&identity.workspace_path)
        && root_session_id == identity.root_session_id
        && session_env_id == Some(identity.logical_env_id.as_str())
        && binding_logical_id == logical_id
        && binding_sandbox_id == identity.sandbox_id
        && binding_workspace_path == identity.workspace_path
}

pub(super) fn validate_mount_write(
    row: &SealedMount,
    current: Option<&Mount>,
    expected_generation: Option<i64>,
) -> Result<(), VaultError> {
    validation::mount(&row.mount)?;
    if row.sealed.is_some() == row.mount.vault_ids.is_empty() {
        return Err(VaultError::SnapshotUnavailable);
    }
    if expected_generation != current.map(|mount| mount.generation)
        || expected_generation.unwrap_or(0).checked_add(1) != Some(row.mount.generation)
        || current.is_some_and(|current| {
            current.allowed_domains != row.mount.allowed_domains
                || current.vault_ids == row.mount.vault_ids
        })
    {
        return Err(VaultError::Conflict);
    }
    Ok(())
}
