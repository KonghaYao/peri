use std::collections::HashMap;

use async_trait::async_trait;

use super::{MemoryState, MemorySwarmStore};
use crate::domain::EnvironmentKind;

pub(super) fn delete_session_rows(state: &mut MemoryState, logical_id: &str) {
    state.sessions.remove(logical_id);
    state.vaults.remove_mount(logical_id);
    state.items.remove(logical_id);
    state.turns.remove(logical_id);
    state.inputs.retain(|(session, _), _| session != logical_id);
    let MemoryState {
        bindings,
        sessions,
        applications,
        ..
    } = state;
    bindings.retain(|env_id, binding| {
        if binding.logical_id != logical_id {
            return true;
        }
        let survivor = sessions.values().find(|session| {
            session.environment.kind == EnvironmentKind::OpenAiHosted
                && session.environment.id.as_ref() == Some(env_id)
        });
        if let Some(session) = survivor {
            binding.logical_id.clone_from(&session.logical_id);
            true
        } else {
            applications.remove(env_id);
            false
        }
    });
}
use crate::store::{
    ApplicationWriteError, EnvironmentApplicationRow, EnvironmentApplicationStore, StoreError,
    SwarmBindingRow,
};

pub(super) type MemoryApplications = HashMap<String, EnvironmentApplicationRow>;

#[async_trait]
impl EnvironmentApplicationStore for MemorySwarmStore {
    async fn create_application(
        &self,
        binding: &SwarmBindingRow,
        application: &EnvironmentApplicationRow,
    ) -> Result<(), ApplicationWriteError> {
        application
            .validate_new_binding(binding)
            .map_err(|_| ApplicationWriteError::NotCommitted)?;
        #[cfg(test)]
        self.check_binding_write()
            .map_err(|_| ApplicationWriteError::NotCommitted)?;
        let mut state = self.lock();
        let id = &binding.logical_env_id;
        if state.bindings.contains_key(id) || state.applications.contains_key(id) {
            return Err(ApplicationWriteError::NotCommitted);
        }
        state.bindings.insert(id.clone(), binding.clone());
        state.applications.insert(id.clone(), application.clone());
        #[cfg(test)]
        if self
            .binding_write_after_commit
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(ApplicationWriteError::Unconfirmed);
        }
        Ok(())
    }

    async fn get_application(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<EnvironmentApplicationRow>, StoreError> {
        Ok(self.lock().applications.get(logical_env_id).cloned())
    }
}
