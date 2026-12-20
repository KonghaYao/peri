//! In-memory half of [`ArtifactStore`].

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use async_trait::async_trait;

use super::MemorySwarmStore;
use crate::domain::{ArtifactRow, ArtifactsWindow, ItemOrder};
use crate::store::{ArtifactStore, StoreError};

#[derive(Debug, Default)]
pub(super) struct MemoryArtifacts {
    readers: BTreeMap<String, Weak<()>>,
    rows: BTreeMap<(String, String), ArtifactRow>,
}

impl MemoryArtifacts {
    pub(super) fn reading(&self, logical_id: &str) -> bool {
        self.readers
            .get(logical_id)
            .is_some_and(|guard| guard.strong_count() > 0)
    }

    pub(super) fn remove_session(&mut self, logical_id: &str) {
        self.readers.remove(logical_id);
        self.rows.retain(|(session, _), _| session != logical_id);
    }
}

#[async_trait]
impl ArtifactStore for MemorySwarmStore {
    async fn lock_artifact_session(
        &self,
        logical_id: &str,
        root_session_id: &str,
    ) -> Result<Box<dyn Send>, StoreError> {
        let mut state = self.lock();
        if state.sessions.get(logical_id).is_none_or(|row| {
            row.root_session_id != root_session_id
                || matches!(
                    row.state,
                    crate::domain::SessionState::VaultMutating
                        | crate::domain::SessionState::VaultStopUnconfirmed
                )
        }) {
            return Err(StoreError::NotFound(format!("session {logical_id}")));
        }
        let entry = state
            .artifacts
            .readers
            .entry(logical_id.to_owned())
            .or_default();
        let guard = entry.upgrade().unwrap_or_default();
        *entry = Arc::downgrade(&guard);
        Ok(Box::new(guard))
    }

    async fn create_artifact(
        &self,
        root_session_id: &str,
        row: ArtifactRow,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        if state
            .sessions
            .get(&row.logical_id)
            .is_none_or(|s| s.root_session_id != root_session_id)
        {
            return Err(StoreError::NotFound(format!("session {}", row.logical_id)));
        }
        let key = (row.logical_id.clone(), row.artifact_id.clone());
        if state
            .artifacts
            .rows
            .keys()
            .any(|(_, id)| id == &row.artifact_id)
        {
            return Err(StoreError::Conflict(format!(
                "artifact {} already exists",
                row.artifact_id
            )));
        }
        if let Some(idempotency_key) = row.idempotency_key.as_deref() {
            let duplicate = state.artifacts.rows.values().any(|existing| {
                existing.logical_id == row.logical_id
                    && existing.idempotency_key.as_deref() == Some(idempotency_key)
            });
            if duplicate {
                return Err(StoreError::Conflict(format!(
                    "idempotency key already used for session {}",
                    row.logical_id
                )));
            }
        }
        state.artifacts.rows.insert(key, row);
        Ok(())
    }

    async fn get_artifact(
        &self,
        logical_id: &str,
        artifact_id: &str,
    ) -> Result<Option<ArtifactRow>, StoreError> {
        let state = self.lock();
        Ok(state
            .artifacts
            .rows
            .get(&(logical_id.to_owned(), artifact_id.to_owned()))
            .cloned())
    }

    async fn get_artifact_by_idempotency(
        &self,
        logical_id: &str,
        root_session_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<ArtifactRow>, StoreError> {
        let state = self.lock();
        if state
            .sessions
            .get(logical_id)
            .is_none_or(|s| s.root_session_id != root_session_id)
        {
            return Ok(None);
        }
        Ok(state
            .artifacts
            .rows
            .values()
            .find(|row| {
                row.logical_id == logical_id
                    && row.idempotency_key.as_deref() == Some(idempotency_key)
            })
            .cloned())
    }

    async fn list_artifacts(
        &self,
        logical_id: &str,
        window: &ArtifactsWindow,
    ) -> Result<Vec<ArtifactRow>, StoreError> {
        let state = self.lock();
        let cursor = match window.after.as_deref() {
            Some(after) => match state
                .artifacts
                .rows
                .get(&(logical_id.to_owned(), after.to_owned()))
            {
                Some(row) => Some((row.created_at, row.artifact_id.clone())),
                None => return Ok(Vec::new()),
            },
            None => None,
        };
        let mut rows: Vec<ArtifactRow> = state
            .artifacts
            .rows
            .values()
            .filter(|row| row.logical_id == logical_id)
            .filter(|row| match (&cursor, window.order) {
                (None, _) => true,
                (Some((created_at, id)), ItemOrder::Asc) => {
                    (row.created_at, row.artifact_id.as_str()) > (*created_at, id.as_str())
                }
                (Some((created_at, id)), ItemOrder::Desc) => {
                    (row.created_at, row.artifact_id.as_str()) < (*created_at, id.as_str())
                }
            })
            .cloned()
            .collect();
        rows.sort_by(|left, right| {
            (left.created_at, left.artifact_id.as_str())
                .cmp(&(right.created_at, right.artifact_id.as_str()))
        });
        if window.order == ItemOrder::Desc {
            rows.reverse();
        }
        rows.truncate(window.fetch_limit() as usize);
        Ok(rows)
    }

    async fn delete_artifact(
        &self,
        logical_id: &str,
        artifact_id: &str,
    ) -> Result<bool, StoreError> {
        let mut state = self.lock();
        Ok(state
            .artifacts
            .rows
            .remove(&(logical_id.to_owned(), artifact_id.to_owned()))
            .is_some())
    }
}
