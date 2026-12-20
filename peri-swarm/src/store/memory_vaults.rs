use std::collections::BTreeMap;

use async_trait::async_trait;

use super::{apply_session_patch, delete_session_rows, MemoryState, MemorySwarmStore};
use crate::domain::{EnvironmentKind, ItemOrder, SessionState};
use crate::store::vaults::{
    mount_identity_matches, validate_credential, validate_mount_write, validate_mounted_create,
    validate_rotation, validate_vault, validate_vault_patch, VaultStore,
};
use crate::store::{InputPut, SwarmBindingRow, SwarmInputRow, SwarmSessionPatch, SwarmSessionRow};
use crate::vaults::limits::{
    MAX_CREDENTIALS, MAX_CREDENTIALS_PER_VAULT, MAX_NONEMPTY_MOUNTS, MAX_VAULTS,
};
use crate::vaults::model::{
    CredentialDescriptor, Metadata, Mount, MountIdentity, SealedCredential, SealedMount, Vault,
    VaultCredential, VaultPatch, VaultWindow,
};
use crate::vaults::snapshot::{MountWrite, RunAdmission};
use crate::vaults::VaultError;

#[derive(Debug, Default)]
pub(super) struct MemoryVaults {
    vaults: BTreeMap<String, Vault>,
    credentials: BTreeMap<String, SealedCredential>,
    mounts: BTreeMap<String, SealedMount>,
}

impl MemoryVaults {
    pub(super) fn remove_mount(&mut self, logical_id: &str) {
        self.mounts.remove(logical_id);
    }

    fn require_write_key(&self, key_id: &str) -> Result<(), VaultError> {
        let credentials = self.credentials.values().map(|row| &row.sealed);
        let mounts = self.mounts.values().filter_map(|row| row.sealed.as_ref());
        if credentials
            .chain(mounts)
            .any(|sealed| sealed.key_id != key_id)
        {
            return Err(VaultError::KeyUnavailable);
        }
        Ok(())
    }

    fn require_vault(&self, id: &str) -> Result<(), VaultError> {
        if self.vaults.contains_key(id) {
            Ok(())
        } else {
            Err(VaultError::UnknownVault)
        }
    }

    fn credentials_for(&self, vault_ids: &[String]) -> Vec<&SealedCredential> {
        let mut rows: Vec<_> = self
            .credentials
            .values()
            .filter(|row| {
                vault_ids
                    .binary_search(&row.descriptor.public.vault_id)
                    .is_ok()
            })
            .collect();
        rows.sort_unstable_by(|a, b| {
            let a = &a.descriptor.public;
            let b = &b.descriptor.public;
            (&a.vault_id, &a.id).cmp(&(&b.vault_id, &b.id))
        });
        rows
    }

    fn seal_write(&self, write: MountWrite) -> Result<SealedMount, VaultError> {
        if !write.mount.vault_ids.is_empty() {
            self.require_write_key(write.key_id()?)?;
            if self
                .mounts
                .get(&write.mount.logical_id)
                .is_none_or(|row| row.mount.vault_ids.is_empty())
                && self
                    .mounts
                    .values()
                    .filter(|row| !row.mount.vault_ids.is_empty())
                    .count()
                    >= MAX_NONEMPTY_MOUNTS
            {
                return Err(VaultError::Quota);
            }
        }
        for id in &write.mount.vault_ids {
            self.require_vault(id)?;
        }
        for (vault, credential) in &write.retained_ids {
            self.credential(vault, credential)
                .map_err(|_| VaultError::SnapshotUnavailable)?;
        }
        let rows = self
            .credentials_for(&write.added_vaults)
            .into_iter()
            .cloned()
            .collect();
        write.seal(rows)
    }

    fn credential(&self, vault_id: &str, id: &str) -> Result<&SealedCredential, VaultError> {
        self.require_vault(vault_id)?;
        self.credentials
            .get(id)
            .filter(|row| row.descriptor.public.vault_id == vault_id)
            .ok_or(VaultError::UnknownCredential)
    }
}

#[async_trait]
impl VaultStore for MemorySwarmStore {
    async fn create_vault(&self, row: Vault) -> Result<Vault, VaultError> {
        validate_vault(&row)?;
        let mut state = self.lock();
        let vaults = &mut state.vaults.vaults;
        if vaults.len() >= MAX_VAULTS {
            return Err(VaultError::Quota);
        }
        if vaults.contains_key(&row.id) {
            return Err(VaultError::Conflict);
        }
        vaults.insert(row.id.clone(), row.clone());
        Ok(row)
    }

    async fn get_vault(&self, id: &str) -> Result<Vault, VaultError> {
        self.lock()
            .vaults
            .vaults
            .get(id)
            .cloned()
            .ok_or(VaultError::UnknownVault)
    }

    async fn list_vaults(&self, window: &VaultWindow) -> Result<Vec<Vault>, VaultError> {
        let state = self.lock();
        Ok(
            page(&state.vaults.vaults, window, |vault| Some(&vault.metadata))
                .into_iter()
                .cloned()
                .collect(),
        )
    }

    async fn update_vault(&self, id: &str, patch: VaultPatch) -> Result<Vault, VaultError> {
        validate_vault_patch(
            patch.name.as_ref().and_then(Option::as_ref),
            patch.metadata.as_ref(),
        )?;
        let mut state = self.lock();
        let row = state
            .vaults
            .vaults
            .get_mut(id)
            .ok_or(VaultError::UnknownVault)?;
        if let Some(name) = patch.name {
            row.name = name;
        }
        if let Some(metadata) = patch.metadata {
            row.metadata = metadata;
        }
        Ok(row.clone())
    }

    async fn delete_vault(&self, id: &str) -> Result<(), VaultError> {
        let mut state = self.lock();
        state
            .vaults
            .vaults
            .remove(id)
            .ok_or(VaultError::UnknownVault)?;
        state
            .vaults
            .credentials
            .retain(|_, row| row.descriptor.public.vault_id != id);
        Ok(())
    }

    async fn create_credential(
        &self,
        row: SealedCredential,
    ) -> Result<VaultCredential, VaultError> {
        validate_credential(&row)?;
        let mut state = self.lock();
        let public = row.descriptor.public.clone();
        state.vaults.require_vault(&public.vault_id)?;
        state.vaults.require_write_key(&row.sealed.key_id)?;
        let credentials = &mut state.vaults.credentials;
        if credentials.len() >= MAX_CREDENTIALS
            || credentials
                .values()
                .filter(|row| row.descriptor.public.vault_id == public.vault_id)
                .count()
                >= MAX_CREDENTIALS_PER_VAULT
        {
            return Err(VaultError::Quota);
        }
        if credentials.contains_key(&public.id) {
            return Err(VaultError::Conflict);
        }
        credentials.insert(public.id.clone(), row);
        Ok(public)
    }

    async fn get_credential(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<VaultCredential, VaultError> {
        Ok(self
            .lock()
            .vaults
            .credential(vault_id, id)?
            .descriptor
            .public
            .clone())
    }

    async fn list_credentials(
        &self,
        vault_id: &str,
        window: &VaultWindow,
    ) -> Result<Vec<VaultCredential>, VaultError> {
        let state = self.lock();
        state.vaults.require_vault(vault_id)?;
        let projections = page(&state.vaults.credentials, window, |row| {
            let public = &row.descriptor.public;
            (public.vault_id == vault_id).then_some(&public.metadata)
        });
        Ok(projections
            .into_iter()
            .map(|row| row.descriptor.public.clone())
            .collect())
    }

    async fn credential_descriptor(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<CredentialDescriptor, VaultError> {
        Ok(self
            .lock()
            .vaults
            .credential(vault_id, id)?
            .descriptor
            .clone())
    }

    async fn sealed_credential(
        &self,
        vault_id: &str,
        id: &str,
    ) -> Result<SealedCredential, VaultError> {
        Ok(self.lock().vaults.credential(vault_id, id)?.clone())
    }

    async fn update_credential(
        &self,
        vault_id: &str,
        id: &str,
        metadata: Option<Metadata>,
        rotation: Option<SealedCredential>,
        now: i64,
    ) -> Result<VaultCredential, VaultError> {
        validate_vault_patch(None, metadata.as_ref())?;
        let mut state = self.lock();
        state.vaults.require_vault(vault_id)?;
        if let Some(next) = &rotation {
            state.vaults.require_write_key(&next.sealed.key_id)?;
        }
        let row = state
            .vaults
            .credentials
            .get_mut(id)
            .filter(|row| row.descriptor.public.vault_id == vault_id)
            .ok_or(VaultError::UnknownCredential)?;
        let changed = metadata.is_some() || rotation.is_some();
        if let Some(rotation) = rotation {
            validate_rotation(&row.descriptor, &rotation)?;
            row.descriptor.secret_revision = rotation.descriptor.secret_revision;
            row.sealed = rotation.sealed;
        }
        if let Some(metadata) = metadata {
            row.descriptor.public.metadata = metadata;
        }
        if changed {
            row.descriptor.public.updated_at = now.max(row.descriptor.public.updated_at);
        }
        Ok(row.descriptor.public.clone())
    }

    async fn delete_credential(&self, vault_id: &str, id: &str) -> Result<(), VaultError> {
        let mut state = self.lock();
        state.vaults.credential(vault_id, id)?;
        state.vaults.credentials.remove(id);
        Ok(())
    }

    async fn get_mount(&self, logical_id: &str) -> Result<Option<Mount>, VaultError> {
        Ok(self
            .lock()
            .vaults
            .mounts
            .get(logical_id)
            .map(|row| row.mount.clone()))
    }

    async fn get_mounts(
        &self,
        logical_ids: &[&str],
    ) -> Result<BTreeMap<String, Vec<String>>, VaultError> {
        let state = self.lock();
        Ok(logical_ids
            .iter()
            .filter_map(|id| {
                state
                    .vaults
                    .mounts
                    .get(*id)
                    .map(|row| (row.mount.logical_id.clone(), row.mount.vault_ids.clone()))
            })
            .collect())
    }

    async fn mount_credentials(
        &self,
        vault_ids: &[String],
    ) -> Result<Vec<CredentialDescriptor>, VaultError> {
        let state = self.lock();
        for id in vault_ids {
            state.vaults.require_vault(id)?;
        }
        Ok(state
            .vaults
            .credentials_for(vault_ids)
            .into_iter()
            .map(|row| row.descriptor.clone())
            .collect())
    }

    async fn create_mounted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        write: MountWrite,
    ) -> Result<(), VaultError> {
        // The dedicated-mount path writes the session row itself; it must apply
        // the same v4 session-agent invariants as every other create path.
        super::session_agent::validate(&row).map_err(|_| VaultError::SnapshotUnavailable)?;
        validate_mounted_create(&row, &binding, &write)?;
        let mut state = self.lock();
        if state.sessions.contains_key(&row.logical_id)
            || state
                .sessions
                .values()
                .any(|session| session.root_session_id == row.root_session_id)
            || state.bindings.contains_key(&binding.logical_env_id)
        {
            return Err(VaultError::Conflict);
        }
        let mount = state.vaults.seal_write(write)?;
        state.vaults.mounts.insert(row.logical_id.clone(), mount);
        state.sessions.insert(row.logical_id.clone(), row);
        state
            .bindings
            .insert(binding.logical_env_id.clone(), binding);
        Ok(())
    }

    async fn reconcile_mount_create(
        &self,
        logical_id: &str,
        closed: Option<&MountIdentity>,
    ) -> Result<Option<(SwarmSessionRow, Option<Mount>)>, VaultError> {
        let mut state = self.lock();
        let Some(row) = state.sessions.get_mut(logical_id) else {
            return Ok(None);
        };
        if closed.is_some_and(|closed| {
            row.root_session_id == closed.root_session_id
                && row.environment.kind == EnvironmentKind::OpenAiHosted
                && row.environment.id.as_deref() == Some(closed.logical_env_id.as_str())
        }) {
            row.state = crate::domain::SessionState::Stopped;
        }
        let row = row.clone();
        let mount = state
            .vaults
            .mounts
            .get(logical_id)
            .map(|mount| mount.mount.clone());
        Ok(Some((row, mount)))
    }

    async fn patch_mounted_session(
        &self,
        patch: SwarmSessionPatch,
        write: MountWrite,
    ) -> Result<(), VaultError> {
        let id = &patch.logical_id;
        if id != &write.mount.logical_id
            || patch
                .mcp_tools
                .as_ref()
                .is_some_and(|tools| !tools.is_empty())
        {
            return Err(VaultError::SnapshotUnavailable);
        }
        let mut state = self.lock();
        require_mount_identity(&state, id, &write.identity)?;
        if state.sessions[id].state != SessionState::VaultMutating {
            return Err(VaultError::SnapshotUnavailable);
        }
        let current = state
            .vaults
            .mounts
            .get(id)
            .ok_or(VaultError::SnapshotUnavailable)?;
        write.validate(Some(&current.mount))?;
        let mount = state.vaults.seal_write(write)?;
        let session = state
            .sessions
            .get_mut(id)
            .ok_or(VaultError::UnknownSession)?;
        apply_session_patch(session, patch);
        state
            .vaults
            .mounts
            .insert(mount.mount.logical_id.clone(), mount);
        Ok(())
    }

    async fn delete_mounted_session(&self, row: &SwarmSessionRow) -> Result<(), VaultError> {
        let mut state = self.lock();
        if !state.sessions.get(&row.logical_id).is_some_and(|current| {
            current.root_session_id == row.root_session_id
                && current.environment == row.environment
                && current.state == SessionState::VaultMutating
        }) {
            return Err(VaultError::SnapshotUnavailable);
        }
        delete_session_rows(&mut state, &row.logical_id);
        Ok(())
    }

    async fn authorize_run(&self, permit: &RunAdmission) -> Result<(), VaultError> {
        check_admission(&self.lock(), permit)
    }

    async fn claim_vault_run(
        &self,
        permit: &RunAdmission,
        from: SessionState,
    ) -> Result<(), VaultError> {
        let mut state = self.lock();
        check_admission(&state, permit)?;
        let row = state
            .sessions
            .get_mut(&permit.mount.logical_id)
            .ok_or(VaultError::UnknownSession)?;
        if row.state != from {
            return Err(VaultError::SnapshotUnavailable);
        }
        row.state = SessionState::VaultOpening;
        Ok(())
    }

    async fn transition_vault_state(
        &self,
        row: &SwarmSessionRow,
        from: &[SessionState],
        to: SessionState,
    ) -> Result<bool, VaultError> {
        let mut state = self.lock();
        // Refuse contention before the caller stops the host. Once mutating,
        // no new artifact reader can enter until the transition completes.
        if to == SessionState::VaultMutating && state.artifacts.reading(&row.logical_id) {
            return Err(VaultError::Conflict);
        }
        let Some(current) = state.sessions.get_mut(&row.logical_id) else {
            return Ok(false);
        };
        if current.root_session_id != row.root_session_id
            || current.environment != row.environment
            || !from.contains(&current.state)
        {
            return Ok(false);
        }
        current.state = to;
        Ok(true)
    }

    async fn admit_mounted_input(
        &self,
        row: SwarmInputRow,
        permit: &RunAdmission,
    ) -> Result<InputPut, VaultError> {
        if row.logical_id != permit.mount.logical_id {
            return Err(VaultError::SnapshotUnavailable);
        }
        let mut state = self.lock();
        let key = (row.logical_id.clone(), row.input_id.clone());
        if let Some(existing) = state.inputs.get(&key) {
            return Ok(InputPut::Existing(existing.clone()));
        }
        if state
            .sessions
            .get(&row.logical_id)
            .is_none_or(|session| session.state.blocks_vault_input())
        {
            return Err(VaultError::SnapshotUnavailable);
        }
        check_admission(&state, permit)?;
        state.inputs.insert(key, row);
        Ok(InputPut::Inserted)
    }

    async fn sealed_mount(
        &self,
        logical_id: &str,
        identity: &MountIdentity,
    ) -> Result<Option<SealedMount>, VaultError> {
        let state = self.lock();
        let Some(row) = state.vaults.mounts.get(logical_id) else {
            return Ok(None);
        };
        require_mount_identity(&state, logical_id, identity)?;
        Ok(Some(row.clone()))
    }

    async fn put_mount(
        &self,
        row: SealedMount,
        identity: &MountIdentity,
        expected_generation: Option<i64>,
    ) -> Result<(), VaultError> {
        let mut state = self.lock();
        let id = &row.mount.logical_id;
        require_mount_identity(&state, id, identity)?;
        let current = state.vaults.mounts.get(id).map(|row| &row.mount);
        validate_mount_write(&row, current, expected_generation)?;
        if let Some(envelope) = &row.sealed {
            state.vaults.require_write_key(&envelope.key_id)?;
            if current.is_none_or(|mount| mount.vault_ids.is_empty())
                && state
                    .vaults
                    .mounts
                    .values()
                    .filter(|row| !row.mount.vault_ids.is_empty())
                    .count()
                    >= MAX_NONEMPTY_MOUNTS
            {
                return Err(VaultError::Quota);
            }
            for vault_id in &row.mount.vault_ids {
                state.vaults.require_vault(vault_id)?;
            }
        }
        state.vaults.mounts.insert(id.clone(), row);
        Ok(())
    }
}

fn check_admission(state: &MemoryState, permit: &RunAdmission) -> Result<(), VaultError> {
    let id = &permit.mount.logical_id;
    require_mount_identity(state, id, &permit.identity)?;
    if state.sessions[id].state.blocks_vault_admission()
        || state.vaults.mounts.get(id).map(|row| &row.mount) != Some(&permit.mount)
    {
        return Err(VaultError::SnapshotUnavailable);
    }
    for vault in &permit.mount.vault_ids {
        state
            .vaults
            .require_vault(vault)
            .map_err(|_| VaultError::SnapshotUnavailable)?;
    }
    for (vault, credential) in &permit.pinned {
        if permit.mount.vault_ids.binary_search(vault).is_err() {
            return Err(VaultError::SnapshotUnavailable);
        }
        state
            .vaults
            .credential(vault, credential)
            .map_err(|_| VaultError::SnapshotUnavailable)?;
    }
    Ok(())
}

fn require_mount_identity(
    state: &MemoryState,
    id: &str,
    identity: &MountIdentity,
) -> Result<(), VaultError> {
    let session = state.sessions.get(id).ok_or(VaultError::UnknownSession)?;
    let binding = state
        .bindings
        .get(&identity.logical_env_id)
        .ok_or(VaultError::SnapshotUnavailable)?;
    if matches!(
        session.state,
        SessionState::Stopped | SessionState::VaultStopUnconfirmed
    ) || session.environment.kind != EnvironmentKind::OpenAiHosted
        || !mount_identity_matches(
            identity,
            &session.root_session_id,
            session.environment.id.as_deref(),
            &binding.logical_id,
            &binding.sandbox_id,
            &binding.workspace_path,
            id,
        )
    {
        return Err(VaultError::SnapshotUnavailable);
    }
    Ok(())
}

fn page<'a, T>(
    rows: &'a BTreeMap<String, T>,
    window: &VaultWindow,
    metadata: impl Fn(&'a T) -> Option<&'a Metadata>,
) -> Vec<&'a T> {
    if !window.include_active {
        return Vec::new();
    }
    let order = window.order;
    let filtered = rows.iter().filter(|(id, row)| {
        window
            .after
            .as_ref()
            .filter(|after| !after.is_empty())
            .is_none_or(|after| match order {
                ItemOrder::Asc => *id > after,
                ItemOrder::Desc => *id < after,
            })
            && metadata(row).is_some_and(|fields| {
                window
                    .metadata
                    .iter()
                    .all(|(k, v)| fields.get(k) == Some(v))
            })
    });
    let limit = window.fetch_limit() as usize;
    match order {
        ItemOrder::Asc => filtered.take(limit).map(|(_, row)| row).collect(),
        ItemOrder::Desc => filtered.rev().take(limit).map(|(_, row)| row).collect(),
    }
}

#[cfg(test)]
#[path = "memory_vaults_test.rs"]
mod tests;
