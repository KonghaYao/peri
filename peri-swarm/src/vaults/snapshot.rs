//! 装配候选只记录经过预检的公开配置。存储在锁内复核后才打开密文。

use std::collections::BTreeSet;
use std::sync::Arc;

use zeroize::Zeroizing;

use super::crypto::VaultKey;
use super::limits::MAX_MANIFEST_BYTES;
use super::model::{
    CredentialDescriptor, Mount, MountIdentity, Networking, SealedCredential, SealedMount,
    SecretValue,
};
use super::{validation, VaultError};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CredentialSpec {
    pub vault_id: String,
    pub credential_id: String,
    pub revision: i64,
    pub name: String,
    pub networking: Networking,
}

impl From<&CredentialDescriptor> for CredentialSpec {
    fn from(descriptor: &CredentialDescriptor) -> Self {
        let public = &descriptor.public;
        let (name, networking) = public.auth.environment();
        Self {
            vault_id: public.vault_id.clone(),
            credential_id: public.id.clone(),
            revision: descriptor.secret_revision,
            name: name.to_owned(),
            networking: networking.clone(),
        }
    }
}

/// Bun 编译出的精确连接计划以及按凭据顺序排列的注入范围。不含秘密。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkPlan {
    pub endpoints: Vec<String>,
    pub inject_hosts: Vec<Vec<String>>,
}

impl NetworkPlan {
    pub(crate) fn covers(&self, pinned: &Self) -> bool {
        self.inject_hosts == pinned.inject_hosts
            && pinned
                .endpoints
                .iter()
                .all(|endpoint| self.endpoints.binary_search(endpoint).is_ok())
    }

    pub(crate) fn validate(
        &self,
        specs: &[CredentialSpec],
        domains: Option<&[String]>,
    ) -> Result<(), VaultError> {
        let invalid = VaultError::SnapshotUnavailable;
        let requested: BTreeSet<_> = match domains {
            Some(domains) => domains.iter().map(String::as_str).collect(),
            None => specs
                .iter()
                .flat_map(|spec| spec.networking.columns().1)
                .map(String::as_str)
                .collect(),
        };
        let mut connected = BTreeSet::new();
        if self.endpoints.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(invalid);
        }
        for endpoint in &self.endpoints {
            let (host, port) = endpoint.rsplit_once(':').ok_or(invalid)?;
            if !matches!(port, "443" | "8443") || !requested.contains(host) {
                return Err(invalid);
            }
            connected.insert(host);
        }
        if connected != requested
            || self.inject_hosts.len() != specs.len()
            || specs.len() > super::limits::MAX_MOUNT_CREDENTIALS
        {
            return Err(invalid);
        }
        for (spec, inject) in specs.iter().zip(&self.inject_hosts) {
            let expected = match &spec.networking {
                Networking::Limited { allowed_hosts } => allowed_hosts.as_slice(),
                Networking::Unrestricted => domains.ok_or(invalid)?,
            };
            if inject != expected || inject.iter().any(|host| !connected.contains(host.as_str())) {
                return Err(invalid);
            }
        }
        Ok(())
    }
}

pub(crate) struct SnapshotEntry {
    pub(crate) spec: CredentialSpec,
    pub(crate) value: SecretValue,
}

pub(crate) struct Snapshot {
    pub(crate) entries: Vec<SnapshotEntry>,
    pub(crate) plan: NetworkPlan,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunAdmission {
    pub mount: Mount,
    pub identity: MountIdentity,
    pub pinned: Vec<(String, String)>,
}

pub struct MountWrite {
    pub mount: Mount,
    pub identity: MountIdentity,
    pub expected_generation: Option<i64>,
    pub added_vaults: Vec<String>,
    pub expected_added: Vec<CredentialSpec>,
    pub retained_ids: Vec<(String, String)>,
    pub(crate) retained: Vec<SnapshotEntry>,
    pub(crate) plan: NetworkPlan,
    pub(crate) key: Option<Arc<VaultKey>>,
}

impl MountWrite {
    pub(crate) fn validate(&self, current: Option<&Mount>) -> Result<(), VaultError> {
        validation::mount(&self.mount)?;
        if self.expected_generation != current.map(|mount| mount.generation)
            || self.expected_generation.unwrap_or(0).checked_add(1) != Some(self.mount.generation)
            || current.is_some_and(|mount| {
                mount.allowed_domains != self.mount.allowed_domains
                    || mount.vault_ids == self.mount.vault_ids
            })
        {
            return Err(VaultError::Conflict);
        }
        let newly_added =
            self.mount.vault_ids.iter().filter(|id| {
                current.is_none_or(|mount| mount.vault_ids.binary_search(id).is_err())
            });
        if !newly_added.eq(&self.added_vaults)
            || !self.retained.iter().map(|entry| order(&entry.spec)).eq(self
                .retained_ids
                .iter()
                .map(|(vault, credential)| (vault.as_str(), credential.as_str())))
            || self.retained.iter().any(|entry| {
                let id = &entry.spec.vault_id;
                self.mount.vault_ids.binary_search(id).is_err()
                    || self.added_vaults.binary_search(id).is_ok()
            })
        {
            return Err(VaultError::SnapshotUnavailable);
        }
        Ok(())
    }

    pub(crate) fn key_id(&self) -> Result<&str, VaultError> {
        self.key
            .as_ref()
            .map(|key| key.id())
            .ok_or(VaultError::KeyUnavailable)
    }

    pub(crate) fn seal(mut self, rows: Vec<SealedCredential>) -> Result<SealedMount, VaultError> {
        if self.mount.vault_ids.is_empty() {
            return SealedMount::empty(self.mount);
        }
        if !rows
            .iter()
            .map(|row| CredentialSpec::from(&row.descriptor))
            .eq(self.expected_added)
        {
            return Err(VaultError::PreflightChanged);
        }
        let key = self.key.as_ref().ok_or(VaultError::KeyUnavailable)?;
        for row in rows {
            self.retained.push(SnapshotEntry {
                spec: CredentialSpec::from(&row.descriptor),
                value: key.open_credential(&row)?,
            });
        }
        self.retained
            .sort_unstable_by(|a, b| order(&a.spec).cmp(&order(&b.spec)));
        let bytes = Snapshot {
            entries: self.retained,
            plan: self.plan,
        }
        .encode()?;
        key.seal_mount(self.mount, &self.identity, bytes)
    }
}

pub(crate) fn order(spec: &CredentialSpec) -> (&str, &str) {
    (&spec.vault_id, &spec.credential_id)
}

impl Snapshot {
    pub(crate) fn open(
        key: &VaultKey,
        row: &SealedMount,
        identity: &MountIdentity,
    ) -> Result<Self, VaultError> {
        let bytes = key.open_mount(row, identity)?;
        let snapshot = Self::decode(&bytes)?;
        let specs: Vec<_> = snapshot
            .entries
            .iter()
            .map(|entry| entry.spec.clone())
            .collect();
        if specs
            .iter()
            .any(|spec| row.mount.vault_ids.binary_search(&spec.vault_id).is_err())
        {
            return Err(VaultError::SnapshotUnavailable);
        }
        snapshot
            .plan
            .validate(&specs, row.mount.allowed_domains.as_deref())?;
        Ok(snapshot)
    }

    // V1：固定顺序、共享 host 词典、整数 big endian；只在内存构造明文。
    fn encode(&self) -> Result<Zeroizing<Vec<u8>>, VaultError> {
        let hosts: BTreeSet<_> = self
            .plan
            .endpoints
            .iter()
            .filter_map(|endpoint| endpoint.rsplit_once(':').map(|pair| pair.0))
            .collect();
        let index = |host: &str| {
            hosts
                .iter()
                .position(|name| *name == host)
                .ok_or(VaultError::SnapshotUnavailable)
        };
        let mut out = Zeroizing::new(Vec::with_capacity(MAX_MANIFEST_BYTES));
        push(&mut out, b"PV\x01")?;
        number(&mut out, hosts.len())?;
        for host in &hosts {
            field(&mut out, host.as_bytes())?;
        }
        number(&mut out, self.plan.endpoints.len())?;
        for endpoint in &self.plan.endpoints {
            let (host, port) = endpoint
                .rsplit_once(':')
                .ok_or(VaultError::SnapshotUnavailable)?;
            number(&mut out, index(host)?)?;
            number(
                &mut out,
                port.parse().map_err(|_| VaultError::SnapshotUnavailable)?,
            )?;
        }
        number(&mut out, self.entries.len())?;
        for (entry, inject) in self.entries.iter().zip(&self.plan.inject_hosts) {
            let spec = &entry.spec;
            field(&mut out, spec.vault_id.as_bytes())?;
            field(&mut out, spec.credential_id.as_bytes())?;
            push(&mut out, &spec.revision.to_be_bytes())?;
            field(&mut out, spec.name.as_bytes())?;
            let (kind, allowed) = spec.networking.columns();
            push(&mut out, &[u8::from(kind == "unrestricted")])?;
            for list in [allowed, inject] {
                number(&mut out, list.len())?;
                for host in list {
                    number(&mut out, index(host)?)?;
                }
            }
            field(&mut out, &entry.value.0)?;
        }
        Ok(out)
    }

    fn decode(bytes: &[u8]) -> Result<Self, VaultError> {
        let invalid = VaultError::SnapshotUnavailable;
        let mut input = Input(bytes);
        if input.take(3)? != b"PV\x01" {
            return Err(invalid);
        }
        let hosts = (0..input.number()?)
            .map(|_| input.string())
            .collect::<Result<Vec<_>, _>>()?;
        if hosts.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(invalid);
        }
        let host = |input: &mut Input<'_>| hosts.get(input.number()?).cloned().ok_or(invalid);
        let mut endpoints = Vec::new();
        for _ in 0..input.number()? {
            endpoints.push(format!("{}:{}", host(&mut input)?, input.number()?));
        }
        let list = |input: &mut Input<'_>| {
            (0..input.number()?)
                .map(|_| host(input))
                .collect::<Result<Vec<_>, _>>()
        };
        let mut entries = Vec::new();
        let mut inject_hosts = Vec::new();
        let mut names = BTreeSet::new();
        for _ in 0..input.number()? {
            let vault_id = input.string()?;
            let credential_id = input.string()?;
            let revision = i64::from_be_bytes(input.take(8)?.try_into().map_err(|_| invalid)?);
            let name = input.string()?;
            let kind = input.take(1)?[0];
            let allowed_hosts = list(&mut input)?;
            let networking = match kind {
                0 => Networking::Limited { allowed_hosts },
                1 if allowed_hosts.is_empty() => Networking::Unrestricted,
                _ => return Err(invalid),
            };
            if revision < 1 || !names.insert(name.clone()) {
                return Err(invalid);
            }
            validation::vault_id(&vault_id).map_err(|_| invalid)?;
            validation::credential_id(&credential_id).map_err(|_| invalid)?;
            validation::secret_name(&name).map_err(|_| invalid)?;
            if validation::networking(networking.clone()).map_err(|_| invalid)? != networking {
                return Err(invalid);
            }
            inject_hosts.push(list(&mut input)?);
            let value = SecretValue::from_bytes(Zeroizing::new(input.field()?.to_vec()))
                .map_err(|_| invalid)?;
            entries.push(SnapshotEntry {
                spec: CredentialSpec {
                    vault_id,
                    credential_id,
                    revision,
                    name,
                    networking,
                },
                value,
            });
        }
        if !input.0.is_empty()
            || entries
                .windows(2)
                .any(|pair| order(&pair[0].spec) >= order(&pair[1].spec))
        {
            return Err(invalid);
        }
        Ok(Self {
            entries,
            plan: NetworkPlan {
                endpoints,
                inject_hosts,
            },
        })
    }
}

fn push(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), VaultError> {
    if out.len().saturating_add(bytes.len()) > MAX_MANIFEST_BYTES {
        return Err(VaultError::Quota);
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn number(out: &mut Vec<u8>, number: usize) -> Result<(), VaultError> {
    let number = u16::try_from(number).map_err(|_| VaultError::Quota)?;
    push(out, &number.to_be_bytes())
}

fn field(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), VaultError> {
    number(out, bytes.len())?;
    push(out, bytes)
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], VaultError> {
        let (value, next) = self
            .0
            .split_at_checked(len)
            .ok_or(VaultError::SnapshotUnavailable)?;
        self.0 = next;
        Ok(value)
    }

    fn number(&mut self) -> Result<usize, VaultError> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]).into())
    }

    fn field(&mut self) -> Result<&'a [u8], VaultError> {
        let len = self.number()?;
        self.take(len)
    }

    fn string(&mut self) -> Result<String, VaultError> {
        std::str::from_utf8(self.field()?)
            .map(str::to_owned)
            .map_err(|_| VaultError::SnapshotUnavailable)
    }
}
