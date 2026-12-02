use async_trait::async_trait;

use crate::domain::{AgentPatch, AgentRow, ResourceWindow};

use super::StoreError;

/// Persistence of reusable Agents.
///
/// IDs and timestamps are minted by the service layer, never here. The store
/// reports a duplicate id as [`StoreError::Conflict`]; an automation that still
/// references a delete is [`StoreError::InUse`], which carries the first
/// referencing id and the count. An absent row is [`StoreError::NotFound`] on
/// writes and `Ok(None)` on reads.
#[async_trait]
pub trait AgentStore: Send + Sync {
    async fn create_agent(&self, row: AgentRow) -> Result<(), StoreError>;
    async fn get_agent(&self, id: &str) -> Result<Option<AgentRow>, StoreError>;
    /// Id keyset page; returns at most `window.limit + 1` rows.
    async fn list_agents(&self, window: &ResourceWindow) -> Result<Vec<AgentRow>, StoreError>;
    /// Apply a patch and return the row with its new `updated_at`.
    async fn update_agent(&self, id: &str, patch: AgentPatch) -> Result<AgentRow, StoreError>;
    /// Delete one agent. An automation that still references it is
    /// [`StoreError::InUse`].
    async fn delete_agent(&self, id: &str) -> Result<(), StoreError>;
}
