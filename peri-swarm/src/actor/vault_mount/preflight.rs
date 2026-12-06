//! 挂载变更预检：解析新增凭据集合、校验名称与网络，并由 bridge 产出计划。

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::domain::{ErrorCode, ErrorKind, SwarmError};
use crate::vaults::crypto::VaultKey;
use crate::vaults::model::{Mount, MountIdentity};
use crate::vaults::session::{self, error, session_error};
use crate::vaults::snapshot::{order, CredentialSpec, MountWrite, NetworkPlan, Snapshot};
use crate::vaults::validation;

use super::VaultMounts;

impl<'a> VaultMounts<'a> {
    pub(super) async fn preflight(
        &self,
        mount: &Mount,
        current: Option<&Mount>,
        old: Option<Snapshot>,
    ) -> Result<Candidate, SwarmError> {
        let bridge = self.config.bridge()?;
        let added: Vec<_> = mount
            .vault_ids
            .iter()
            .filter(|id| current.is_none_or(|current| current.vault_ids.binary_search(id).is_err()))
            .cloned()
            .collect();
        let store = self.store()?;
        for id in mount.vault_ids.iter().filter(|id| !added.contains(id)) {
            store.get_vault(id).await.map_err(session_error)?;
        }
        let expected: Vec<_> = store
            .mount_credentials(&added)
            .await
            .map_err(session_error)?
            .iter()
            .map(CredentialSpec::from)
            .collect();
        let mut retained = old.map(|old| old.entries).unwrap_or_default();
        retained.retain(|entry| mount.vault_ids.binary_search(&entry.spec.vault_id).is_ok());
        let mut specs: Vec<_> = retained
            .iter()
            .map(|entry| entry.spec.clone())
            .chain(expected.iter().cloned())
            .collect();
        specs.sort_unstable_by(|left, right| order(left).cmp(&order(right)));
        let mut names = BTreeSet::new();
        for spec in &specs {
            validation::secret_name(&spec.name).map_err(session_error)?;
            validation::validate_mount_network(&spec.networking, mount.allowed_domains.as_deref())
                .map_err(|_| session::network_unsupported())?;
            if !names.insert(&spec.name) {
                return Err(error(
                    ErrorKind::Conflict,
                    ErrorCode::VaultSecretNameConflict,
                    "multiple mounted credentials use the same secret name",
                    Some("vault_ids"),
                ));
            }
        }
        let plan = bridge
            .validate(mount.allowed_domains.as_deref(), &specs)
            .await?;
        plan.validate(&specs, mount.allowed_domains.as_deref())
            .map_err(session_error)?;
        Ok(Candidate {
            added,
            expected,
            retained,
            plan,
        })
    }
}

pub(super) struct Candidate {
    added: Vec<String>,
    expected: Vec<CredentialSpec>,
    retained: Vec<crate::vaults::snapshot::SnapshotEntry>,
    plan: NetworkPlan,
}

impl Candidate {
    pub(super) fn finish(
        self,
        mount: Mount,
        identity: MountIdentity,
        expected_generation: Option<i64>,
        key: Option<Arc<VaultKey>>,
    ) -> MountWrite {
        let retained_ids = self
            .retained
            .iter()
            .map(|entry| {
                (
                    entry.spec.vault_id.clone(),
                    entry.spec.credential_id.clone(),
                )
            })
            .collect();
        MountWrite {
            mount,
            identity,
            expected_generation,
            added_vaults: self.added,
            expected_added: self.expected,
            retained_ids,
            retained: self.retained,
            plan: self.plan,
            key,
        }
    }
}
