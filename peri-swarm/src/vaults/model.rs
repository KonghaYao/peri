use std::collections::BTreeMap;

use serde::Serialize;
use zeroize::Zeroizing;

use crate::domain::ItemOrder;

use super::{crypto::Sealed, limits, validation, VaultError};

pub type Metadata = BTreeMap<String, String>;
pub const ENVIRONMENT_VARIABLE: &str = "environment_variable";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Vault {
    pub id: String,
    pub object: VaultObject,
    pub created_at: i64,
    #[schema(required = true)]
    pub name: Option<String>,
    #[schema(value_type = BTreeMap<String, String>)]
    pub metadata: Metadata,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, utoipa::ToSchema)]
pub enum VaultObject {
    #[serde(rename = "vault")]
    Vault,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, utoipa::ToSchema)]
pub struct VaultCredential {
    pub id: String,
    pub object: CredentialObject,
    pub vault_id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub name: String,
    #[schema(value_type = BTreeMap<String, String>)]
    pub metadata: Metadata,
    pub auth: CredentialAuth,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, utoipa::ToSchema)]
pub enum CredentialObject {
    #[serde(rename = "vault.credential")]
    Credential,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CredentialAuth {
    EnvironmentVariable {
        secret_name: String,
        networking: Networking,
    },
}

impl CredentialAuth {
    pub(crate) fn environment(&self) -> (&str, &Networking) {
        match self {
            Self::EnvironmentVariable {
                secret_name,
                networking,
            } => (secret_name, networking),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Networking {
    Limited { allowed_hosts: Vec<String> },
    Unrestricted,
}

impl Networking {
    pub(crate) fn columns(&self) -> (&'static str, &[String]) {
        match self {
            Self::Limited { allowed_hosts } => ("limited", allowed_hosts),
            Self::Unrestricted => ("unrestricted", &[]),
        }
    }
}

/// 只写值：不实现 Debug、Display、Clone 或 serde。
pub struct SecretValue(pub(super) Zeroizing<Vec<u8>>);

impl SecretValue {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn new(value: String) -> Result<Self, VaultError> {
        Self::from_bytes(Zeroizing::new(value.into_bytes()))
    }

    pub(super) fn from_bytes(value: Zeroizing<Vec<u8>>) -> Result<Self, VaultError> {
        validation::secret_value(&value)?;
        Ok(Self(value))
    }
}

pub struct EnvironmentVariableAuth {
    pub secret_name: String,
    pub networking: Networking,
    pub secret_value: SecretValue,
}

#[derive(Debug, Default)]
pub struct VaultPatch {
    /// None 保留；Some(None) 清除。
    pub name: Option<Option<String>>,
    pub metadata: Option<Metadata>,
}

#[derive(Default)]
pub struct CredentialPatch {
    pub metadata: Option<Metadata>,
    pub secret_value: Option<SecretValue>,
}

#[derive(Clone, Debug)]
pub struct CredentialDescriptor {
    pub public: VaultCredential,
    pub secret_revision: i64,
}

/// 内部密文读取使用独立类型，不与公开投影共用序列化。
#[derive(Clone, Debug)]
pub struct SealedCredential {
    pub(crate) descriptor: CredentialDescriptor,
    pub(crate) sealed: Sealed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mount {
    pub logical_id: String,
    pub generation: i64,
    pub vault_ids: Vec<String>,
    pub allowed_domains: Option<Vec<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountIdentity {
    pub root_session_id: String,
    pub logical_env_id: String,
    pub sandbox_id: String,
    pub workspace_path: String,
}

#[derive(Clone, Debug)]
pub struct SealedMount {
    pub(crate) mount: Mount,
    pub(crate) sealed: Option<Sealed>,
}

impl SealedMount {
    pub fn mount(&self) -> &Mount {
        &self.mount
    }

    pub fn empty(mount: Mount) -> Result<Self, VaultError> {
        validation::mount(&mount)?;
        if !mount.vault_ids.is_empty() {
            return Err(VaultError::SnapshotUnavailable);
        }
        Ok(Self {
            mount,
            sealed: None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct VaultWindow {
    pub order: ItemOrder,
    pub after: Option<String>,
    pub limit: u32,
    pub metadata: Metadata,
    /// 仅请求 archived 时为 false；首版没有 archived 实体。
    pub include_active: bool,
}

impl Default for VaultWindow {
    fn default() -> Self {
        Self {
            order: ItemOrder::Desc,
            after: None,
            limit: limits::DEFAULT_LIST_LIMIT,
            metadata: Metadata::new(),
            include_active: true,
        }
    }
}

impl VaultWindow {
    pub(crate) fn fetch_limit(&self) -> u32 {
        self.limit.clamp(1, limits::MAX_LIST_LIMIT) + 1
    }
}
