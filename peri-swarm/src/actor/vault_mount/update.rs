//! 挂载更新：生成候选写入，并在 fence 后按持久代重做预检与 CAS。

use crate::domain::SwarmError;
use crate::store::{SwarmSessionPatch, SwarmSessionRow};
use crate::vaults::model::Mount;
use crate::vaults::session::{requires_hosted, session_error, VaultIds};
use crate::vaults::snapshot::{MountWrite, Snapshot};
use crate::vaults::VaultError;

use super::{is_vault_session, require_unquarantined, snapshot_unavailable, VaultMounts};

impl<'a> VaultMounts<'a> {
    pub(crate) async fn candidate(
        &self,
        row: &SwarmSessionRow,
        ids: &VaultIds,
        has_tools: bool,
    ) -> Result<Option<MountWrite>, SwarmError> {
        require_unquarantined(row)?;
        let ids = ids.normalized()?;
        if !is_vault_session(row) {
            if ids.as_ref().is_some_and(|ids| !ids.is_empty()) {
                if self.config.key.is_none() {
                    return Err(session_error(VaultError::Disabled));
                }
                return Err(requires_hosted());
            }
            return Ok(None);
        }
        if has_tools {
            return Err(requires_hosted());
        }
        let Some(ids) = ids else {
            return Ok(None);
        };
        let current = self.mount(row).await?;
        if ids == current.vault_ids {
            return Ok(None);
        }
        let mount = Mount {
            logical_id: current.logical_id.clone(),
            generation: current
                .generation
                .checked_add(1)
                .ok_or_else(snapshot_unavailable)?,
            vault_ids: ids,
            allowed_domains: current.allowed_domains.clone(),
        };
        let identity = self.identity(row).await?;
        let snapshot = if mount
            .vault_ids
            .iter()
            .any(|id| current.vault_ids.binary_search(id).is_ok())
        {
            let (sealed, verified) = self.read(row).await?;
            if sealed.mount != current || verified != identity {
                return Err(snapshot_unavailable());
            }
            Some(Snapshot::open(self.key()?, &sealed, &identity).map_err(session_error)?)
        } else {
            None
        };
        if !mount.vault_ids.is_empty() {
            self.key()?;
        }
        let candidate = self.preflight(&mount, Some(&current), snapshot).await?;
        Ok(Some(candidate.finish(
            mount,
            identity,
            Some(current.generation),
            self.config.key.clone(),
        )))
    }

    pub(crate) async fn patch(
        &self,
        patch: SwarmSessionPatch,
        write: MountWrite,
    ) -> Result<(), VaultError> {
        let expected = write.mount.clone();
        let store = self.store.swarm_vaults()?;
        match store.patch_mounted_session(patch, write).await {
            // Never un-fence on an unknown result. A subsequent start reads the persisted generation.
            Err(VaultError::CommitUnknown)
                if store
                    .get_mount(&expected.logical_id)
                    .await
                    .ok()
                    .flatten()
                    .as_ref()
                    == Some(&expected) =>
            {
                Ok(())
            }
            result => result,
        }
    }

    pub(crate) async fn patch_after_fence(
        &self,
        row: &SwarmSessionRow,
        patch: &SwarmSessionPatch,
        ids: &VaultIds,
        mut candidate: MountWrite,
    ) -> Result<(), SwarmError> {
        let expected_generation = candidate.expected_generation;
        for _ in 0..2 {
            match self.patch(patch.clone(), candidate).await {
                Err(VaultError::PreflightChanged) => {
                    candidate = self
                        .candidate(row, ids, false)
                        .await?
                        .ok_or_else(snapshot_unavailable)?;
                    if candidate.expected_generation != expected_generation {
                        return Err(snapshot_unavailable());
                    }
                }
                result => return result.map_err(session_error),
            }
        }
        self.patch(patch.clone(), candidate)
            .await
            .map_err(session_error)
    }
}
