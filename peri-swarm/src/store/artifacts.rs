use async_trait::async_trait;

use crate::domain::{ArtifactRow, ArtifactsWindow};

use super::StoreError;

/// Persistence of session artifact metadata (`swarm_artifacts`, schema v5).
///
/// Writes and idempotency lookups are scoped to a specific root, including
/// when a deleted logical ID has since been reused.
/// The table stores only artifact identity and metadata; blob bytes, size,
/// content type and ETag stay in the blob store and are read live. IDs and
/// timestamps are minted by the service layer. A duplicate
/// `(logical_id, idempotency_key)` (when the key is present) and a duplicate
/// `artifact_id` are [`StoreError::Conflict`]; a missing owning session is
/// [`StoreError::NotFound`]. The owning session's delete cascades to artifacts.
#[async_trait]
pub trait ArtifactStore: Send + Sync {
    /// Pin this root against deletion for the workspace read. The opaque
    /// guard releases the lock on drop, including request cancellation.
    async fn lock_artifact_session(
        &self,
        logical_id: &str,
        root_session_id: &str,
    ) -> Result<Box<dyn Send>, StoreError>;

    async fn create_artifact(
        &self,
        root_session_id: &str,
        row: ArtifactRow,
    ) -> Result<(), StoreError>;
    async fn get_artifact(
        &self,
        logical_id: &str,
        artifact_id: &str,
    ) -> Result<Option<ArtifactRow>, StoreError>;
    async fn get_artifact_by_idempotency(
        &self,
        logical_id: &str,
        root_session_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<ArtifactRow>, StoreError>;
    /// `(created_at, artifact_id)` keyset page; returns at most
    /// `window.limit + 1` rows so the caller derives `has_more`.
    async fn list_artifacts(
        &self,
        logical_id: &str,
        window: &ArtifactsWindow,
    ) -> Result<Vec<ArtifactRow>, StoreError>;
    /// Delete one artifact row; `false` when it did not exist.
    async fn delete_artifact(
        &self,
        logical_id: &str,
        artifact_id: &str,
    ) -> Result<bool, StoreError>;
}
