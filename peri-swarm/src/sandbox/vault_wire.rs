//! 非密的私有 Bun wire DTO；秘密材料只在 PVF1 请求体中出现。

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::actor::vault_mount::VaultBridgeError;
use crate::vaults::model::{Mount, MountIdentity};
use crate::vaults::snapshot::{CredentialSpec, NetworkPlan};

pub(super) const VERSION: u8 = 1;
pub(super) const VERSION_HEADER: &str = "x-peri-vault-runtime";
pub(super) const CONTROL_ORIGIN: &str = "http://peri-vault-control.invalid";
pub(super) const MAX_BODY: usize = 512 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Handshake {
    #[serde(rename = "vault_runtime")]
    pub vault_runtime: u8,
    pub boot_id: String,
    pub fence_epoch: u64,
    pub available: bool,
    pub provider: String,
    pub provider_supported: bool,
    pub boot_confirmed: Option<bool>,
    pub srt: Srt,
}

#[derive(Deserialize)]
pub(super) struct Srt {
    pub available: bool,
    pub version: String,
    pub fingerprint: String,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Reserved,
    Prepared,
    Starting,
    Ready,
    Stopping,
    StopFailed,
    Failed,
    Closed,
    Expired,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReservationState {
    Live,
    Closing,
    Closed,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Environment {
    #[serde(rename = "vault_runtime")]
    pub vault_runtime: u8,
    pub boot_id: String,
    pub fence_epoch: u64,
    pub last_fenced_epoch: Option<u64>,
    pub operation_id: Uuid,
    pub logical_env_id: String,
    pub sandbox_id: String,
    pub session_id: String,
    pub root_id: String,
    pub workspace_path: String,
    pub generation: i64,
    pub reservation_state: ReservationState,
    pub state: State,
    pub run_id: Option<String>,
    pub operation: Option<CurrentOperation>,
    pub quiescent: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CurrentOperation {
    pub operation_id: Uuid,
    pub state: State,
}

impl Environment {
    pub fn identity(&self, reservation: Uuid) -> Result<MountIdentity, VaultBridgeError> {
        let path = Path::new(&self.workspace_path);
        if self.vault_runtime != VERSION
            || self.operation_id != reservation
            || self.operation_id.is_nil()
            || !identifier(&self.boot_id, "boot_", 32)
            || !vault_env(&self.logical_env_id)
            || !identifier(&self.sandbox_id, "sbx_", 32)
            || !path.is_absolute()
            || path.file_name().and_then(|name| name.to_str()) != Some("workspace")
            || path
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                != Some(self.sandbox_id.as_str())
            || path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            || Uuid::parse_str(&self.root_id).is_err()
            || self.generation < 1
        {
            return Err(VaultBridgeError::Unavailable);
        }
        Ok(MountIdentity {
            logical_env_id: self.logical_env_id.clone(),
            sandbox_id: self.sandbox_id.clone(),
            workspace_path: self.workspace_path.clone(),
            root_session_id: self.root_id.clone(),
        })
    }

    pub fn check_owner(
        &self,
        mount: &Mount,
        identity: &MountIdentity,
    ) -> Result<(), VaultBridgeError> {
        if self.session_id != mount.logical_id
            || self.identity(self.operation_id)? != *identity
            || self.generation > mount.generation
        {
            return Err(VaultBridgeError::Unavailable);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Operation {
    #[serde(rename = "vault_runtime")]
    pub vault_runtime: u8,
    pub boot_id: String,
    pub fence_epoch: u64,
    pub operation_id: Uuid,
    pub logical_env_id: String,
    pub sandbox_id: String,
    pub generation: i64,
    pub state: State,
    pub run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Prepared {
    #[serde(rename = "vault_runtime")]
    pub vault_runtime: u8,
    pub permit_id: SensitivePermit,
    pub operation_id: Uuid,
    pub boot_id: String,
    pub fence_epoch: u64,
    pub logical_env_id: String,
    pub sandbox_id: String,
    pub session_id: String,
    pub root_id: String,
    pub generation: i64,
    pub issued_at: u64,
    pub expires_at: u64,
    pub plan: CompiledPlan,
}

pub(super) struct SensitivePermit(pub reqwest::header::HeaderValue);

impl<'de> Deserialize<'de> for SensitivePermit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = zeroize::Zeroizing::new(String::deserialize(deserializer)?);
        if !identifier(&value, "permit_", 32) {
            return Err(serde::de::Error::custom("invalid private permit"));
        }
        let mut header = reqwest::header::HeaderValue::from_str(&value)
            .map_err(|_| serde::de::Error::custom("invalid private permit"))?;
        header.set_sensitive(true);
        Ok(Self(header))
    }
}

#[derive(Deserialize)]
pub(super) struct Validated {
    pub vault_runtime: u8,
    pub plan: CompiledPlan,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct CompiledPlan {
    hosts: Vec<String>,
    allowed_domains: Vec<String>,
    credentials: Vec<CompiledCredential>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct CompiledCredential {
    name: String,
    inject_hosts: Vec<String>,
}

impl CompiledPlan {
    pub fn pinned(plan: &NetworkPlan, specs: &[CredentialSpec]) -> Result<Self, VaultBridgeError> {
        let hosts = endpoint_hosts(&plan.endpoints)?;
        if specs.len() != plan.inject_hosts.len() {
            return Err(VaultBridgeError::Unavailable);
        }
        Ok(Self {
            hosts: hosts.into_iter().map(str::to_owned).collect(),
            allowed_domains: plan.endpoints.clone(),
            credentials: specs
                .iter()
                .zip(&plan.inject_hosts)
                .map(|(spec, hosts)| CompiledCredential {
                    name: spec.name.clone(),
                    inject_hosts: hosts.clone(),
                })
                .collect(),
        })
    }

    pub fn into_plan(
        self,
        specs: &[CredentialSpec],
        domains: Option<&[String]>,
    ) -> Result<NetworkPlan, VaultBridgeError> {
        let hosts = endpoint_hosts(&self.allowed_domains)?;
        if hosts.len() != self.hosts.len()
            || !hosts.iter().copied().eq(self
                .hosts
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>())
            || !self
                .credentials
                .iter()
                .map(|credential| &credential.name)
                .eq(specs.iter().map(|spec| &spec.name))
        {
            return Err(VaultBridgeError::Unavailable);
        }
        let mut endpoints = self.allowed_domains;
        endpoints.sort_unstable();
        let mut plan = NetworkPlan {
            endpoints,
            inject_hosts: self
                .credentials
                .into_iter()
                .map(|credential| credential.inject_hosts)
                .collect(),
        };
        for hosts in &mut plan.inject_hosts {
            hosts.sort_unstable();
        }
        plan.validate(specs, domains)
            .map_err(|_| VaultBridgeError::Unavailable)?;
        Ok(plan)
    }
}

fn endpoint_hosts(endpoints: &[String]) -> Result<BTreeSet<&str>, VaultBridgeError> {
    endpoints
        .iter()
        .map(|endpoint| match endpoint.rsplit_once(':') {
            Some((host, "443" | "8443")) if !host.is_empty() => Ok(host),
            _ => Err(VaultBridgeError::Unavailable),
        })
        .collect()
}

pub(super) fn identifier(value: &str, prefix: &str, length: usize) -> bool {
    value.strip_prefix(prefix).is_some_and(|text| {
        text.len() == length
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub(super) fn vault_env(value: &str) -> bool {
    value.strip_prefix("env_vlt_").is_some_and(|part| {
        !part.is_empty()
            && part.len() <= 121
            && part.as_bytes()[0].is_ascii_alphanumeric()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    })
}
