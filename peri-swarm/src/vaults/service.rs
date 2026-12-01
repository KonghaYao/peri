use std::sync::Arc;

use crate::store::{SwarmStore, VaultStore};

use super::crypto::VaultKey;
use super::limits::MAX_LIST_LIMIT;
use super::model::{
    CredentialAuth, CredentialDescriptor, CredentialObject, CredentialPatch,
    EnvironmentVariableAuth, Metadata, Vault, VaultCredential, VaultObject, VaultPatch,
    VaultWindow,
};
use super::{validation, VaultError};

/// 部署级 Vault 写入/公开读取服务。不提供读出秘密的 API。
pub struct VaultService {
    store: Arc<dyn SwarmStore>,
    key: Option<Arc<VaultKey>>,
}

impl VaultService {
    pub fn new(store: Arc<dyn SwarmStore>, key: Option<Arc<VaultKey>>) -> Self {
        Self { store, key }
    }

    fn store(&self) -> Result<&dyn VaultStore, VaultError> {
        self.store.swarm_vaults()
    }

    fn key(&self) -> Result<&VaultKey, VaultError> {
        self.key.as_deref().ok_or(VaultError::Disabled)
    }

    pub async fn create_vault(
        &self,
        name: Option<String>,
        metadata: Metadata,
    ) -> Result<Vault, VaultError> {
        self.key()?;
        validation::metadata_fields(&metadata)?;
        let vault = Vault {
            id: validation::issue_id("vault_"),
            object: VaultObject::Vault,
            created_at: now(),
            name: name.as_deref().map(validation::name).transpose()?,
            metadata,
        };
        self.store()?.create_vault(vault).await
    }

    pub async fn get_vault(&self, id: &str) -> Result<Vault, VaultError> {
        self.key()?;
        validation::vault_id(id)?;
        self.store()?.get_vault(id).await
    }

    pub async fn list_vaults(&self, window: &VaultWindow) -> Result<Vec<Vault>, VaultError> {
        self.key()?;
        let window = check_window(window, validation::vault_id)?;
        self.store()?.list_vaults(&window).await
    }

    pub async fn update_vault(&self, id: &str, mut patch: VaultPatch) -> Result<Vault, VaultError> {
        self.key()?;
        validation::vault_id(id)?;
        if let Some(Some(name)) = &mut patch.name {
            *name = validation::name(name)?;
        }
        if let Some(metadata) = &patch.metadata {
            validation::metadata_fields(metadata)?;
        }
        self.store()?.update_vault(id, patch).await
    }

    pub async fn delete_vault(&self, id: &str) -> Result<(), VaultError> {
        self.key()?;
        validation::vault_id(id)?;
        self.store()?.delete_vault(id).await
    }

    pub async fn create_credential(
        &self,
        vault_id: &str,
        name: String,
        metadata: Metadata,
        auth: EnvironmentVariableAuth,
    ) -> Result<VaultCredential, VaultError> {
        let key = self.key()?;
        validation::vault_id(vault_id)?;
        validation::metadata_fields(&metadata)?;
        validation::secret_name(&auth.secret_name)?;
        let timestamp = now();
        let descriptor = CredentialDescriptor {
            public: VaultCredential {
                id: validation::issue_id("cred_"),
                object: CredentialObject::Credential,
                vault_id: vault_id.to_owned(),
                created_at: timestamp,
                updated_at: timestamp,
                name: validation::name(&name)?,
                metadata,
                auth: CredentialAuth::EnvironmentVariable {
                    secret_name: auth.secret_name,
                    networking: validation::networking(auth.networking)?,
                },
            },
            secret_revision: 1,
        };
        let row = key.seal_credential(descriptor, &auth.secret_value)?;
        self.store()?.create_credential(row).await
    }

    pub async fn get_credential(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<VaultCredential, VaultError> {
        self.key()?;
        validation::vault_id(vault_id)?;
        validation::credential_id(id)?;
        self.store()?.get_credential(vault_id, id).await
    }

    pub async fn list_credentials(
        &self,
        vault_id: &str,
        window: &VaultWindow,
    ) -> Result<Vec<VaultCredential>, VaultError> {
        self.key()?;
        validation::vault_id(vault_id)?;
        let window = check_window(window, validation::credential_id)?;
        self.store()?.list_credentials(vault_id, &window).await
    }

    pub async fn update_credential(
        &self,
        vault_id: &str,
        id: &str,
        patch: CredentialPatch,
    ) -> Result<VaultCredential, VaultError> {
        let key = self.key()?;
        validation::vault_id(vault_id)?;
        validation::credential_id(id)?;
        if let Some(metadata) = &patch.metadata {
            validation::metadata_fields(metadata)?;
        }
        let rotated = if let Some(value) = patch.secret_value {
            // 不读旧密文；更新端口按 revision 作 CAS，防止并发轮换写入过期绑定。
            let mut descriptor = self.store()?.credential_descriptor(vault_id, id).await?;
            descriptor.secret_revision = descriptor
                .secret_revision
                .checked_add(1)
                .ok_or(VaultError::CredentialUnavailable)?;
            Some(key.seal_credential(descriptor, &value)?)
        } else {
            None
        };
        self.store()?
            .update_credential(vault_id, id, patch.metadata, rotated, now())
            .await
    }

    pub async fn delete_credential(&self, vault_id: &str, id: &str) -> Result<(), VaultError> {
        self.key()?;
        validation::vault_id(vault_id)?;
        validation::credential_id(id)?;
        self.store()?.delete_credential(vault_id, id).await
    }
}

fn check_window(
    window: &VaultWindow,
    check_id: impl FnOnce(&str) -> Result<(), VaultError>,
) -> Result<VaultWindow, VaultError> {
    if !(1..=MAX_LIST_LIMIT).contains(&window.limit) {
        return Err(VaultError::Invalid("limit"));
    }
    validation::metadata_fields(&window.metadata)?;
    let mut window = window.clone();
    if let Some(after) = &window.after {
        if after.is_empty() {
            window.after = None;
        } else {
            check_id(after)?;
        }
    }
    Ok(window)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp().max(0)
}
